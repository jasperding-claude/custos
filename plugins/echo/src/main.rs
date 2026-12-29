use custos_plugin_sdk::{Context, Plugin};
use custos_protocol::{RpcError, code};
use serde_json::{Value, json};
use tokio::time::{Duration, sleep};

const ID: &str = "custos.echo";
const VERSION: &str = env!("CARGO_PKG_VERSION");

fn invalid() -> RpcError {
    RpcError {
        code: code::INVALID_PARAMS,
        message: "Invalid input".into(),
        data: None,
    }
}

async fn count(ctx: Context, input: Value) -> Result<Value, RpcError> {
    let n = input["count"]
        .as_u64()
        .filter(|n| (1..=10000).contains(n))
        .ok_or_else(invalid)?;
    let ms = input["interval_ms"]
        .as_u64()
        .filter(|ms| *ms <= 60000)
        .ok_or_else(invalid)?;
    ctx.progress(Some(0), "Starting").await;
    for i in 1..=n {
        tokio::select! {
            _ = ctx.cancelled() => return Err(ctx.cancelled_error()),
            _ = sleep(Duration::from_millis(ms)) => {}
        }
        ctx.progress(Some((100 * i / n) as u8), i.to_string()).await;
    }
    Ok(json!({"text":n.to_string()}))
}

async fn test_connection(ctx: Context, input: Value) -> Result<Value, RpcError> {
    let c = ctx.connection().ok_or_else(invalid)?;
    if c.secrets
        .get("password")
        .is_none_or(|p| p.expose().is_empty())
    {
        return Err(invalid());
    }
    ctx.log(custos_protocol::LogLevel::Info, "Checking connection")
        .await;
    ctx.progress(None, "Connected").await;
    match input["mode"].as_str() {
        Some("fail") => Err(RpcError {
            code: code::CONNECTION_FAILED,
            message: "Connection failed".into(),
            data: None,
        }),
        Some("wait") => {
            ctx.cancelled().await;
            Err(ctx.cancelled_error())
        }
        _ => Ok(json!({"text":c.config["host"]})),
    }
}

const ACTIONS: [&str; 5] = ["echo", "count", "crash", "hang", "test_connection"];

fn main() -> Result<(), custos_protocol::Error> {
    let [echo, counter, crash, hang, test] = ACTIONS;
    Plugin::new(ID, VERSION)
        .action(echo, |_, input| async move {
            let text = input["text"].as_str().ok_or_else(invalid)?;
            Ok(json!({"text": text}))
        })
        .action(counter, count)
        .action(test, test_connection)
        .action(crash, |_, _| async { std::process::exit(1) })
        .action(hang, |ctx, _| async move {
            ctx.progress(None, "Waiting").await;
            std::future::pending().await
        })
        .run()
}

#[test]
fn manifest_matches_registration() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = custos_protocol::Manifest::parse(include_str!("../plugin.toml"))?;
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.version.to_string(), VERSION);
    let mut names = Vec::new();
    for action in manifest.actions {
        names.push(action.id);
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(action.input_schema);
        let schema: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        assert_eq!(schema["type"], "object");
    }
    names.sort();
    let mut registered = ACTIONS;
    registered.sort();
    assert_eq!(names, registered);
    Ok(())
}
