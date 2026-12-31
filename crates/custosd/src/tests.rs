use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
    response::Response,
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{fs, path::Path};
use tower::ServiceExt;

fn request(uri: &str) -> axum::http::request::Builder {
    Request::builder()
        .uri(uri)
        .header("host", "localhost:4321")
        .header("authorization", "Bearer abc")
}
async fn check(app: &Router, req: Request<Body>, status: u16) -> Result<Value> {
    let r = app.clone().oneshot(req).await?;
    assert_eq!(r.status(), status);
    let body = to_bytes(r.into_body(), usize::MAX).await?;
    if body.is_empty() && status < 400 {
        return Ok(Value::Null);
    }
    let v: Value = serde_json::from_slice(&body)?;
    if status >= 400 {
        assert!(v["error"]["code"].is_string());
        assert!(v["error"]["message"].is_string());
        assert!(!v.to_string().contains("SECRET"));
    }
    Ok(v)
}
async fn get(app: &Router, url: &str, status: u16) -> Result<Value> {
    check(app, request(url).body(Body::empty())?, status).await
}
async fn post(app: &Router, url: &str, body: Value, status: u16) -> Result<Value> {
    check(
        app,
        request(url)
            .method("POST")
            .header("content-type", "application/json")
            .body(body.to_string().into())?,
        status,
    )
    .await
}
async fn subscribe(app: &Router) -> Result<Response> {
    let r = app
        .clone()
        .oneshot(request("/api/events").body(Body::empty())?)
        .await?;
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["x-accel-buffering"], "no");
    assert!(r.headers()["cache-control"].to_str()?.contains("no-cache"));
    Ok(r)
}

#[tokio::test]
async fn routes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("plugins");
    common::install(&root, Path::new("Cargo.toml"))?;
    let invalid = root.join("custos.echo/0.2.0");
    fs::rename(root.join("custos.echo/0.1.0"), &invalid)?;
    let manifest = invalid.join("plugin.toml");
    fs::write(
        &manifest,
        fs::read_to_string(&manifest)?.replace("0.1.0", "0.2.0"),
    )?;
    fs::write(
        invalid.join("schemas/echo.json"),
        r#"{"type":"invalid_type"}"#,
    )?;
    common::install(&root, Path::new("Cargo.toml"))?;
    fs::create_dir_all(root.join("broken/1"))?;
    fs::write(root.join("broken/1/plugin.toml"), "id = 42")?;

    timeout(Duration::from_secs(30), async {
        let host = Arc::new(PluginHost::load(&root, tmp.path(), Default::default()).await?);
        let engine =
            Arc::new(TaskEngine::open(&tmp.path().join("test.db"), host.clone(), None).await?);
        let (stop, rx) = watch::channel(false);
        let (streams, closed) = watch::channel(());
        let app = api::router(
            host,
            engine.clone(),
            root,
            4321,
            b"abc".to_vec(),
            stop.clone(),
            closed,
        );
        security(&app).await?;
        tasks(&app, tmp.path()).await?;
        presets(&app).await?;
        let stream = subscribe(&app).await?;
        let trigger = stop.clone();
        let body = futures_util::stream::once(async move {
            trigger.send_replace(true);
            Ok::<_, std::io::Error>("{}")
        });
        let late = request("/api/tasks")
            .method("POST")
            .body(Body::from_stream(body))?;
        let closed = check(&app, late, 503).await?;
        assert_eq!(closed["error"]["code"], "engine_closed");
        stop.send_replace(false);
        post(&app, "/api/shutdown", Value::Null, 202).await?;
        assert!(*rx.borrow());
        get(&app, "/api/plugins", 503).await?;
        drop(streams);
        assert!(to_bytes(stream.into_body(), 100).await?.is_empty());
        engine.shutdown().await?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    })
    .await?
}

async fn security(app: &Router) -> Result<()> {
    let health = || Request::builder().uri("/api/health");
    for req in [
        health(),
        health().header("host", "localhost"),
        health().header("host", "localhost:4322"),
        health().header("host", "evil:4321"),
        request("/api/health").header("host", "localhost:4321"),
        request("/api/health").header("origin", "http://127.0.0.1:4321"),
    ] {
        check(app, req.body(Body::empty())?, 403).await?;
    }
    assert_eq!(
        check(
            app,
            health()
                .header("host", "127.0.0.1:4321")
                .body(Body::empty())?,
            200
        )
        .await?,
        json!({"status":"ok"})
    );
    for path in [
        "/unknown",
        "/api/info",
        "/api/plugins",
        "/api/tasks",
        "/api/tasks/1",
        "/api/tasks/1/events",
        "/api/tasks/1/cancel",
        "/api/shutdown",
        "/api/events",
        "/api/presets",
        "/api/presets/1",
        "/api/presets/1/run",
    ] {
        let req = Request::builder()
            .uri(path)
            .header("host", "localhost:4321");
        check(app, req.body(Body::empty())?, 401).await?;
    }
    check(
        app,
        Request::builder()
            .uri("/api/info")
            .header("host", "localhost:4321")
            .header("authorization", "Bearer abd")
            .body(Body::empty())?,
        401,
    )
    .await?;
    assert_eq!(
        get(app, "/api/info", 200).await?["version"],
        env!("CARGO_PKG_VERSION")
    );
    for (path, status) in [
        ("/missing", 404),
        ("/api/shutdown", 405),
        ("/api/tasks/SECRET", 400),
        ("/api/tasks?limit=0", 400),
        ("/api/tasks?limit=101", 400),
    ] {
        get(app, path, status).await?;
    }
    for (body, mime, status) in [
        ("SECRET".into(), "text/plain", 415),
        ("{SECRET".into(), "application/json", 400),
        ("x".repeat(4194305), "application/json", 413),
    ] {
        check(
            app,
            request("/api/tasks")
                .method("POST")
                .header("content-type", mime)
                .body(Body::from(body))?,
            status,
        )
        .await?;
    }
    for (id, status) in [("-1", 400), ("abc", 400), ("1", 409)] {
        check(
            app,
            request("/api/events")
                .header("last-event-id", id)
                .body(Body::empty())?,
            status,
        )
        .await?;
    }
    Ok(())
}

async fn tasks(app: &Router, dir: &Path) -> Result<()> {
    catalog(app, dir).await?;
    let url = "/api/tasks";
    let create =
        |action: &str, input: Value| json!({"plugin":"custos.echo","action":action,"input":input});
    reject_invalid_tasks(app, url, &create).await?;
    let input = create("echo", json!({"text":"hi"}));
    post(app, url, input.clone(), 201).await?;
    while get(app, "/api/tasks/1", 200).await?["state"] != "failed" {
        tokio::task::yield_now().await
    }
    post(app, "/api/tasks/1/cancel", Value::Null, 409).await?;
    let mut stream = subscribe(app).await?.into_body().into_data_stream();
    let second = post(app, url, input, 201).await?;
    let frame = stream.next().await.ok_or("missing event")??;
    assert!(std::str::from_utf8(&frame)?.contains("\"task_id\":2"));
    let page = get(app, "/api/tasks?limit=1", 200).await?;
    assert_eq!(page["next"], second["id"]);
    let end = get(app, "/api/tasks?before=2&limit=1", 200).await?;
    assert_eq!(end["items"][0]["id"], 1);
    assert!(end["next"].is_null());
    let first = get(app, "/api/tasks/1/events?limit=1", 200).await?;
    assert_eq!(first["next"], 1);
    get(app, "/api/tasks/1/events?before=2", 400).await?;
    assert_eq!(
        get(app, "/api/tasks/1/events?after=1", 200).await?["items"][0]["id"],
        2
    );
    Ok(())
}

async fn send(app: &Router, method: &str, url: &str, body: Value, status: u16) -> Result<Value> {
    let req = request(url)
        .method(method)
        .header("content-type", "application/json")
        .body(body.to_string().into())?;
    check(app, req, status).await
}

async fn presets(app: &Router) -> Result<()> {
    let url = "/api/presets";
    let echo = |name: &str, text: Value| json!({"name":name,"plugin":"custos.echo","action":"echo","input":{"text":text}});
    assert_eq!(get(app, url, 200).await?["items"], json!([]));
    let made = post(app, url, echo("机房", json!("hi")), 201).await?;
    let one = format!("{url}/{}", made["id"]);
    assert_eq!(made["version"], 1);
    let listed = get(app, url, 200).await?;
    assert_eq!(listed["items"][0]["name"], "机房");
    assert!(listed["items"][0].get("input").is_none());

    let code = |v: Value| v["error"]["code"].clone();
    assert_eq!(
        code(post(app, url, echo("机房", json!("x")), 409).await?),
        "preset_exists"
    );
    assert_eq!(
        code(post(app, url, echo(" ", json!("x")), 422).await?),
        "invalid_name"
    );
    let bad = post(app, url, echo("b", json!(42)), 422).await?;
    assert_eq!(
        (&bad["error"]["code"], &bad["error"]["path"]),
        (&json!("invalid_input"), &json!("/text"))
    );
    let gone = json!({"name":"c","plugin":"custos.echo","action":"gone","input":{}});
    assert_eq!(code(post(app, url, gone, 404).await?), "unknown_action");
    post(app, url, json!({"name":"缺少字段"}), 422).await?;

    let run = format!("{one}/run");
    for (body, status) in [("{", 400), ("", 201)] {
        let req = request(&run).method("POST").body(Body::from(body))?;
        check(app, req, status).await?;
    }

    let mut exported = get(app, &one, 200).await?;
    exported["name"] = json!("副本");
    let copy = post(app, url, exported.clone(), 201).await?;
    assert_ne!(copy["id"], made["id"]);
    for key in ["plugin", "action", "input"] {
        assert_eq!(copy[key], made[key]);
    }

    edit_presets(app, url, &one, code).await?;
    Ok(())
}

#[test]
fn private_files_and_ownership() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("data");
    let config = files::Config {
        backup_dir: None,
        audit_days: custos_core::tasks::DEFAULT_AUDIT_DAYS,
        key_store: custos_platform::KeyStore::File(data.clone()),
        data: data.clone(),
        plugins: tmp.path().join("custom/plugins"),
        port: 0,
    };
    let _lock = config.lock()?;
    assert!(config.plugins.is_dir());
    let path = data.join("token");
    let token = config.token()?;
    assert_eq!(token.len(), 64);
    assert!(token.iter().all(u8::is_ascii_hexdigit));
    assert!(config.token()? == token);
    let runtime = files::Runtime::publish(data.clone(), 1234)?;
    let discovery = data.join("runtime.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for (p, mode) in [(&data, 0o700), (&discovery, 0o600), (&path, 0o600)] {
            assert_eq!(fs::metadata(p)?.permissions().mode() & 0o777, mode);
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(config.token().is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    }
    for bad in ["a".repeat(63), "z".repeat(64), "a".repeat(65)] {
        fs::write(&path, &bad)?;
        assert!(config.token().is_err());
        assert!(fs::read_to_string(&path)? == bad);
    }
    fs::write(&discovery, b"replacement")?;
    runtime.cleanup()?;
    assert_eq!(fs::read(discovery)?, b"replacement");
    Ok(())
}

#[tokio::test]
async fn heartbeat_and_engine_close() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let host = Arc::new(PluginHost::load(tmp.path(), tmp.path(), Default::default()).await?);
    let engine = Arc::new(TaskEngine::open(&tmp.path().join("test.db"), host.clone(), None).await?);
    let (stop, _) = watch::channel(false);
    let (_streams, closed) = watch::channel(());
    let app = api::router(
        host,
        engine.clone(),
        tmp.path().into(),
        4321,
        b"abc".to_vec(),
        stop,
        closed,
    );
    let mut body = subscribe(&app).await?.into_body().into_data_stream();
    tokio::time::pause();
    assert!(timeout(Duration::from_secs(14), body.next()).await.is_err());
    let comment = timeout(Duration::from_secs(2), body.next())
        .await?
        .ok_or("missing heartbeat")??;
    assert!(comment.starts_with(b":"));
    tokio::time::resume();
    let (shutdown, end) = tokio::join!(
        engine.shutdown(),
        timeout(Duration::from_secs(1), body.next())
    );
    shutdown?;
    assert!(end?.is_none());
    Ok(())
}

async fn edit_presets(
    app: &Router,
    url: &str,
    one: &str,
    code: impl Fn(Value) -> Value,
) -> Result<()> {
    let edit = |version: i64| json!({"version":version,"name":"机房 A","input":{"text":"new"}});
    assert_eq!(send(app, "PUT", one, edit(1), 200).await?["version"], 2);
    assert_eq!(
        code(send(app, "PUT", one, edit(1), 409).await?),
        "preset_conflict"
    );
    let task = post(app, &format!("{one}/run"), Value::Null, 201).await?;
    assert_eq!(task["input"]["text"], "new");
    let dangerous = json!({"name":"d","plugin":"custos.echo","action":"crash","input":{}});
    let id = post(app, url, dangerous, 201).await?["id"].clone();
    assert_eq!(
        code(post(app, &format!("{url}/{id}/run"), Value::Null, 428).await?),
        "confirmation_required"
    );

    let remove = |version| format!("{one}?version={version}");
    send(app, "DELETE", one, Value::Null, 400).await?;
    assert_eq!(
        code(send(app, "DELETE", &remove(1), Value::Null, 409).await?),
        "preset_conflict"
    );
    send(app, "DELETE", &remove(2), Value::Null, 204).await?;
    assert_eq!(code(get(app, one, 404).await?), "preset_not_found");
    post(app, &format!("{one}/run"), Value::Null, 404).await?;

    Ok(())
}

async fn catalog(app: &Router, dir: &Path) -> Result<()> {
    let catalog = get(app, "/api/plugins", 200).await?;
    assert!(!catalog.to_string().contains(&*dir.to_string_lossy()));
    assert_eq!(
        catalog["errors"][0]["path"],
        Path::new("broken").join("1").to_string_lossy().as_ref()
    );
    let reason = catalog["errors"][0]["message"]
        .as_str()
        .ok_or("missing reason")?;
    assert!(
        reason.contains("line 1") && reason.contains("42"),
        "{reason}"
    );
    let schema = catalog["errors"][1]["message"]
        .as_str()
        .ok_or("missing schema error")?;
    assert!(
        schema.contains("schemas/echo.json") && schema.contains("invalid_type"),
        "{schema}"
    );
    let action = &catalog["plugins"][0]["actions"][0];
    assert_eq!(action["input_schema"]["type"], "object");
    assert_eq!(action["risk"], "caution");
    assert_eq!(action["result_view"], "text");
    assert_eq!(action["mobile"], false);
    assert!(action.get("implements").is_some());

    Ok(())
}

async fn reject_invalid_tasks(
    app: &Router,
    url: &str,
    create: &impl Fn(&str, Value) -> Value,
) -> Result<()> {
    let rejected = post(app, url, create("crash", json!({})), 428).await?;
    assert_eq!(rejected["error"]["code"], "confirmation_required");
    assert_eq!(rejected["error"]["detail"], "confirm");
    post(app, url, create("missing", json!({})), 404).await?;
    let invalid = post(app, url, create("echo", json!({"text":42})), 422).await?;
    assert_eq!(invalid["error"]["path"], "/text");
    assert_eq!(invalid["error"]["rule"], "type");
    assert_eq!(get(app, url, 200).await?["items"], json!([]));
    get(app, "/api/tasks/1", 404).await?;
    get(app, "/api/tasks/1/events", 404).await?;
    post(app, "/api/tasks/1/cancel", Value::Null, 404).await?;

    Ok(())
}

#[test]
fn command_line_options() -> Result<()> {
    use custos_platform::KeyStore;
    let parse = |args: &[&str]| files::Config::parse(args.iter().map(|a| (*a).into()));
    let config = parse(&[
        "--data-dir",
        "/d",
        "--plugin-dir",
        "/p",
        "--backup-dir",
        "/b",
        "--port",
        "81",
        "--key-store",
        "keychain",
        "--audit-retention-days",
        "7",
    ])?;
    assert_eq!(config.data, Path::new("/d"));
    assert_eq!(config.plugins, Path::new("/p"));
    assert_eq!(config.backup_dir.as_deref(), Some(Path::new("/b")));
    assert_eq!((config.port, config.audit_days), (81, 7));
    assert!(matches!(config.key_store, KeyStore::Keychain));

    let config = parse(&["--data-dir", "/d", "--key-store", "file"])?;
    assert_eq!(config.plugins, Path::new("/d").join("plugins"));
    assert!(matches!(config.key_store, KeyStore::File(d) if d == Path::new("/d")));
    let same = custos_platform::default_data_dir().ok() == parse(&[]).ok().map(|c| c.data);
    assert!(same);

    for (args, reason) in [
        (&["--port"][..], "missing option value"),
        (&["--port", "x"], "invalid digit"),
        (&["--audit-retention-days", "0"], "zero"),
        (&["--key-store", "env"], "expected keychain or file"),
        (&["--verbose", "1"], "usage: custosd"),
    ] {
        let error = parse(args).err().ok_or("accepted")?.to_string();
        assert!(error.contains(reason), "{error}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shutdown_deadline_starts_with_stop() -> Result<()> {
    let (stop, stopping) = watch::channel(false);
    let mut deadline = std::pin::pin!(overdue(stopping));
    assert!(
        timeout(Duration::from_secs(60), &mut deadline)
            .await
            .is_err()
    );
    stop.send_replace(true);
    assert!(
        timeout(Duration::from_secs(12), &mut deadline)
            .await
            .is_err()
    );
    timeout(Duration::from_secs(2), deadline).await?;
    Ok(())
}
