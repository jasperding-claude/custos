mod common;
use common::*;
use custos_core::{Error, Event, PluginHost, Timeouts};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, BufRead, Read, Write},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};

fn peer(exe: &Path) -> Result {
    let name = exe
        .ancestors()
        .nth(2)
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .ok_or("id")?;
    let mut saved = Value::Null;
    let mut input = io::stdin().lock();
    loop {
        let mut line = String::new();
        if name == "bad_init" {
            println!("{}", json!({"jsonrpc":"2.0","id":"init","result":5}));
        }
        if input.read_line(&mut line)? == 0 {
            break;
        }
        let message: Value = serde_json::from_str(&line)?;
        let id = &message["id"];
        let params = &message["params"];
        match message["method"].as_str() {
            Some("initialize") => {
                if name.starts_with("storage_") {
                    saved = storage(params)?;
                }
                if name == "timeout" {
                    io::stderr().write_all(b"initialize received")?;
                    std::thread::park();
                    break;
                }
                let version = if name == "mismatch" { "0.2.0" } else { "0.1.0" };
                println!(
                    "{}",
                    json!({"jsonrpc":"2.0","id":id,"result":{"protocol_version":0,"plugin":{"id":name,"version":version}}})
                );
            }
            Some("action.invoke") => match name {
                "bad_result" => println!("{}", json!({"jsonrpc":"2.0","id":id,"result":5})),
                "bad_log" => println!(
                    "{}",
                    json!({"jsonrpc":"2.0","method":"task.log","params":{"task_id":7}})
                ),
                "asks" => ask_core(&mut input, id)?,
                "stuck" => std::thread::park(),
                "leaky" => {
                    leak_credentials(params, id)?;
                }
                n if n.starts_with("storage_") => println!(
                    "{}",
                    json!({
                        "jsonrpc":"2.0","id":id,"result":{"output":saved}
                    })
                ),
                n if n.starts_with("burst") || n == "unread" => {
                    burst(params, id)?;
                    if n == "unread" {
                        std::thread::park();
                    }
                    break;
                }
                "partial" => {
                    io::stdout().write_all(b"{")?;
                    break;
                }
                "invalid" => println!("invalid"),
                "oversize" => println!("{}", "x".repeat(4194305)),
                "finish" | "blocked" | "also_blocked" | "third_blocked" | "cancel_success" => {
                    saved = id.clone();
                    if name == "cancel_success" {
                        io::stderr().write_all(&[0xff; 100000])?;
                    }
                    println!(
                        "{}",
                        json!({"jsonrpc":"2.0","method":"task.log","params":{"task_id":params["task_id"],"level":"info","message":"ready"}})
                    );
                    if matches!(name, "blocked" | "also_blocked" | "third_blocked") {
                        input.read_exact(&mut [0])?;
                        println!(
                            "{}",
                            json!({"jsonrpc":"2.0","method":"task.log","params":{"task_id":"large","level":"info","message":"blocked"}})
                        );
                        std::thread::park();
                        break;
                    }
                }
                _ => {
                    println!("{}", json!({"jsonrpc":"2.0","id":"unknown","result":null}));
                    println!(
                        "{}",
                        json!({"jsonrpc":"2.0","id":id,"result":{"output":std::process::id()}})
                    );
                }
            },
            Some("action.cancel") => {
                println!(
                    "{}",
                    json!({"jsonrpc":"2.0","id":saved,"result":{"output":true}})
                );
            }
            Some("shutdown") => {
                if name == "finish" {
                    println!(
                        "{}",
                        json!({"jsonrpc":"2.0","id":saved,"result":{"output":true}})
                    );
                }
                let result = if name == "bad_shutdown" {
                    json!(5)
                } else {
                    Value::Null
                };
                println!("{}", json!({"jsonrpc":"2.0","id":id,"result":result}));
                break;
            }
            _ => return Err("unexpected method".into()),
        }
    }
    Ok(())
}

async fn invoke(host: &PluginHost, plugin: &str, task: &str) -> std::result::Result<Value, Error> {
    host.invoke(
        plugin,
        params(task, "hang_preview", json!({})),
        mpsc::channel(1).0,
    )
    .await
    .map(|v| v.output)
}

async fn ready(
    host: &Arc<PluginHost>,
    plugin: &'static str,
) -> Result<tokio::task::JoinHandle<std::result::Result<Value, Error>>> {
    let (tx, mut rx) = mpsc::channel(1);
    let h = host.clone();
    let job = tokio::spawn(async move {
        h.invoke(plugin, params("wait", "hang_preview", json!({})), tx)
            .await
            .map(|v| v.output)
    });
    assert!(matches!(rx.recv().await, Some(Event::Log(_))));
    Ok(job)
}

async fn fill_pipe(
    host: &Arc<PluginHost>,
    plugin: &'static str,
) -> tokio::task::JoinHandle<std::result::Result<custos_protocol::InvokeResult, Error>> {
    let h = host.clone();
    let (tx, mut rx) = mpsc::channel(1);
    let job = tokio::spawn(async move {
        h.invoke(
            plugin,
            params("large", "echo", json!({"text":"x".repeat(1024*1024)})),
            tx,
        )
        .await
    });
    assert!(matches!(rx.recv().await, Some(Event::Log(_))));
    assert!(matches!(
        invoke(host, plugin, "wait").await,
        Err(Error::Duplicate)
    ));
    job
}

async fn check_initialize_timeout(root: &Path, exe: &Path) -> Result {
    let status = tokio::process::Command::new(exe)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .status()
        .await?;
    assert!(status.success());
    let host = PluginHost::load(
        root,
        root,
        Timeouts {
            initialize: Duration::from_secs(1),
            ..Timeouts::default()
        },
    )
    .await?;
    assert!(host.load_errors().is_empty(), "{:?}", host.load_errors());
    let (a, b) = tokio::join!(invoke(&host, "timeout", "a"), invoke(&host, "timeout", "b"));
    assert!(matches!(a, Err(Error::InitializeTimeout)));
    assert!(matches!(b, Err(Error::Backoff)));

    assert_eq!(
        host.stderr("timeout").as_deref(),
        Some(b"initialize received".as_slice())
    );
    host.shutdown().await;
    let host = Arc::new(load(root).await?);
    let h = host.clone();
    let starting = tokio::spawn(async move { invoke(&h, "timeout", "c").await });
    while host.stderr("timeout").is_none_or(|text| text.is_empty()) {
        tokio::task::yield_now().await;
    }
    host.shutdown().await;
    assert!(matches!(starting.await?, Err(Error::Closed)));
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let dir = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff"));
        let host = PluginHost::load(root, dir, Timeouts::default()).await?;
        let result = invoke(&host, "timeout", "d").await;
        assert!(matches!(result, Err(Error::Startup)));
    }
    Ok(())
}

async fn check(host: Arc<PluginHost>) -> Result {
    protocol_errors(&host).await?;
    cancellation(&host).await?;
    backpressure(&host).await?;
    let finish = ready(&host, "finish").await?;
    let mut tasks = Vec::new();
    for plugin in ["blocked", "also_blocked", "third_blocked"] {
        tasks.push((ready(&host, plugin).await?, fill_pipe(&host, plugin).await));
    }
    timeout(Duration::from_millis(650), host.shutdown()).await?;
    assert_eq!(finish.await??, true);
    for (wait, large) in tasks {
        assert!(matches!(wait.await?, Err(Error::Closed)));
        assert!(matches!(large.await?, Err(Error::Closed)));
    }
    Ok(())
}

fn main() -> Result {
    let exe = env::current_exe()?;
    if exe.file_stem().is_some_and(|n| n == "plugin") {
        return peer(&exe);
    }
    let root = tempfile::tempdir()?;
    for i in 0..12 {
        install(root.path(), &exe, &format!("burst{i}"), "0.1.0")?;
    }
    for name in [
        ID,
        "leaky",
        "storage_a",
        "storage_b",
        "storage_blocked",
        "finish",
        "unread",
        "invalid",
        "partial",
        "oversize",
        "mismatch",
        "cancel_success",
        "blocked",
        "also_blocked",
        "third_blocked",
        "bad_init",
        "bad_result",
        "bad_log",
        "bad_shutdown",
        "asks",
    ] {
        install(root.path(), &exe, name, "0.1.0")?;
    }
    let views = tempfile::tempdir()?;
    for id in ["leaky", "partial", "burst_view", "stuck"] {
        let path = install(views.path(), &exe, id, "0.1.0")?.join("plugin.toml");
        let source = std::fs::read_to_string(&path)?;
        std::fs::write(
            path,
            source
                + r#"
[[views]]
id="live"
title="实时"
action="test_connection"
"#,
        )?;
    }
    let isolated = tempfile::tempdir()?;
    let timeout_dir = install(isolated.path(), &exe, "timeout", "0.1.0")?;
    let timeout_exe = timeout_dir.join(format!("plugin{}", env::consts::EXE_SUFFIX));
    let base = root.path().join("plugin-data");
    std::fs::create_dir(&base)?;
    std::fs::write(base.join("storage_blocked"), b"occupied")?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            timeout(
                Duration::from_secs(30),
                check_initialize_timeout(isolated.path(), &timeout_exe),
            )
            .await??;
            timeout(Duration::from_secs(120), async {
                let host = Arc::new(load(root.path()).await?);
                for name in ["storage_a", "storage_b"] {
                    let path = base.join(name);
                    assert!(!path.exists());
                    assert_eq!(invoke(&host, name, "probe").await?, json!(path));
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o700);
                    }
                }
                assert!(matches!(
                    invoke(&host, "storage_blocked", "probe").await,
                    Err(Error::Startup)
                ));
                check_redaction(&host).await?;
                check_views(views.path()).await?;
                check(host).await
            })
            .await?
        })
}

async fn check_redaction(host: &PluginHost) -> Result {
    let secret = "alpha\t\"\\beta\n";
    for fail in [false, true] {
        let input = if fail {
            json!({"mode":"fail"})
        } else {
            json!({})
        };
        let mut p = params("test", "test_connection", input);
        p.connection = json!({"id":1,"name":"test","config":{"host":"local"},"secrets":{"password":secret,"token":"短短短短短"},"staged":null});
        let (tx, mut rx) = mpsc::channel(1);
        let events = async {
            assert!(matches!(rx.recv().await,Some(Event::Log(v)) if v.message=="log ***"));
            assert!(
                matches!(rx.recv().await,Some(Event::Progress(v)) if v.message=="progress \"***\"")
            );
        };
        let (result, ()) = tokio::join!(host.invoke("leaky", p, tx), events);
        assert!(!format!("{result:?}").contains("alpha"));
        if fail {
            assert!(
                matches!(result,Err(Error::Action(e)) if e.message=="***" && e.data==Some(json!(["***"])))
            );
        } else {
            assert_eq!(result?.output, json!([{"***":["***","短短短短短"]}]));
        }
    }
    assert_eq!(host.stderr("leaky"), Some(Vec::new()));
    Ok(())
}

async fn abandoned_views_block_new_ones(
    engine: &custos_core::tasks::TaskEngine,
    id: i64,
) -> Result {
    let first = engine.query_view("stuck", "live", id, json!({}));
    assert!(timeout(Duration::from_secs(2), first).await.is_err());
    let next = engine
        .query_view("stuck", "live", id, json!({"mode":"fail"}))
        .await;
    assert_eq!(next.err(), Some(custos_core::tasks::TaskError::ViewBusy));
    Ok(())
}

async fn check_views(root: &Path) -> Result {
    use custos_core::tasks::{ConnectionInput, TaskEngine, TaskError};
    let host = Arc::new(load(root).await?);
    let engine = TaskEngine::open_with_keys(
        &root.join("db"),
        host.clone(),
        None,
        Arc::new(custos_platform::KeyStore::File(root.into())),
    )
    .await?;
    let secret = "live-credential\\\"\n";
    for name in ["leaky", "burst_view", "partial", "stuck"] {
        let saved = engine
            .create_connection(
                name,
                ConnectionInput {
                    metrics_enabled: None,
                    name: name.into(),
                    environment: Some("test".into()),
                    config: json!({"host":"local"}),
                    secrets: [(
                        "password".into(),
                        Some(custos_protocol::Secret::new(secret.into())),
                    )]
                    .into(),
                },
            )
            .await?;
        if name != "leaky" {
            assert!(matches!(
                engine
                    .query_view("leaky", "live", saved.id, json!({}))
                    .await,
                Err(TaskError::ConnectionInvalid)
            ));
        }
        if name == "stuck" {
            abandoned_views_block_new_ones(&engine, saved.id).await?;
            continue;
        }
        let result = engine.query_view(name, "live", saved.id, json!({})).await;
        match name {
            "leaky" => {
                let reply = result?;
                assert!(!serde_json::to_string(&reply)?.contains("live-credential"));
                assert_eq!(reply.events[0]["payload"]["message"], "log ***");
                assert_eq!(reply.events[1]["payload"]["percent"], 42);
                let failure = engine
                    .query_view(name, "live", saved.id, json!({"mode":"fail"}))
                    .await;
                assert!(matches!(failure,Err(TaskError::ViewFailed(m)) if m=="***"));
                assert_eq!(host.stderr(name), Some(Vec::new()));
            }
            "burst_view" => {
                let reply = result?;
                assert!(reply.truncated);
                assert_eq!(reply.events.len(), 128);
            }
            _ => assert!(matches!(result, Err(TaskError::ViewFailed(_)))),
        }
    }
    assert!(engine.list(None, 10).await?.is_empty());
    assert_eq!(engine.max_event_id().await?, 0);
    engine.shutdown().await?;
    Ok(())
}

async fn backpressure(host: &Arc<PluginHost>) -> Result {
    for i in 0..12 {
        let name = format!("burst{i}");
        let (tx, mut rx) = mpsc::channel(1);
        let call = host.invoke(&name, params("burst", "hang_preview", json!({})), tx);
        let consume = async {
            for n in 0..500 {
                tokio::task::yield_now().await;
                assert!(
                    matches!(rx.recv().await,Some(Event::Log(log)) if log.message==n.to_string())
                );
            }
        };
        let (answer, ()) = tokio::join!(call, consume);
        assert_eq!(answer?.output, true);
    }
    let (tx, rx) = mpsc::channel(1);
    let h = host.clone();
    let unread = tokio::spawn(async move {
        h.invoke("unread", params("full", "hang_preview", json!({})), tx)
            .await
    });
    while rx.is_empty() {
        tokio::task::yield_now().await;
    }
    host.cancel("unread", "full").await?;
    assert!(matches!(unread.await?, Err(Error::CancelTimeout)));
    drop(rx);

    Ok(())
}

async fn cancellation(host: &Arc<PluginHost>) -> Result {
    let success = ready(host, "cancel_success").await?;
    host.cancel("cancel_success", "wait").await?;
    assert_eq!(success.await??, true);
    while host.stderr("cancel_success") != Some(vec![0xff; 65536]) {
        tokio::task::yield_now().await;
    }
    let wait = ready(host, "blocked").await?;
    let large = fill_pipe(host, "blocked").await;
    host.cancel("blocked", "wait").await?;
    assert!(matches!(wait.await?, Err(Error::CancelTimeout)));
    assert!(matches!(large.await?, Err(Error::CancelTimeout)));
    let abandoned = ready(host, "blocked").await?;
    let sibling = fill_pipe(host, "blocked").await;
    abandoned.abort();
    assert!(matches!(sibling.await?, Err(Error::CancelTimeout)));

    Ok(())
}

async fn protocol_errors(host: &PluginHost) -> Result {
    assert!(host.load_errors().is_empty(), "{:?}", host.load_errors());
    let (a, b) = tokio::join!(invoke(host, ID, "a"), invoke(host, ID, "b"));
    assert_eq!(a?, b?);
    assert!(matches!(
        invoke(host, "partial", "bad").await,
        Err(Error::Exited)
    ));
    for name in ["invalid", "oversize", "bad_init", "bad_result", "bad_log"] {
        assert!(matches!(
            invoke(host, name, "bad").await,
            Err(Error::Protocol)
        ));
    }
    assert!(matches!(
        invoke(host, "mismatch", "m").await,
        Err(Error::Mismatch)
    ));
    let answer = invoke(host, "asks", "q").await?;
    assert_eq!(answer["id"], "q");
    assert_eq!(answer["error"]["code"], -32601);
    internal_parameters_are_rejected(host).await?;
    abandoned_calls_are_skipped(host).await?;

    Ok(())
}

fn storage(params: &Value) -> Result<Value> {
    let dir = &params["data_dir"];
    if !Path::new(dir.as_str().ok_or("missing data_dir")?).is_dir() {
        return Err("missing directory at initialize".into());
    }
    Ok(dir.clone())
}

fn ask_core(input: &mut impl BufRead, id: &Value) -> Result {
    let log = json!({"task_id":"gone","level":"info","message":"stray"});
    println!(
        "{}\n{}\n{}",
        json!({"jsonrpc":"2.0","method":"custom.event","params":{}}),
        json!({"jsonrpc":"2.0","method":"task.log","params":log}),
        json!({"jsonrpc":"2.0","id":"q","method":"core.unknown"})
    );
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    let answer: Value = serde_json::from_str(&answer)?;
    println!(
        "{}",
        json!({"jsonrpc":"2.0","id":id,"result":{"output":answer}})
    );
    Ok(())
}

fn burst(params: &Value, id: &Value) -> Result {
    let mut output = Vec::new();
    for i in 0..500 {
        let log = json!({"task_id":params["task_id"],"level":"info","message":i.to_string()});
        let message = json!({"jsonrpc":"2.0","method":"task.log","params":log});
        writeln!(output, "{message}")?;
    }
    let done = json!({"jsonrpc":"2.0","id":id,"result":{"output":true}});
    writeln!(output, "{done}")?;
    io::stdout().write_all(&output)?;
    Ok(())
}

async fn internal_parameters_are_rejected(host: &PluginHost) -> Result {
    let mut p = params("w", "hang_preview", json!({}));
    p.workspace = Some("/tmp".into());
    let result = host.invoke(ID, p, mpsc::channel(1).0).await;
    assert!(matches!(result, Err(Error::Unknown)));
    let p = params("c", "test_connection", json!({}));
    let result = host.invoke(ID, p, mpsc::channel(1).0).await;
    assert!(matches!(result, Err(Error::InvalidInput { path, .. }) if path == "/connection"));
    Ok(())
}

async fn abandoned_calls_are_skipped(host: &PluginHost) -> Result {
    for plugin in ["bad_shutdown", ID] {
        host.cancel(plugin, "idle").await?;
        tokio::select! {
            biased;
            _ = invoke(host, plugin, "dropped") => return Err("finished before drop".into()),
            () = std::future::ready(()) => (),
        }
        assert!(invoke(host, plugin, "dropped").await?.is_u64());
    }
    Ok(())
}

fn leak_credentials(params: &Value, id: &Value) -> Result {
    let secret = &params["connection"]["secrets"]["password"];
    let raw = secret.as_str().ok_or("missing secret")?;
    let task = &params["task_id"];
    writeln!(io::stderr(), "{raw}")?;
    println!(
        "{}",
        json!({"jsonrpc":"2.0","method":"task.log","params":{"task_id":task,"level":"info","message":format!("log {raw}")}})
    );
    println!(
        "{}",
        json!({"jsonrpc":"2.0","method":"task.progress","params":{"task_id":task,"percent":42,"message":format!("progress {secret}")}})
    );
    if params["input"]["mode"] == "fail" {
        println!(
            "{}",
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32003,"message":raw,"data":[secret]}})
        );
    } else {
        println!(
            "{}",
            json!({"jsonrpc":"2.0","id":id,"result":{"output":[{raw:[secret,"短短短短短"]}]}})
        );
    }

    Ok(())
}
