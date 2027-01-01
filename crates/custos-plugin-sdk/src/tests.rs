#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "The isolated panic hook test deliberately panics and checks setup failures"
)]
use super::*;
use custos_protocol::{MessageReader, code};
use serde_json::json;
use tokio::{
    io::{AsyncWriteExt, DuplexStream},
    sync::Notify,
    time::{Duration, timeout},
};

struct Peer(DuplexStream, MessageReader<DuplexStream>);

async fn exercise(plugin: Plugin, test: impl AsyncFnOnce(Peer)) {
    let (tx, input) = tokio::io::duplex(512);
    let (output, rx) = tokio::io::duplex(64);
    timeout(Duration::from_secs(6), async {
        let (result, ()) = tokio::join!(
            plugin.serve(input, output),
            test(Peer(tx, MessageReader::new(rx)))
        );
        result.unwrap()
    })
    .await
    .unwrap()
}

impl Peer {
    async fn send(&mut self, mut msg: Value) {
        msg["jsonrpc"] = json!("2.0");
        self.0
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn read(&mut self) -> Value {
        serde_json::to_value(self.1.read().await.unwrap().unwrap()).unwrap()
    }
    async fn response(&mut self, id: i32) -> Value {
        let response = self.read().await;
        assert_eq!(response["id"], id);
        response
    }
    async fn init(&mut self, version: u32) -> Value {
        self.send(json!({"method":"initialize","id":1,"params":{"protocol_versions":[version],"core_version":"1","locale":"zh","data_dir":"."}})).await;
        self.response(1).await
    }
    async fn ready(&mut self) {
        assert_eq!(
            self.init(0).await["result"],
            json!({"protocol_version":0,"plugin":{"id":"test","version":"1.0.0"}})
        )
    }
    async fn invoke(&mut self, id: i32, task: &str, action: &str) {
        self.send(json!({"id":id,"method":"action.invoke","params":{"task_id":task,"action":action,"input":{},"connection":null}})).await
    }
    async fn cancel(&mut self, task: &str) {
        self.send(json!({"method":"action.cancel","params":{"task_id":task}}))
            .await
    }
}

fn plugin() -> Plugin {
    Plugin::new("test", "1.0.0").action("ok", |_, input| async move { Ok(input) })
}

#[tokio::test]
async fn handshake_and_recovery() {
    exercise(plugin(), async |mut p| {
        p.cancel("x").await;
        p.send(json!({"method":"initialize"})).await;
        p.invoke(2, "x", "ok").await;
        assert_eq!(p.response(2).await["error"]["code"], code::INVALID_REQUEST);
        assert_eq!(p.init(3).await["error"]["code"], code::INVALID_PARAMS);
        p.ready().await;
        assert_eq!(p.init(0).await["error"]["code"], code::INVALID_REQUEST);
        p.0.write_all(b"{bad json\n").await.unwrap();
        p.send(json!({"method":"unknown"})).await;
        p.send(json!({"method":"unknown","id":3})).await;
        assert_eq!(p.response(3).await["error"]["code"], -32601);
        p.send(json!({"method":"action.invoke","params":{},"id":4}))
            .await;
        assert_eq!(p.response(4).await["error"]["code"], -32602);
        p.invoke(5, "x", "unknown").await;
        assert_eq!(p.response(5).await["error"]["code"], -32002);
        p.invoke(6, "x", "ok").await;
        assert_eq!(p.response(6).await["result"]["output"], json!({}));
    })
    .await
}

#[tokio::test]
async fn concurrent_panic_duplicate_and_cancel() {
    let plugin = plugin()
        .action("panic", |_, _| async { panic!("private detail") })
        .action("wait", |ctx, _| async move {
            ctx.progress(None, "ready").await;
            ctx.cancelled().await;
            Err(ctx.cancelled_error())
        });
    exercise(plugin, async |mut p| {
        p.ready().await;
        p.cancel("x").await;
        p.invoke(2, "x", "wait").await;
        assert_eq!(p.read().await["method"], "task.progress");
        p.invoke(3, "x", "ok").await;
        assert_eq!(p.response(3).await["error"]["code"], -32602);
        p.invoke(4, "y", "panic").await;
        let error = p.response(4).await;
        assert_eq!(error["error"]["code"], -32006);
        assert!(!error.to_string().contains("private detail"));
        p.cancel("x").await;
        p.cancel("x").await;
        assert_eq!(p.response(2).await["error"]["code"], -32001);
        p.cancel("x").await;
        p.invoke(5, "x", "ok").await;
        assert!(p.response(5).await["result"].is_object());
    })
    .await
}

#[tokio::test]
async fn ordered_notifications_and_retained_context() {
    let (tx, mut rx) = mpsc::channel(1);
    let plugin = plugin().action("many", move |ctx, _| {
        let tx = tx.clone();
        async move {
            tx.send(ctx.clone()).await.unwrap();
            for i in 0..100 {
                ctx.log(LogLevel::Info, i.to_string()).await;
                ctx.progress(Some(i), "step").await;
            }
            Ok(Value::Null)
        }
    });
    exercise(plugin, async move |mut p| {
        p.ready().await;
        p.invoke(2, "x", "many").await;
        let retained = rx.recv().await.unwrap();
        for i in 0..100 {
            let log = p.read().await;
            assert_eq!(log["method"], "task.log");
            assert_eq!(log["params"]["message"], i.to_string());
            let progress = p.read().await;
            assert_eq!(progress["method"], "task.progress");
            assert_eq!(progress["params"]["percent"], i);
        }
        assert!(p.response(2).await["result"].is_object());
        retained.log(LogLevel::Warn, "late").await;
        retained.progress(None, "late").await;
        p.invoke(3, "x", "ok").await;
        assert!(p.response(3).await["result"].is_object());
    })
    .await
}

#[tokio::test]
async fn cancellation_reaches_backpressured_handler() {
    let (tx, mut rx) = mpsc::channel(2);
    let plugin = plugin().action("flood", move |ctx, _| {
        let tx = tx.clone();
        async move {
            for i in 0..10000 {
                if i == 16 {
                    tx.send("busy").await.unwrap();
                }
                tokio::select! {
                    biased;
                    _ = ctx.cancelled() => break,
                    _ = ctx.log(LogLevel::Info, "x".repeat(128)) => {}
                }
            }
            tx.send("done").await.unwrap();
            Err(ctx.cancelled_error())
        }
    });
    exercise(plugin, async move |mut p| {
        p.ready().await;
        p.invoke(2, "x", "flood").await;
        assert_eq!(rx.recv().await, Some("busy"));
        p.cancel("x").await;
        assert_eq!(rx.recv().await, Some("done"));
        for _ in 0..=17 {
            let msg = p.read().await;
            if msg["id"] == 2 {
                assert_eq!(msg["error"]["code"], -32001);
                return;
            }
            assert_eq!(msg["method"], "task.log");
        }
        panic!("unbounded log queue")
    })
    .await
}

#[tokio::test]
async fn completion_races_cancel_once() {
    let finish = Arc::new(Notify::new());
    let signal = finish.clone();
    let plugin = plugin().action("race", move |ctx, _| {
        let signal = signal.clone();
        async move {
            ctx.progress(None, "ready").await;
            signal.notified().await;
            Ok(Value::Null)
        }
    });
    exercise(plugin, async move |mut p| {
        p.ready().await;
        p.invoke(2, "x", "race").await;
        assert_eq!(p.read().await["method"], "task.progress");
        finish.notify_one();
        p.cancel("x").await;
        let result = p.response(2).await;
        assert_eq!(result["result"], json!({"output":null}));
        p.invoke(3, "x", "ok").await;
        assert!(p.response(3).await["result"].is_object());
    })
    .await
}

#[tokio::test]
async fn oversized_result_is_local() {
    exercise(
        plugin().action("large", |_, _| async {
            Ok(Value::String("x".repeat(4 * 1024 * 1024)))
        }),
        async |mut p| {
            p.ready().await;
            p.invoke(2, "x", "large").await;
            assert_eq!(p.response(2).await["error"]["code"], -32006);
            p.invoke(3, "x", "ok").await;
            assert!(p.response(3).await["result"].is_object());
        },
    )
    .await
}

#[tokio::test]
async fn successful_commit_survives_cancellation() {
    let plugin = plugin().action("commit", |ctx, _| async move {
        ctx.progress(Some(255), "committing").await;
        ctx.cancelled().await;
        ctx.log(LogLevel::Info, "cleanup").await;
        Ok(json!("committed"))
    });
    exercise(plugin, async |mut p| {
        p.ready().await;
        p.invoke(2, "x", "commit").await;
        assert_eq!(p.read().await["params"]["percent"], 100);
        p.cancel("x").await;
        let log = p.read().await;
        assert_eq!(log["method"], "task.log");
        assert_eq!(log["params"]["message"], "cleanup");
        assert_eq!(p.response(2).await["result"]["output"], "committed");
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn shutdown_and_eof_drain_cleanup_before_exit() {
    for shutdown in [true, false] {
        let plugin = plugin().action("cleanup", |ctx, _| async move {
            ctx.progress(None, "ready").await;
            ctx.cancelled().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            ctx.log(LogLevel::Info, "cleaned").await;
            Err(ctx.cancelled_error())
        });
        exercise(plugin, async move |mut p| {
            p.ready().await;
            p.invoke(2, "x", "cleanup").await;
            assert_eq!(p.read().await["method"], "task.progress");
            let start = tokio::time::Instant::now();
            if shutdown {
                p.send(json!({"id":3,"method":"shutdown"})).await;
                p.invoke(4, "new", "ok").await;
            } else {
                p.0.shutdown().await.unwrap();
            }
            assert_eq!(p.read().await["params"]["message"], "cleaned");
            assert_eq!(p.response(2).await["error"]["code"], -32001);
            if shutdown {
                assert_eq!(
                    p.response(3).await,
                    json!({"jsonrpc":"2.0","id":3,"result":null})
                );
            }
            assert!(p.1.read().await.unwrap().is_none());
            assert_eq!(start.elapsed(), Duration::from_secs(1));
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn shutdown_deadline_only_applies_to_active_calls() {
    for hang in [false, true] {
        let plugin = plugin().action("hang", |ctx, _| async move {
            ctx.progress(None, "ready").await;
            ctx.cancelled().await;
            ctx.log(LogLevel::Info, "still running").await;
            std::future::pending().await
        });
        exercise(plugin, async move |mut p| {
            p.ready().await;
            if hang {
                p.invoke(2, "x", "hang").await;
                assert_eq!(p.read().await["method"], "task.progress");
            }
            let start = tokio::time::Instant::now();
            p.send(json!({"id":3,"method":"shutdown"})).await;
            if hang {
                assert_eq!(p.read().await["params"]["message"], "still running");
                assert_eq!(start.elapsed(), Duration::ZERO);
            }
            assert_eq!(
                p.response(3).await,
                json!({"jsonrpc":"2.0","id":3,"result":null})
            );
            assert_eq!(
                start.elapsed(),
                Duration::from_secs(if hang { 3 } else { 0 })
            );
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn eof_limits_blocked_output() {
    let plugin = plugin().action("cleanup", |ctx, _| async move {
        ctx.progress(None, "ready").await;
        ctx.cancelled().await;
        ctx.log(LogLevel::Info, "x".repeat(1024)).await;
        Err(ctx.cancelled_error())
    });
    let start = tokio::time::Instant::now();
    exercise(plugin, async |mut p| {
        p.ready().await;
        p.invoke(2, "x", "cleanup").await;
        assert_eq!(p.read().await["method"], "task.progress");
        p.0.shutdown().await.unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(matches!(p.1.read().await, Err(Error::Truncated)));
    })
    .await;
    assert_eq!(start.elapsed(), Duration::from_secs(4));
}

#[tokio::test(start_paused = true)]
async fn truncated_input_waits_for_cleanup_and_preserves_error() {
    let plugin = plugin().action("cleanup", |ctx, _| async move {
        ctx.progress(None, "ready").await;
        ctx.cancelled().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        ctx.log(LogLevel::Info, "cleaned").await;
        Err(ctx.cancelled_error())
    });
    let (tx, input) = tokio::io::duplex(512);
    let (output, rx) = tokio::io::duplex(64);
    let mut p = Peer(tx, MessageReader::new(rx));
    timeout(Duration::from_secs(5), async {
        let (result, ()) = tokio::join!(plugin.serve(input, output), async {
            p.ready().await;
            p.invoke(2, "x", "cleanup").await;
            assert_eq!(p.read().await["method"], "task.progress");
            p.0.write_all(br#"{"jsonrpc":"2.0","#).await.unwrap();
            p.0.shutdown().await.unwrap();
            assert_eq!(p.read().await["params"]["message"], "cleaned");
            assert_eq!(p.response(2).await["error"]["code"], -32001);
        });
        assert!(matches!(result, Err(Error::Truncated)));
    })
    .await
    .unwrap();
}

#[test]
fn panic_hook_reports_location_only() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    const CHILD: &str = "CUSTOS_TEST_PANIC_CHILD";
    if std::env::var_os(CHILD).is_some() {
        plugin()
            .action("panic", |_, _| async { panic!("private payload") })
            .run()
            .unwrap();
        return;
    }

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::panic_hook_reports_location_only",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocol_versions":[0],"core_version":"1","locale":"zh","data_dir":"."}}
{"jsonrpc":"2.0","id":2,"method":"action.invoke","params":{"task_id":"x","action":"panic","input":{},"connection":null}}
"#).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("panic hook child timed out");
        }
        std::thread::yield_now();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains("private payload"));
    let line = stderr
        .trim()
        .strip_prefix(&format!("Plugin panic at {}:", file!()))
        .unwrap();
    assert!(line.parse::<u32>().unwrap() > 0);
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("-32006"));
    assert!(!stdout.contains("private payload"));
}

#[tokio::test]
async fn malformed_parameters_are_rejected_without_starting() {
    exercise(plugin(), async |mut p| {
        for params in [json!([]), json!({})] {
            p.send(json!({"id":2,"method":"initialize","params":params}))
                .await;
            assert_eq!(p.response(2).await["error"]["code"], code::INVALID_PARAMS);
        }
        p.ready().await;
        p.send(json!({"method":"action.cancel","params":[]})).await;
        p.send(json!({"id":3,"method":"action.invoke","params":[]}))
            .await;
        assert_eq!(p.response(3).await["error"]["code"], code::INVALID_PARAMS);
        p.send(json!({"id":4,"method":"shutdown","params":{"force":true}}))
            .await;
        assert_eq!(p.response(4).await["error"]["code"], code::INVALID_PARAMS);
        p.send(json!({"id":5,"method":"shutdown","params":[]}))
            .await;
        assert_eq!(p.response(5).await["result"], Value::Null);
    })
    .await
}

#[tokio::test]
async fn oversized_log_is_dropped() {
    let plugin = plugin().action("large", |ctx, _| async move {
        ctx.log(LogLevel::Info, "x".repeat(4 * 1024 * 1024)).await;
        ctx.log(LogLevel::Info, "after").await;
        Ok(Value::Null)
    });
    exercise(plugin, async |mut p| {
        p.ready().await;
        p.invoke(2, "x", "large").await;
        assert_eq!(p.read().await["params"]["message"], "after");
        assert!(p.response(2).await["result"].is_object());
    })
    .await
}

#[tokio::test(start_paused = true)]
async fn closed_output_cancels_running_actions() {
    let (tx, mut cancelled) = mpsc::channel(1);
    let plugin = plugin().action("wait", move |ctx, _| {
        let tx = tx.clone();
        async move {
            ctx.log(LogLevel::Info, "started").await;
            ctx.cancelled().await;
            ctx.log(LogLevel::Info, "too late").await;
            tx.send(()).await.unwrap();
            Ok(Value::Null)
        }
    });
    let (tx, input) = tokio::io::duplex(512);
    let (output, rx) = tokio::io::duplex(512);
    let mut p = Peer(tx, MessageReader::new(rx));
    let (result, _tx) = tokio::join!(plugin.serve(input, output), async {
        p.ready().await;
        p.invoke(2, "x", "wait").await;
        assert_eq!(p.read().await["params"]["message"], "started");
        let Peer(tx, reader) = p;
        drop(reader);
        let mut p = Peer(tx, MessageReader::new(tokio::io::duplex(1).0));
        p.send(json!({"id":3,"method":"unknown"})).await;
        p.0
    });
    assert!(matches!(
        result,
        Err(Error::Io(std::io::ErrorKind::BrokenPipe))
    ));
    assert_eq!(cancelled.recv().await, Some(()));
}
