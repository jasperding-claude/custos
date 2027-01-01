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

const ACTIONS: [&str; 13] = [
    "crash_preview",
    "hang_preview",
    "echo",
    "count",
    "crash",
    "hang",
    "test_connection",
    "backup",
    "restore_preview",
    "restore",
    "test_backup",
    "rotate_preview",
    "rotate",
];

fn main() -> Result<(), custos_protocol::Error> {
    let [
        preview_crash,
        preview_hang,
        echo,
        counter,
        crash,
        hang,
        test,
        create,
        preview_restore,
        apply_restore,
        try_restore,
        preview_rotate,
        rotate,
    ] = ACTIONS;
    Plugin::new(ID, VERSION)
        .action(echo, |_, input| async move {
            let text = input["text"].as_str().ok_or_else(invalid)?;
            Ok(json!({"text": text}))
        })
        .action(counter, count)
        .action(test, test_connection)
        .action(preview_rotate, |_, _| async {
            Ok(json!({"text":"模拟凭据轮换"}))
        })
        .action(rotate, |ctx, input| async move {
            let c = ctx.connection().ok_or_else(invalid)?;
            if c.staged.as_ref().and_then(|s| s.get("password")).is_none() {
                return Err(invalid());
            }
            test_connection(ctx, input).await
        })
        .action(create, backup)
        .action(try_restore, restore)
        .action(preview_restore, async |ctx, input| {
            let mut out = restore(ctx, input.clone()).await?;
            match input["before"].as_str().unwrap_or("none") {
                "none" => (),
                "skip" => out["backup_before"] = Value::Null,
                "invalid" => out["backup_before"] = json!({"action":"count","input":{}}),
                mode => out["backup_before"] = json!({"action":"backup","input":{"mode":mode}}),
            }
            Ok(out)
        })
        .action(apply_restore, restore)
        .action(preview_crash, |_, _| async {
            Ok(json!({"text":"回显插件将立即退出，同一进程中的其他任务也会失败。"}))
        })
        .action(preview_hang, |_, _| async {
            Ok(json!({"text":"任务将一直挂起，取消超时会终止回显插件及其并发任务。"}))
        })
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

mod platform {
    #[cfg(unix)]
    pub use std::os::unix::fs::symlink;
    #[cfg(windows)]
    pub use std::os::windows::fs::symlink_file as symlink;
}
const DATA: &[u8] = b"Custos echo backup";
const SUM: &str = "0be0555378b109608395c1d3f6af7e5f064ccb6f323234dde78013209a207d14";

fn io_error(e: std::io::Error) -> RpcError {
    RpcError {
        code: code::EXECUTION_FAILED,
        message: if e.kind() == std::io::ErrorKind::StorageFull {
            "备份磁盘空间已耗尽"
        } else {
            "Backup I/O failed"
        }
        .into(),
        data: None,
    }
}
async fn backup(ctx: Context, input: Value) -> Result<Value, RpcError> {
    let dir = ctx.workspace().ok_or_else(invalid)?.to_owned();
    let mode = input["mode"].as_str().unwrap_or("success").to_owned();
    let wait = mode == "wait";
    let output=tokio::task::spawn_blocking(move||{
        use std::fs;
        let mut name="echo.txt";
        let path=dir.join(name);
        fs::write(&path,DATA).map_err(io_error)?;
        match mode.as_str(){
            "fail"=>return Err(invalid()),
            "disk_full"=>return Err(io_error(std::io::ErrorKind::StorageFull.into())),
            "escape"=>name="../echo.txt",
            "extra"=>fs::write(dir.join("extra"),DATA).map_err(io_error)?,
            "hardlink"=>fs::hard_link(&path,dir.join("copy")).map_err(io_error)?,
            "symlink"=>{fs::remove_file(&path).map_err(io_error)?; platform::symlink("../.owner",&path).map_err(io_error)?;}
            _=>()
        }
        let sum=if mode=="mismatch"{"0".repeat(64)}else{SUM.into()};
        Ok(json!({"text":"echo","summary":{"kind":"echo"},"artifacts":[{"path":name,"size":DATA.len(),"sha256":sum}]}))
    }).await.map_err(worker_error)??;
    if wait {
        ctx.progress(None, "Waiting").await;
        ctx.cancelled().await;
        return Err(ctx.cancelled_error());
    }
    Ok(output)
}

async fn restore(ctx: Context, _: Value) -> Result<Value, RpcError> {
    let before = ctx
        .backup_before()
        .map(|b| (b.id, b.summary["kind"] == "echo"));
    tokio::task::spawn_blocking(move || {
        let [a] = ctx.artifacts() else {
            return Err(invalid());
        };
        if a.summary["kind"] != "echo"
            || a.sha256 != SUM
            || a.size != DATA.len() as u64
            || !std::path::Path::new(&a.path).is_absolute()
            || std::fs::read(&a.path).map_err(io_error)? != DATA
        {
            return Err(invalid());
        }
        Ok(json!({"text":"echo","before":before}))
    })
    .await
    .map_err(worker_error)?
}

fn worker_error(_: tokio::task::JoinError) -> RpcError {
    invalid()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interrupted_worker() {
        let job = tokio::spawn(std::future::pending::<()>());
        job.abort();
        assert_eq!(
            worker_error(job.await.unwrap_err()).code,
            code::INVALID_PARAMS
        );
    }
}
