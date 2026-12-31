use super::*;

const PASSWORD: &str = "T014-unique-原值\"\n\\one";
const REPLACEMENT: &str = "T014-unique-更新\t\\\"two";
const TOKEN: &str = "T014-unique-optional-token";

fn scan(bytes: &[u8]) -> Result {
    for secret in [PASSWORD, REPLACEMENT, TOKEN] {
        let encoded = serde_json::to_string(secret)?;
        for needle in [secret.as_bytes(), &encoded.as_bytes()[1..encoded.len() - 1]] {
            if bytes.windows(needle.len()).any(|w| w == needle) {
                return Err("credential leak".into());
            }
        }
    }
    Ok(())
}

impl Server {
    async fn checked(&self, method: &str, path: &str, body: Value, status: u16) -> Result<Value> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await?;
        let data = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let request = format!(
            "{method} /api/{path} HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            self.port,
            self.token,
            data.len()
        );
        stream.write_all(request.as_bytes()).await?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await?;
        scan(&bytes)?;
        let raw = std::str::from_utf8(&bytes)?;
        let (headers, body) = raw.split_once("\r\n\r\n").ok_or("invalid HTTP")?;
        assert_eq!(
            headers.split_whitespace().nth(1),
            Some(status.to_string().as_str()),
            "{method} {path}"
        );
        Ok(if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body)?
        })
    }

    async fn rotation_conflicts(&self, version: i64, body: Value) -> Result {
        let read = "connections/1";
        self.checked("POST", "connections/1/rotate", body, 409)
            .await?;
        self.checked(
            "PUT",
            read,
            json!({"version":version,"name":"db","environment":"test","config":{"host":"new"}}),
            409,
        )
        .await?;
        self.checked(
            "DELETE",
            &format!("{read}?version={version}"),
            Value::Null,
            409,
        )
        .await?;
        Ok(())
    }

    async fn wait_task(&self, id: i64, state: &str) -> Result<Value> {
        loop {
            let t = self
                .checked("GET", &format!("tasks/{id}"), Value::Null, 200)
                .await?;
            if !matches!(t["state"].as_str(), Some("queued" | "running")) {
                assert_eq!(t["state"], state, "{t}");
                self.checked("GET", &format!("tasks/{id}/events"), Value::Null, 200)
                    .await?;
                return Ok(t);
            }
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test]
async fn credentials_through_http() -> Result {
    assert!(scan(PASSWORD.as_bytes()).is_err());
    assert!(scan(&serde_json::to_vec(&json!({"message":PASSWORD}))?).is_err());
    let tmp = tempfile::tempdir()?;
    let data = tmp.path();
    common::install(&data.join("plugins"), &build_echo()?)?;
    let manifest = data.join("plugins/custos.echo/0.1.0/plugin.toml");
    let source = tokio::fs::read_to_string(&manifest).await?;
    tokio::fs::write(
        manifest,
        source
            + r#"
[[views]]
id="live"
title="实时"
action="test_connection"
"#,
    )
    .await?;
    timeout(Duration::from_secs(60), exercise(data)).await?
}

async fn exercise(data: &Path) -> Result {
    let log = tokio::fs::File::create(data.join("daemon.log"))
        .await?
        .into_std()
        .await;
    let child = daemon(data).stdout(log.try_clone()?).stderr(log).spawn()?;
    let mut s = Server::wait_ready(data, child).await?;
    let new = json!({"environment":"production","plugin":"custos.echo","name":"local","config":{"host":"first"},"secrets":{"password":PASSWORD,"token":TOKEN}});
    let task = |mode: &str| json!({"plugin":"custos.echo","action":"test_connection","connection_id":1,"input":{"mode":mode}});
    let edit = |version: i64, secrets: Value| json!({"environment":"test","version":version,"name":"updated","config":{"host":"second"},"secrets":secrets});
    let plugin = invalid_connections(&s, data, &new).await?;
    let saved = connection_views(&s, &new, plugin).await?;
    edit_connection(&s, new, saved, edit).await?;
    test_connection(&s, task).await?;
    bound_presets(&s).await?;
    draft_connection(&s).await?;
    connection_audit(&s).await?;
    let mut socket = TcpStream::connect(("127.0.0.1", s.port)).await?;
    let req = format!(
        "GET /api/events HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nLast-Event-ID: 0\r\n\r\n",
        s.port, s.token
    );
    socket.write_all(req.as_bytes()).await?;
    let mut events = BufReader::new(socket);
    let mut history = Vec::new();
    loop {
        let mut line = Vec::new();
        if events.read_until(b'\n', &mut line).await? == 0 {
            return Err("missing events".into());
        }
        history.extend_from_slice(&line);
        if let Some(data) = line.strip_prefix(b"data:") {
            let v: Value = serde_json::from_slice(data)?;
            if v["task_id"] == 6 && v["payload"]["state"] == "succeeded" {
                break;
            }
        }
    }
    scan(&history)?;
    assert!(history.starts_with(b"HTTP/1.0 200") || history.starts_with(b"HTTP/1.1 200"));
    drop(events);
    for file in ["tasks.db", "tasks.db-wal", "tasks.db-shm", "daemon.log"] {
        scan(&tokio::fs::read(data.join(file)).await?)?;
    }
    s.checked("POST", "shutdown", json!({}), 202).await?;
    assert!(s.child.wait().await?.success());
    let logs = tokio::fs::read(data.join("daemon.log")).await?;
    assert!(!logs.is_empty());
    scan(&logs)?;
    scan(&tokio::fs::read(data.join("tasks.db")).await?)?;
    Result::Ok(())
}

#[tokio::test]
async fn dangerous_routes_and_unclean_restart() -> Result {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path();
    common::install(&data.join("plugins"), &build_echo()?)?;
    timeout(Duration::from_secs(90), async {
        let mut s = Server::start(data).await?;
        let request = |action: &str| json!({"plugin":"custos.echo","action":action,"input":{}});
        let mut preset = request("crash");
        preset["name"] = json!("danger");
        s.checked("POST", "presets", preset, 201).await?;
        let route = "presets/1/run";
        for path in ["tasks", route] {
            let p = s
                .checked("POST", "tasks", request("crash_preview"), 201)
                .await?["id"]
                .as_i64()
                .ok_or("preview")?;
            s.wait_task(p, "succeeded").await?;
            let mut body = if path == "tasks" {
                request("crash")
            } else {
                json!({})
            };
            for (confirm, reason) in [
                (json!({}), "name"),
                (json!({"name":"异常退出"}), "preview_task"),
                (json!({"name":"异常退出 ","preview_task":p}), "name"),
            ] {
                body["confirm"] = confirm;
                let error = s.checked("POST", path, body.clone(), 428).await?;
                assert_eq!(error["error"]["code"], "confirmation_required");
                assert_eq!(error["error"]["detail"], reason);
            }
            body["confirm"] = json!({"name":"异常退出","preview_task":p});
            let id = s.checked("POST", path, body.clone(), 201).await?["id"]
                .as_i64()
                .ok_or("task")?;
            assert_eq!(s.wait_task(id, "failed").await?["error_code"], "exited");
            assert_eq!(
                s.checked("POST", path, body, 428).await?["error"]["detail"],
                "preview_used"
            );
        }
        let page = s
            .checked(
                "GET",
                "audit?action=crash&event=task.finished&limit=1",
                Value::Null,
                200,
            )
            .await?;
        let last = &page["items"][0];
        assert_eq!(last["task_id"], 4);
        assert_eq!(last["source"], "local");
        assert_eq!(last["id"], page["next"]);
        let next = format!(
            "audit?before={}&action=crash&event=task.finished&from=0&to={}",
            page["next"], last["created_at"]
        );
        let page = s.checked("GET", &next, Value::Null, 200).await?;
        assert_eq!(page["items"][0]["task_id"], 2);
        assert!(page["next"].is_null());
        for path in ["audit?limit=0", "audit?from=2&to=1", "audit?before=0"] {
            s.checked("GET", path, Value::Null, 400).await?;
        }
        s.checked("POST", "tasks", request("hang_preview"), 201)
            .await?;
        s.wait_task(5, "succeeded").await?;
        let mut hang = request("hang");
        hang["confirm"] = json!({"name":"挂起","preview_task":5});
        s.checked("POST", "tasks", hang, 201).await?;
        loop {
            let history = s.checked("GET", "tasks/6/events", Value::Null, 200).await?;
            if history["items"]
                .as_array()
                .ok_or("events")?
                .iter()
                .any(|e| e["kind"] == "progress")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
        s.child.kill().await?;
        let mut s = Server::start(data).await?;
        s.wait_task(6, "interrupted").await?;
        let audit = s.checked("GET", "audit", Value::Null, 200).await?;
        let rows = audit["items"].as_array().ok_or("audit")?;
        assert!(rows.iter().any(|r| r["task_id"] == 6
            && r["result"] == "interrupted"
            && r["risk"] == "dangerous"));
        assert!(
            rows.iter()
                .any(|r| r["event"] == "service.started"
                    && r["detail"] == "previous_unclean_shutdown")
        );
        s.checked("POST", "shutdown", json!({}), 202).await?;
        assert!(s.child.wait().await?.success());
        let mut s = Server::start(data).await?;
        let audit = s
            .checked("GET", "audit?event=service.stopped", Value::Null, 200)
            .await?;
        assert_eq!(audit["items"].as_array().ok_or("audit")?.len(), 1);
        s.checked("POST", "shutdown", json!({}), 202).await?;
        assert!(s.child.wait().await?.success());
        Result::Ok(())
    })
    .await?
}

#[tokio::test]
async fn out_of_range_numbers_do_not_interrupt_sibling() -> Result {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path();
    let plugins = data.join("plugins");
    tokio::task::spawn_blocking(move || -> Result {
        common::install(&plugins, &build_echo()?)?;
        fs::write(
            plugins.join("custos.echo/0.1.0/schemas/echo.json"),
            r#"{"type":"object"}"#,
        )?;
        Ok(())
    })
    .await??;
    timeout(Duration::from_secs(60), exercise_numbers(data)).await?
}

async fn exercise_numbers(data: &Path) -> Result {
    let mut s = Server::start(data).await?;
    let count =
        json!({"plugin":"custos.echo","action":"count","input":{"count":1,"interval_ms":60000}});
    s.checked("POST", "tasks", count, 201).await?;
    loop {
        let history = s.checked("GET", "tasks/1/events", Value::Null, 200).await?;
        if history["items"]
            .as_array()
            .ok_or("events")?
            .iter()
            .any(|v| v["kind"] == "progress")
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    let input: Value = serde_json::from_str(r#"{"text":"ok","a/b":[{"~n":1e400}]}"#)?;
    let invalid = json!({"name":"saved","plugin":"custos.echo","action":"echo","input":input});
    let draft: Value = serde_json::from_str(
        r#"{"environment":"test","name":"test","plugin":"custos.echo","config":{"host":"ok","ports":[-1e400]}}"#,
    )?;
    for (route, body, path) in [
        ("tasks", &invalid, "/a~1b/0/~0n"),
        ("presets", &invalid, "/a~1b/0/~0n"),
        ("connections", &draft, "/config/ports/0"),
        ("connections/test", &draft, "/config/ports/0"),
    ] {
        let reply = s.checked("POST", route, body.clone(), 422).await?;
        assert_eq!(reply["error"]["code"], "invalid_input");
        assert_eq!(reply["error"]["rule"], "number_out_of_range");
        assert_eq!(reply["error"]["path"], path);
    }
    let valid: Value = serde_json::from_str(
        r#"{"plugin":"custos.echo","action":"echo","input":{"text":"ok","n":[-9223372036854775808,18446744073709551615,1e300]}}"#,
    )?;
    assert_eq!(s.checked("POST", "tasks", valid, 201).await?["id"], 2);
    assert_eq!(s.wait_task(2, "succeeded").await?["result"]["text"], "ok");
    assert_eq!(
        s.checked("GET", "tasks/1", Value::Null, 200).await?["state"],
        "running"
    );
    s.checked("POST", "tasks/1/cancel", Value::Null, 202)
        .await?;
    s.wait_task(1, "cancelled").await?;
    s.checked("POST", "shutdown", json!({}), 202).await?;
    assert!(s.child.wait().await?.success());
    Result::Ok(())
}

#[path = "backups.rs"]
mod backups;

#[path = "schedules.rs"]
mod schedules;

#[tokio::test]
async fn rotate_through_http() -> Result {
    let tmp = tempfile::tempdir()?;
    let plugins = tmp.path().join("plugins");
    tokio::task::spawn_blocking(move || -> Result {
        common::install(&plugins, &build_echo()?)?;
        let manifest = plugins.join("custos.echo/0.1.0/plugin.toml");
        let mut source = fs::read_to_string(&manifest)?;
        source.push_str("\n[[views]]\nid='live'\ntitle='测试'\naction='test_connection'\n");
        fs::write(manifest, source)?;
        Ok(())
    })
    .await??;
    timeout(Duration::from_secs(90), exercise_rotation(tmp.path())).await?
}

async fn exercise_rotation(data: &Path) -> Result {
    let log = tokio::fs::File::create(data.join("daemon.log"))
        .await?
        .into_std()
        .await;
    let launch = || {
        daemon(data)
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()
    };
    let mut s = Server::wait_ready(data, launch()?).await?;
    let new = json!({"environment":"test","plugin":"custos.echo","name":"db","config":{"host":"local"},"secrets":{"password":PASSWORD}});
    s.checked("POST", "connections", new, 201).await?;
    s.checked("POST","schedules",json!({"name":"plan","plugin":"custos.echo","action":"test_connection","connection_id":1,"cron":"0 0 * * *","enabled":true,"input":{}}),201).await?;
    let route = "connections/1/rotate";
    let resolve = "connections/1/resolve";
    let read = "connections/1";
    let mut version = 1;
    for mode in ["wait", "cancel", "fail", "ok"] {
        let (body, id) = start_rotation(&s, mode, route).await?;
        if mode == "ok" {
            s.wait_task(id, "succeeded").await?;
        } else {
            if mode == "fail" {
                s.wait_task(id, "failed").await?;
            } else {
                pending_rotation(&s, id, resolve, version, &body).await?;
                if mode == "cancel" {
                    s.checked("POST", &format!("tasks/{id}/cancel"), Value::Null, 202)
                        .await?;
                    s.wait_task(id, "cancelled").await?;
                } else {
                    s.child.kill().await?;
                    s = Server::wait_ready(data, launch()?).await?;
                    s.wait_task(id, "interrupted").await?;
                }
            }
            resolve_rotation(&s, id, version, body, read, resolve, mode).await?;
        }
        version += 1;
        rotation_completed(&s, read, version, data).await?;
    }
    s.checked("POST", "shutdown", json!({}), 202).await?;
    assert!(s.child.wait().await?.success());
    scan(&tokio::fs::read(data.join("tasks.db")).await?)?;
    scan(&tokio::fs::read(data.join("daemon.log")).await?)
}

async fn resolve_rotation(
    s: &Server,
    id: i64,
    version: i64,
    body: Value,
    read: &str,
    resolve: &str,
    mode: &str,
) -> Result {
    assert_eq!(
        s.checked("GET", read, Value::Null, 200).await?["rotation_task"],
        id
    );
    s.rotation_conflicts(version, body).await?;
    s.checked("POST", "connections/1/test", Value::Null, 409)
        .await?;
    s.checked(
        "POST",
        "connections/test",
        json!({"id":1,"plugin":"custos.echo","name":"db","config":{"host":"local"}}),
        409,
    )
    .await?;
    s.checked(
        "POST",
        "views/custos.echo/live",
        json!({"connection_id":1,"input":{}}),
        409,
    )
    .await?;
    s.checked("POST", "schedules/1/run", Value::Null, 409)
        .await?;
    assert_eq!(
        s.checked("GET", "schedules/1", Value::Null, 200).await?["problem"]["code"],
        "credential_pending"
    );
    s.checked("POST", resolve, json!({"use":"staged"}), 409)
        .await?;
    for side in ["current", "staged"] {
        let probe = s
            .checked("POST", &format!("{read}/test?use={side}"), Value::Null, 201)
            .await?;
        s.wait_task(probe["id"].as_i64().ok_or("probe")?, "succeeded")
            .await?;
    }
    let side = if mode == "fail" { "staged" } else { "current" };
    s.checked("POST", resolve, json!({"use":side,"version":version}), 200)
        .await?;

    Ok(())
}

async fn start_rotation(s: &Server, mode: &str, route: &str) -> Result<(Value, i64)> {
    let input = match mode {
        "cancel" | "wait" => json!({"mode":"wait"}),
        "fail" => json!({"mode":"fail"}),
        _ => json!({}),
    };
    let preview=s.checked("POST","tasks",json!({"plugin":"custos.echo","action":"rotate_preview","input":input,"connection_id":1}),201).await?["id"].as_i64().ok_or("preview")?;
    s.wait_task(preview, "succeeded").await?;
    let confirm = json!({"name":"db","preview_task":preview});
    let body = json!({"confirm":confirm,"secrets":{"password":REPLACEMENT},"input":input});
    s.checked("POST","tasks",json!({"plugin":"custos.echo","action":"rotate","input":input,"connection_id":1,"confirm":confirm}),422).await?;
    s.checked(
        "POST",
        route,
        json!({"secrets":{"password":REPLACEMENT},"input":input}),
        428,
    )
    .await?;
    let t = s.checked("POST", route, body.clone(), 201).await?;
    assert_eq!(t["input"], input);
    let id = t["id"].as_i64().ok_or("task")?;

    Ok((body, id))
}

async fn connection_audit(s: &Server) -> Result {
    let audit = s
        .checked("GET", "audit?connection_id=1", Value::Null, 200)
        .await?;
    let entries = audit["items"].as_array().ok_or("audit")?;
    for event in [
        "connection.created",
        "connection.updated",
        "secret.changed",
        "connection.test",
        "connection.deleted",
    ] {
        assert!(entries.iter().any(|r| r["event"] == event));
    }
    assert!(entries.iter().all(|r| r["connection_id"] == 1));
    assert!(
        entries
            .iter()
            .filter(|r| r["event"] == "secret.changed")
            .all(|r| r["detail"] == "password" || r["detail"] == "token")
    );
    let audit = s.checked("GET", "audit", Value::Null, 200).await?;
    let entries = audit["items"].as_array().ok_or("audit")?;
    assert!(entries.iter().any(|r| r["event"] == "preset.deleted"));
    assert!(
        entries
            .iter()
            .any(|r| r["event"] == "connection.test" && r["task_id"] == 6)
    );

    Ok(())
}

async fn draft_connection(s: &Server) -> Result {
    let mut draft = json!({"id":1,"name":"draft","plugin":"custos.echo","config":{"host":"preview"},"secrets":{"token":TOKEN}});
    s.checked("POST", "connections/test", draft.clone(), 201)
        .await?;
    let result = s.wait_task(6, "succeeded").await?;
    assert_eq!(result["result"]["text"], "preview");
    assert!(result["connection_id"].is_null());
    draft["secrets"]["password"] = Value::Null;
    s.checked("POST", "connections/test", draft, 422).await?;
    let unchanged = s.checked("GET", "connections/1", Value::Null, 200).await?;
    assert_eq!(unchanged["config"]["host"], "second");
    assert_eq!(unchanged["secrets"], json!(["password"]));
    s.checked("DELETE", "presets/1?version=4", Value::Null, 204)
        .await?;
    s.checked("DELETE", "connections/1?version=3", Value::Null, 204)
        .await?;
    s.checked("GET", "connections/1", Value::Null, 404).await?;

    Ok(())
}

async fn bound_presets(s: &Server) -> Result {
    let mut preset =
        json!({"name":"p","plugin":"custos.echo","action":"test_connection","input":{}});
    s.checked("POST", "presets", preset.clone(), 201).await?;
    s.checked("POST", "presets/1/run", json!({}), 422).await?;
    preset["connection_id"] = json!(1);
    preset["version"] = json!(1);
    s.checked("PUT", "presets/1", preset, 200).await?;
    let mut change = json!({"version":2,"name":"renamed","input":{}});
    let kept = s.checked("PUT", "presets/1", change.clone(), 200).await?;
    assert_eq!(kept["connection_id"], 1);
    s.checked("GET", "presets", Value::Null, 200).await?;
    s.checked("GET", "presets/1", Value::Null, 200).await?;
    s.checked("POST", "presets/1/run", json!({}), 201).await?;
    assert_eq!(s.wait_task(5, "succeeded").await?["connection_id"], 1);
    let blocked = s
        .checked("DELETE", "connections/1?version=3", Value::Null, 409)
        .await?;
    assert_eq!(blocked["error"]["presets"], json!([1]));
    change["connection_id"] = Value::Null;
    change["version"] = json!(3);
    let unbound = s.checked("PUT", "presets/1", change, 200).await?;
    assert!(unbound["connection_id"].is_null());
    s.checked("POST", "presets/1/run", json!({}), 422).await?;

    Ok(())
}

async fn test_connection(s: &Server, task: impl Fn(&str) -> Value) -> Result {
    s.checked("POST", "connections/1/test", json!({}), 201)
        .await?;
    assert_eq!(
        s.wait_task(2, "succeeded").await?["result"]["text"],
        "second"
    );
    s.checked("POST", "tasks", task("fail"), 201).await?;
    assert_eq!(s.wait_task(3, "failed").await?["error_code"], "-32003");
    s.checked("POST", "tasks", task("wait"), 201).await?;
    loop {
        let events = s.checked("GET", "tasks/4/events", Value::Null, 200).await?;
        if events["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|v| v["kind"] == "progress"))
        {
            break;
        }
    }
    let blocked = s
        .checked("DELETE", "connections/1?version=3", Value::Null, 409)
        .await?;
    assert_eq!(blocked["error"]["tasks"], json!([4]));
    s.checked("POST", "tasks/4/cancel", json!({}), 202).await?;
    s.wait_task(4, "cancelled").await?;
    s.checked("GET", "tasks", Value::Null, 200).await?;
    let mine = s
        .checked("GET", "tasks?connection_id=1", Value::Null, 200)
        .await?;
    let ids: Vec<_> = mine["items"]
        .as_array()
        .ok_or("items")?
        .iter()
        .map(|t| t["id"].clone())
        .collect();
    assert_eq!(ids, [4, 3, 2]);
    let c = s.checked("GET", "connections/1", Value::Null, 200).await?;
    assert_eq!(c["last_test"]["task_id"], 4);
    assert_eq!(c["last_test"]["state"], "cancelled");
    assert_eq!(c["last_test"]["current"], true);

    Ok(())
}

async fn edit_connection(
    s: &Server,
    new: Value,
    saved: Value,
    edit: impl Fn(i64, Value) -> Value,
) -> Result {
    let mut another = new.clone();
    another["name"] = json!("  local  ");
    let conflict = s
        .checked("POST", "connections", another.clone(), 409)
        .await?;
    assert_eq!(conflict["error"]["code"], "connection_exists");
    another["name"] = json!("updated");
    s.checked("POST", "connections", another, 201).await?;
    let conflict = s
        .checked("PUT", "connections/1", edit(1, json!({})), 409)
        .await?;
    assert_eq!(conflict["error"]["code"], "connection_exists");
    s.checked("DELETE", "connections/2?version=1", Value::Null, 204)
        .await?;
    assert_eq!(saved["secrets"], json!(["password", "token"]));
    let list = s.checked("GET", "connections", Value::Null, 200).await?;
    assert_eq!(list["items"][0]["environment"], "production");
    let mut legacy = edit(1, json!({}));
    legacy
        .as_object_mut()
        .ok_or("object")?
        .remove("environment");
    let missing = s.checked("PUT", "connections/1", legacy, 422).await?;
    assert_eq!(missing["error"]["path"], "/environment");
    s.checked(
        "PUT",
        "connections/1",
        edit(1, json!({"password":null})),
        422,
    )
    .await?;
    s.checked("PUT", "connections/1", edit(1, json!({"token":null})), 200)
        .await?;
    s.checked("PUT", "connections/1", edit(1, json!({})), 409)
        .await?;
    s.checked("DELETE", "connections/1?version=1", Value::Null, 409)
        .await?;
    let c = s.checked("GET", "connections/1", Value::Null, 200).await?;
    assert_eq!(c["secrets"], json!(["password"]));
    assert_eq!(c["environment"], "test");
    s.checked(
        "PUT",
        "connections/1",
        edit(2, json!({"password":REPLACEMENT})),
        200,
    )
    .await?;

    Ok(())
}

async fn connection_views(s: &Server, new: &Value, plugin: Value) -> Result<Value> {
    let saved = s.checked("POST", "connections", new.clone(), 201).await?;
    assert_eq!(plugin["plugins"][0]["views"][0]["refresh"], 5);
    for (view, input, status) in [
        ("live", json!({}), 200),
        ("live", json!({"mode":"fail"}), 502),
        ("live", json!({"mode":"invalid"}), 422),
        ("test_connection", json!({}), 404),
        ("hang", json!({}), 404),
    ] {
        let reply = s
            .checked(
                "POST",
                &format!("views/custos.echo/{view}"),
                json!({"connection_id":1,"input":input}),
                status,
            )
            .await?;
        if status == 200 {
            assert_eq!(reply["output"]["text"], "first");
            assert_eq!(reply["events"][0]["kind"], "log");
            assert_eq!(reply["events"][1]["payload"]["message"], "Connected");
        }
    }

    let bare = json!({"connection_id":1});
    let reply = s
        .checked("POST", "views/custos.echo/live", bare, 200)
        .await?;
    assert_eq!(reply["output"]["text"], "first");

    Ok(saved)
}

async fn invalid_connections(s: &Server, data: &Path, new: &Value) -> Result<Value> {
    let plugin = s.checked("GET", "plugins", Value::Null, 200).await?;
    assert_eq!(
        plugin["plugins"][0]["connection"]["schema"]["properties"]["password"]["writeOnly"],
        true
    );
    for (field, value, status) in [
        ("config", json!({"host":"ok","password":PASSWORD}), 422),
        ("config", json!({}), 422),
        ("secrets", json!({"host":PASSWORD,"password":PASSWORD}), 422),
        ("secrets", json!({"password":[PASSWORD]}), 422),
        ("secrets", json!({}), 422),
        ("plugin", json!("absent"), 404),
        ("environment", json!("staging"), 422),
    ] {
        let mut invalid = new.clone();
        invalid[field] = value;
        s.checked("POST", "connections", invalid, status).await?;
    }
    let mut legacy = new.clone();
    legacy
        .as_object_mut()
        .ok_or("object")?
        .remove("environment");
    let missing = s
        .checked("POST", "connections", legacy.clone(), 422)
        .await?;
    assert_eq!(missing["error"]["path"], "/environment");
    s.checked("POST", "connections/test", legacy, 201).await?;
    assert_eq!(s.wait_task(1, "succeeded").await?["input"], json!({}));
    assert!(!data.join("master.key").exists());

    Ok(plugin)
}

async fn rotation_completed(s: &Server, read: &str, version: i64, data: &Path) -> Result {
    let c = s.checked("GET", read, Value::Null, 200).await?;
    assert!(c["rotation_task"].is_null());
    assert_eq!(c["version"], version);
    assert!(s.checked("GET", "schedules/1", Value::Null, 200).await?["problem"].is_null());
    s.checked("GET", "audit", Value::Null, 200).await?;
    for file in ["tasks.db", "tasks.db-wal", "tasks.db-shm", "daemon.log"] {
        scan(&tokio::fs::read(data.join(file)).await?)?;
    }

    Ok(())
}

async fn pending_rotation(
    s: &Server,
    id: i64,
    resolve: &str,
    version: i64,
    body: &Value,
) -> Result {
    loop {
        let history = s
            .checked("GET", &format!("tasks/{id}/events"), Value::Null, 200)
            .await?;
        if history["items"]
            .as_array()
            .ok_or("events")?
            .iter()
            .any(|v| v["kind"] == "progress")
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    s.checked("POST", resolve, json!({"use":"current"}), 409)
        .await?;
    s.rotation_conflicts(version, body.clone()).await?;

    Ok(())
}
