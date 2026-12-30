//! MySQL 插件。只为只读视图保留连接。
mod cache;
use client::{Db, Fault};
use custos_plugin_sdk::{Context, Plugin};
use custos_protocol::code;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::time::Duration;
mod client;
mod dump;
mod feed;
mod filter;
mod grants;
mod metrics;
mod overview;
mod password;
mod restore;
mod scan;
mod sessions;
mod tools;

type Result<T = Value> = std::result::Result<T, Fault>;

/// 单个动作的总时限。各查询另有更短的时限。
const LIMIT: Duration = Duration::from_secs(120);

fn item(label: &str, value: impl Into<Value>) -> Value {
    json!({"label":label,"value":value.into()})
}

fn table(columns: &[(&str, &str)], rows: Vec<Value>, notes: Vec<String>) -> Value {
    let columns: Vec<_> = columns
        .iter()
        .map(|(key, title)| {
            let mut column = json!({"key":key,"title":title});
            if matches!(*key, "seconds" | "blocking_seconds") {
                column["format"] = json!("duration");
            }
            column
        })
        .collect();
    json!({"columns":columns,"rows":rows,"notes":notes})
}

/// 秒数转为便于阅读的时长。
fn duration(seconds: u64) -> String {
    let (d, h, m, s) = (
        seconds / 86400,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
    );
    match (d, h, m) {
        (0, 0, 0) => format!("{s} 秒"),
        (0, 0, _) => format!("{m} 分 {s} 秒"),
        (0, _, _) => format!("{h} 小时 {m} 分"),
        _ => format!("{d} 天 {h} 小时"),
    }
}

const ACTIONS: [&str; 19] = [
    "metrics",
    "test_connection",
    "overview",
    "sessions",
    "locks",
    "kill_session_preview",
    "kill_session",
    "check_tools",
    "backup",
    "export",
    "restore_preview",
    "restore",
    "verify_backup",
    "import_preview",
    "import",
    "change_password_preview",
    "change_password",
    "discard_password_preview",
    "discard_password",
];

async fn run(
    cache: Arc<cache::Cache>,
    ctx: Context,
    name: &str,
    input: Value,
) -> std::result::Result<Value, custos_protocol::RpcError> {
    static CLEAN: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    CLEAN.get_or_init(|| tools::clean(&ctx)).await;
    if ctx.is_view()
        && matches!(name, "overview" | "sessions" | "locks")
        && let Some(id) = ctx.connection().and_then(|c| c.id)
    {
        return tokio::select! {
            biased;
            _=ctx.cancelled()=>Err(ctx.cancelled_error()),
            result=tokio::time::timeout(Duration::from_secs(28),cache.query(&ctx,name,&input,id))=>Ok(result.map_err(|_|Fault::timeout())??),
        };
    }
    if matches!(name, "backup" | "export") {
        // 用时随数据量增长，不设总时限，由其自行处理取消。
        return Ok(dump::run(&ctx, name, &input).await?);
    }
    match name {
        "restore" => return Ok(restore::restore(&ctx, &input).await?),
        "verify_backup" => return Ok(restore::verify(&ctx).await?),
        "import" => return Ok(restore::import(&ctx, &input).await?),
        _ => (),
    }
    let work = async {
        let mut db = if name == "sessions" {
            cache.open(&ctx).await?
        } else {
            Db::open(&ctx).await?
        };
        let output = match name {
            "change_password_preview"
            | "change_password"
            | "discard_password_preview"
            | "discard_password" => {
                password::run(&ctx, &mut db, name, &input)
                    .await
                    .map_err(|mut e| {
                        if name == "change_password"
                            && matches!(
                                e.reason,
                                "read_only"
                                    | "permission_denied"
                                    | "password_policy"
                                    | "current_required"
                            )
                        {
                            e.message.push_str("。服务端拒绝了修改，请先测试原密码");
                        }
                        e
                    })
            }
            "metrics" => metrics::sample(&ctx, &mut db).await,
            "test_connection" => overview::test(&mut db).await,
            "overview" => overview::overview(&mut db, false).await,
            "sessions" => {
                let own = cache.own(&db);
                sessions::list(&mut db, &input, &own).await
            }
            "locks" => sessions::locks(&mut db).await,
            "restore_preview" => restore::preview(&ctx, &mut db, &input).await,
            "import_preview" => restore::import_preview(&ctx, &mut db, &input).await,
            "check_tools" => tools::check(&ctx, &db).await,
            "kill_session_preview" => sessions::preview(&mut db, &input).await,
            "kill_session" => return sessions::check(&mut db, &input).await.map(|s| (db, s)),
            _ => Err(Fault::new("invalid_input", "未知动作")),
        };
        db.close().await;
        output.map(|v| (db, v))
    };
    let (db, output) = tokio::select! {
        biased;
        // 放弃连接会关闭套接字，查询在服务端另有执行时限。
        _ = ctx.cancelled() => return Err(ctx.cancelled_error()),
        result = tokio::time::timeout(LIMIT, work) => {
            result.map_err(|_| Fault::timeout()).flatten().map_err(custos_protocol::RpcError::from)?
        }
    };
    if name == "kill_session" {
        // 指令一旦发出便无法撤回，此后不响应取消，返回真实结果。
        return Ok(sessions::kill(db, output).await?);
    }
    Ok(output)
}

fn main() -> std::result::Result<(), custos_protocol::Error> {
    // SDK 仅启用了计时器。所有调用共用插件自己的 I/O 驱动。
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let mut plugin = Plugin::new("custos.mysql", env!("CARGO_PKG_VERSION"));
    let cache = Arc::new(cache::Cache::default());
    for name in ACTIONS {
        let cache = cache.clone();
        let handle = rt.handle().clone();
        plugin = plugin.action(name, move |ctx, input| {
            let job = handle.spawn(run(cache.clone(), ctx, name, input));
            async move {
                job.await.map_err(|_| custos_protocol::RpcError {
                    code: code::EXECUTION_FAILED,
                    message: "内部错误".into(),
                    data: None,
                })?
            }
        });
    }
    let result = plugin.run();
    rt.shutdown_background();
    result
}

#[test]
fn durations() {
    for (s, text) in [
        (0, "0 秒"),
        (61, "1 分 1 秒"),
        (3600, "1 小时 0 分"),
        (90000, "1 天 1 小时"),
    ] {
        assert_eq!(duration(s), text);
    }
}

#[test]
fn manifest_matches() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let m = custos_protocol::Manifest::parse(include_str!("../plugin.toml"))?;
    let ids: Vec<_> = m.actions.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ACTIONS);
    assert_eq!(m.version.to_string(), env!("CARGO_PKG_VERSION"));
    Ok(())
}
