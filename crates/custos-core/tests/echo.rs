mod common;
use common::*;
use custos_core::tasks::{Confirmation, TaskEngine, TaskError};
use custos_core::{Error, Event, PluginHost};
use custos_protocol::code;
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command, sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::timeout};

fn build_echo() -> Result<PathBuf> {
    let out = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "-p",
            "custos-echo",
            "--message-format=json",
        ])
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in out.stdout.split(|b| *b == b'\n') {
        if let Ok(v) = serde_json::from_slice::<Value>(line)
            && v["target"]["name"] == "custos-echo"
            && let Some(path) = v["executable"].as_str()
        {
            return Ok(path.into());
        }
    }
    Err("echo binary missing".into())
}

async fn echo(host: &PluginHost, text: &str) -> Result {
    let answer = host
        .invoke(
            ID,
            params(text, "echo", json!({"text":text})),
            mpsc::channel(1).0,
        )
        .await?;
    assert_eq!(answer.output["text"], text);
    Ok(())
}

async fn wait_for(engine: &TaskEngine, id: i64, state: &str) -> Result {
    let mut sub = engine.subscribe(0);
    loop {
        let ev = sub.next().await?;
        if ev.task_id == id && (ev.kind == state || ev.payload["state"] == state) {
            return Ok(());
        }
    }
}

async fn confirmed(engine: &TaskEngine, action: &str, title: &str) -> Result<i64> {
    let preview = engine
        .create(ID, &format!("{action}_preview"), json!({}))
        .await?
        .summary
        .id;
    wait_for(engine, preview, "succeeded").await?;
    let confirm = Confirmation {
        name: Some(title.into()),
        preview_task: Some(preview),
    };
    Ok(engine
        .create_confirmed(ID, action, json!({}), None, Some(confirm))
        .await?
        .summary
        .id)
}

async fn failed(engine: &TaskEngine, id: i64, code: &str) -> Result {
    wait_for(engine, id, "failed").await?;
    assert_eq!(engine.get(id).await?.error_code.as_deref(), Some(code));
    Ok(())
}

async fn exercise(host: Arc<PluginHost>, path: PathBuf) -> Result {
    check_notifications(&host).await?;
    let task = |id: &'static str, action: &'static str| {
        let host = host.clone();
        let (tx, rx) = mpsc::channel(1);
        let input = if action == "count" {
            json!({"count":10,"interval_ms":60000})
        } else {
            json!({})
        };
        (
            tokio::spawn(async move { host.invoke(ID, params(id, action, input), tx).await }),
            rx,
        )
    };
    let (count, mut events) = task("long", "count");
    assert!(events.recv().await.is_some());
    oversized_input(&host).await?;
    cancel_count(&host, count).await?;

    let engine = TaskEngine::open(&path, host.clone(), None).await?;
    confirm_required(&host, &engine).await?;
    for crash in [true, false] {
        let hang = confirmed(&engine, "hang", "挂起").await?;
        let (other, mut more) = task("other", "count");
        wait_for(&engine, hang, "progress").await?;
        assert!(more.recv().await.is_some());
        if crash {
            let id = confirmed(&engine, "crash", "异常退出").await?;
            failed(&engine, id, "exited").await?;
            failed(&engine, hang, "exited").await?;
            assert!(matches!(other.await?, Err(Error::Exited)));
        } else {
            engine.cancel(hang).await?;
            failed(&engine, hang, "cancel_timeout").await?;
            assert!(matches!(other.await?, Err(Error::CancelTimeout)));
        }
        echo(&host, "recovered").await?;
    }
    shutdown(&host, &engine).await?;
    Ok(())
}

#[tokio::test]
async fn lifecycle() -> Result {
    timeout(Duration::from_secs(90), async {
        let root = tokio::task::spawn_blocking(|| -> Result<_> {
            let root = tempfile::tempdir()?;
            install(root.path(), &build_echo()?, ID, "0.1.0")?;
            Ok(root)
        })
        .await??;
        let host = Arc::new(load(root.path()).await?);
        timeout(
            Duration::from_secs(60),
            exercise(host, root.path().join("tasks.db")),
        )
        .await?
    })
    .await?
}

#[tokio::test]
async fn discovery() -> Result {
    timeout(Duration::from_secs(30), async {
        let root = tokio::task::spawn_blocking(|| -> Result<_> {
            let root = tempfile::tempdir()?;
            let exe = root.path().join("dummy");
            fs::write(&exe, "")?;
            let add = |id, v| install(root.path(), &exe, id, v);
            for v in ["0.9.0", "0.10.0", "0.10.0-rc.1"] {
                add(ID, v)?;
            }
            let bad = add(ID, "1.0.0")?;
            fs::write(
                bad.join("schemas/echo.json"),
                r#"{"$defs":{"bad":{"$ref":"https://example.invalid"}}}"#,
            )?;
            fs::rename(add("wrong", "1.0.0")?, root.path().join("wrong/2.0.0"))?;
            fs::rename(
                add("old", "1.0.0")?.parent().ok_or("path")?,
                root.path().join("new"),
            )?;
            let missing = add("missing", "1.0.0")?.join("plugin.toml");
            fs::write(
                &missing,
                fs::read_to_string(&missing)?
                    .replace(&custos_platform::platform_key(), "unsupported"),
            )?;
            #[cfg(unix)]
            for (id, path) in [("escape", "plugin"), ("schema", "schemas/echo.json")] {
                let target = add(id, "1.0.0")?.join(path);
                fs::remove_file(&target)?;
                std::os::unix::fs::symlink(&exe, target)?;
            }
            Ok(root)
        })
        .await??;
        let host = load(root.path()).await?;
        assert_eq!(
            host.plugins()
                .map(|p| p.version.to_string())
                .collect::<Vec<_>>(),
            ["0.10.0"]
        );
        assert_eq!(host.load_errors().len(), if cfg!(unix) { 6 } else { 4 });
        assert!(
            host.load_errors()
                .values()
                .any(|e| e.contains("missing entry"))
        );
        let result = host
            .invoke(
                ID,
                params(
                    "invalid",
                    "count",
                    json!({"count":"password-secret","interval_ms":1}),
                ),
                mpsc::channel(1).0,
            )
            .await;
        let Err(error) = result else {
            return Err("invalid input accepted".into());
        };
        assert!(!format!("{error:?} {error}").contains("password-secret"));
        assert!(matches!(error,Error::InvalidInput{path,rule} if path=="/count"&&rule=="type"));
        let start = |name| {
            host.invoke(
                ID,
                params(name, "hang_preview", json!({})),
                mpsc::channel(1).0,
            )
        };
        let (first, second) = tokio::join!(start("a"), start("b"));
        assert!(matches!(first, Err(Error::Startup)));
        assert!(matches!(second, Err(Error::Backoff)));
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn engine_count_and_cancel() -> Result {
    timeout(Duration::from_secs(90), async {
        let root = tokio::task::spawn_blocking(|| -> Result<_> {
            let root = tempfile::tempdir()?;
            install(root.path(), &build_echo()?, ID, "0.1.0")?;
            Ok(root)
        })
        .await??;
        let host = Arc::new(load(root.path()).await?);
        timeout(Duration::from_secs(30), async {
            let engine =
                custos_core::tasks::TaskEngine::open(&root.path().join("tasks.db"), host, None)
                    .await?;
            let mut events = engine.subscribe(engine.max_event_id().await?);
            for (interval, state) in [(0, "succeeded"), (60000, "cancelled")] {
                let task = engine
                    .create(ID, "count", json!({"count":1,"interval_ms":interval}))
                    .await?;
                let id = task.summary.id;
                for expected in ["queued", "running"] {
                    let ev = events.next().await?;
                    assert_eq!(ev.task_id, id);
                    assert_eq!(ev.payload["state"], expected);
                }
                assert_eq!(events.next().await?.payload["percent"], 0);
                if interval == 0 {
                    assert_eq!(events.next().await?.payload["percent"], 100);
                } else {
                    engine.cancel(id).await?;
                }
                assert_eq!(events.next().await?.payload["state"], state);
                assert_eq!(engine.get(id).await?.summary.state, state);
            }
            engine.shutdown().await?;
            Result::Ok(())
        })
        .await?
    })
    .await?
}

async fn confirm_required(host: &PluginHost, engine: &TaskEngine) -> Result {
    assert!(matches!(
        engine.create(ID, "hang", json!({})).await,
        Err(TaskError::ConfirmationRequired("confirm"))
    ));
    assert!(
        matches!(host.invoke(ID,params("direct","hang",json!({})),mpsc::channel(1).0).await,Err(Error::InvalidInput{rule,..}) if rule=="confirmation_required")
    );

    Ok(())
}

async fn oversized_input(host: &PluginHost) -> Result {
    let oversized = host
        .invoke(
            ID,
            params(
                "oversized",
                "echo",
                json!({"text":"\n".repeat(2*1024*1024)}),
            ),
            mpsc::channel(1).0,
        )
        .await;
    assert!(
        matches!(oversized,Err(Error::InvalidInput{path,rule}) if path.is_empty() && rule.contains("4 MiB"))
    );
    echo(host, "still-running").await?;

    Ok(())
}

async fn check_notifications(host: &PluginHost) -> Result {
    assert!(host.load_errors().is_empty(), "{:?}", host.load_errors());
    let (a, b) = tokio::join!(echo(host, "first"), echo(host, "second"));
    a?;
    b?;
    let (tx, mut rx) = mpsc::channel(4);
    host.invoke(
        ID,
        params("order", "count", json!({"count":1,"interval_ms":0})),
        tx,
    )
    .await?;
    for expected in [0, 100] {
        assert!(matches!(rx.try_recv()?,Event::Progress(p) if p.percent==Some(expected)));
    }
    let (discard, receiver) = mpsc::channel(1);
    drop(receiver);
    host.invoke(
        ID,
        params("discard", "count", json!({"count":4,"interval_ms":0})),
        discard,
    )
    .await?;

    Ok(())
}

async fn shutdown(host: &PluginHost, engine: &TaskEngine) -> Result {
    let hung = confirmed(engine, "hang", "挂起").await?;
    wait_for(engine, hung, "progress").await?;
    host.shutdown().await;
    failed(engine, hung, "closed").await?;
    engine.shutdown().await?;
    assert!(matches!(
        host.invoke(ID, params("closed", "hang", json!({})), mpsc::channel(1).0)
            .await,
        Err(Error::Closed)
    ));

    Ok(())
}

async fn cancel_count(
    host: &PluginHost,
    count: tokio::task::JoinHandle<std::result::Result<custos_protocol::InvokeResult, Error>>,
) -> Result {
    for _ in 0..2 {
        host.cancel(ID, "long").await?;
    }
    assert!(matches!(count.await?,Err(Error::Action(e)) if e.code==code::CANCELLED));
    host.cancel(ID, "long").await?;

    Ok(())
}
