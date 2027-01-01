use custos_plugin_sdk::{Context, Plugin};
use custos_protocol::{LogLevel, RpcError, code};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant, timeout};
mod bandwidth;
mod discover;
mod dns;
mod graph;
mod icmp;
mod iperf;
mod platform;
mod probe;
mod scan;
mod tls;
mod traffic;
mod verify;

type Result<T = Value> = std::result::Result<T, RpcError>;
fn error(code: i32, message: &str) -> RpcError {
    RpcError {
        code,
        message: message.into(),
        data: None,
    }
}

fn invalid() -> RpcError {
    error(code::INVALID_PARAMS, "请检查输入格式和数值范围")
}

fn failed(message: &str) -> RpcError {
    error(code::EXECUTION_FAILED, message)
}

fn integer(v: &Value, key: &str, min: u64, max: u64, default: u64) -> Result<u64> {
    v.get(key)
        .map_or(Some(default), Value::as_u64)
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(invalid)
}

fn number(v: &Value, key: &str, min: f64, max: f64) -> Result<Option<f64>> {
    v.get(key)
        .map(|x| {
            x.as_f64()
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(invalid)
        })
        .transpose()
}

const LIMIT: Duration = Duration::from_secs(660);
fn rounded(x: f64) -> f64 {
    (x * 1000.).round() / 1000. + 0.
}
fn table(columns: &[(&str, &str)], mut rows: Vec<Value>) -> Value {
    for row in &mut rows {
        if let Some(obj) = row.as_object_mut() {
            for value in obj.values_mut() {
                if value.is_f64()
                    && let Some(n) = value.as_f64()
                {
                    *value = json!(rounded(n));
                }
            }
        }
    }
    json!({"columns":columns.iter().map(|(key,title)|json!({"key":key,"title":title})).collect::<Vec<_>>(),"rows":rows})
}

fn item(label: &str, value: impl Into<Value>) -> Value {
    json!({"label":label,"value":value.into()})
}

#[derive(Default)]
struct Summary {
    done: Count,
    success: Count,
    findings: std::sync::Mutex<String>,
}

enum Events {
    Plugin(Context),
    #[cfg(test)]
    Recorded(std::sync::Mutex<Vec<(LogLevel, String)>>),
}

impl Events {
    async fn log(&self, level: LogLevel, message: impl Into<String>) {
        match self {
            Self::Plugin(ctx) => ctx.log(level, message).await,
            #[cfg(test)]
            Self::Recorded(entries) => entries.lock().unwrap().push((level, message.into())),
        }
    }

    async fn progress(&self, percent: Option<u8>, message: impl Into<String>) {
        match self {
            Self::Plugin(ctx) => ctx.progress(percent, message).await,
            #[cfg(test)]
            Self::Recorded(entries) => entries
                .lock()
                .unwrap()
                .push((LogLevel::Info, message.into())),
        }
    }
}

struct Task {
    ctx: Events,
    commands: platform::Commands,
    summary: Summary,
}

impl Task {
    async fn log(&self, ok: bool, message: String) {
        self.probe(if ok { LogLevel::Info } else { LogLevel::Warn }, message)
            .await
    }

    async fn probe(&self, level: LogLevel, message: String) {
        self.summary.done.inc();
        if level == LogLevel::Info {
            self.summary.success.inc();
        }
        self.ctx.log(level, message).await
    }

    fn note(&self, finding: &str) {
        let mut all = self
            .summary
            .findings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if all.len() < 256 * 1024 {
            all.push('\n');
            all.push_str(finding);
        }
    }
}

const ACTIONS: [&str; 13] = [
    "local_network",
    "traffic_usage",
    "dns_lookup",
    "tcp_check",
    "tls_inspect",
    "ping",
    "traceroute",
    "find_networks",
    "discover",
    "verify_topology",
    "bandwidth_listen",
    "bandwidth_test",
    "bandwidth_iperf3",
];
async fn run(ctx: Context, name: &str, input: Value) -> Result {
    let task = Task {
        ctx: Events::Plugin(ctx.clone()),
        commands: Default::default(),
        summary: Summary::default(),
    };
    let work = dispatch(&task, name, input);
    let (reason, err) = tokio::select! {
        biased;
        _ = ctx.cancelled() => ("已取消", ctx.cancelled_error()),
        _ = tokio::time::sleep(LIMIT) => ("动作超时", failed("动作超时")),
        result = work => return result
    };
    task.commands.stop().await;
    let findings = std::mem::take(
        &mut *task
            .summary
            .findings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let findings = if findings.is_empty() {
        findings
    } else {
        tokio::time::sleep(Duration::from_millis(100)).await;
        format!("。已有发现：{findings}")
    };
    task.ctx
        .log(
            LogLevel::Info,
            format!(
                "{reason}，已完成 {} 次，成功 {} 次{findings}",
                task.summary.done.get(),
                task.summary.success.get()
            ),
        )
        .await;
    Err(err)
}

async fn dispatch(task: &Task, name: &str, input: Value) -> Result {
    if !input.is_object() {
        return Err(invalid());
    }
    match name {
        "local_network" => traffic::local(task).await,
        "traffic_usage" => traffic::usage(task, &input).await,
        "dns_lookup" => dns::lookup(task, &input).await,
        "tcp_check" => probe::tcp(task, &input).await,
        "tls_inspect" => tls::inspect(task, &input).await,
        "ping" => icmp::ping(task, &input).await,
        "traceroute" => icmp::trace(task, &input).await,
        "find_networks" => discover::networks(task, &input).await,
        "discover" => discover::discover(task, &input).await,
        "verify_topology" => verify::topology(task, &input).await,
        "bandwidth_listen" => bandwidth::listen(task, &input).await,
        "bandwidth_test" => bandwidth::test(task, &input).await,
        "bandwidth_iperf3" => iperf::test(task, &input).await,
        _ => Err(invalid()),
    }
}

fn main() -> std::result::Result<(), custos_protocol::Error> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let mut plugin = Plugin::new("custos.netdiag", env!("CARGO_PKG_VERSION"));
    for name in ACTIONS {
        let handle = rt.handle().clone();
        plugin = plugin.action(name, move |ctx, input| {
            let job = handle.spawn(run(ctx, name, input));
            async move { job.await.map_err(|_| failed("诊断任务异常"))? }
        });
    }
    let result = plugin.run();
    rt.shutdown_background();
    result
}

#[derive(Default)]
struct Count(std::sync::atomic::AtomicU32);
impl Count {
    fn get(&self) -> u32 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn inc(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[test]
fn manifest() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let manifest = custos_protocol::Manifest::parse(include_str!("../plugin.toml"))?;
    assert_eq!(manifest.id, "custos.netdiag");
    assert_eq!(manifest.version.to_string(), env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.actions.len(), ACTIONS.len());
    for action in manifest.actions {
        assert!(ACTIONS.contains(&action.id.as_str()) && action.mobile);
        let scan = action.id.starts_with("bandwidth_")
            || ["find_networks", "discover"].contains(&action.id.as_str());
        assert_eq!(
            action.risk,
            if scan {
                custos_protocol::Risk::Caution
            } else {
                custos_protocol::Risk::Safe
            }
        );
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(action.input_schema);
        let schema: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/fixtures.rs"]
mod fixtures;
