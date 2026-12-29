//! 对端只有 iperf3 服务时，调用本机的 iperf3 测量带宽。
use super::*;
use bandwidth::{Context, DIRECTIONS, Measured, Meter, Nic, Plan, Sample};

/// 解析 `iperf3 -J` 的输出，返回逐秒的数据。
fn parse(raw: &str) -> Result<Vec<Sample>> {
    let unreadable = || failed("无法解析 iperf3 的输出");
    // 部分版本会在 JSON 前后输出警告。
    let start = raw.find('{').ok_or_else(unreadable)?;
    let end = raw.rfind('}').ok_or_else(unreadable)?;
    let v: Value = raw
        .get(start..=end)
        .and_then(|json| serde_json::from_str(json).ok())
        .ok_or_else(unreadable)?;
    if let Some(message) = v["error"].as_str() {
        return Err(failed(&explain(message)));
    }
    let samples: Vec<_> = v["intervals"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["sum"]["omitted"] != true)
        .filter_map(|i| {
            Some(Sample {
                bytes: i["sum"]["bytes"].as_f64()? as u64,
                seconds: i["sum"]["seconds"].as_f64()?,
            })
        })
        // 结束时可能多出极短的一段，不能代表速度。
        .filter(|s| s.seconds > 0.5)
        .collect();
    if samples.is_empty() {
        return Err(unreadable());
    }
    Ok(samples)
}

fn explain(message: &str) -> String {
    let reason = if message.contains("busy running a test") {
        "iperf3 服务正忙，请稍后重试"
    } else if message.contains("Connection refused") {
        "连接被拒绝，请确认对端已运行 iperf3 -s"
    } else if message.contains("timed out") {
        "连接超时"
    } else if message.contains("No route") || message.contains("unreachable") {
        "网络不可达"
    } else {
        return format!("iperf3 报告错误：{message}");
    };
    reason.into()
}

/// 测量一个方向，`reverse` 为对端发送、本机接收。
pub async fn measure(
    task: &Task,
    host: &str,
    port: u16,
    plan: &Plan,
    reverse: bool,
) -> Result<Vec<Sample>> {
    let (port, seconds) = (port.to_string(), plan.seconds.to_string());
    let streams = plan.streams.to_string();
    // -b 限制的是每个流的速度。
    let limit = plan
        .limit
        .map(|mbps| format!("{:.0}", mbps * 1e6 / plan.streams as f64));
    let mut args = vec!["-c", host, "-p", &port, "-t", &seconds, "-P", &streams];
    args.extend(["-i", "1", "-J"]);
    if let Some(limit) = &limit {
        args.extend(["-b", limit]);
    }
    if reverse {
        args.push("-R");
    }
    let time = Duration::from_secs(plan.seconds + 15);
    let raw = task
        .commands
        .lines("iperf3", &args, time, |_| async {})
        .await?
        .ok_or_else(|| failed("iperf3 没有在预期时间内结束"))?;
    parse(&raw)
}

pub async fn test(task: &Task, v: &Value) -> Result {
    let host = probe::host(&v["host"])?;
    let port = integer(v, "port", 1, 65535, 5201)? as u16;
    let plan = Plan::parse(v)?;
    plan.announce(task).await;
    let ip = probe::resolve(host).await.map_err(failed)?;
    let nic = Nic::towards(ip).await;
    task.ctx.progress(Some(0), "测量现有流量").await;
    let used = match &nic {
        Some(nic) => nic.used().await,
        None => [None; 2],
    };
    let mut measured = vec![];
    for (i, (name, index)) in DIRECTIONS.into_iter().enumerate() {
        let done = 5 + i as u64 * plan.seconds;
        let all = 5 + 2 * plan.seconds;
        let percent = (100 * done / all) as u8;
        // iperf3 在结束时才输出 JSON，逐秒的日志在每个方向结束后给出。
        task.ctx
            .progress(
                Some(percent),
                format!("正在测试{name}，约 {} 秒", plan.seconds),
            )
            .await;
        let before = bandwidth::snapshot(&nic).await;
        let samples = measure(task, &ip.to_string(), port, &plan, i == 1).await?;
        let after = bandwidth::snapshot(&nic).await;
        let meter = Meter {
            task,
            direction: name,
            done,
            all,
        };
        for (n, sample) in samples.iter().enumerate() {
            meter.tick(n as u64 + 1, *sample).await;
        }
        measured.push(Measured::new(&samples, before.zip(after), index)?);
    }
    let Ok(measured) = <[Measured; 2]>::try_from(measured) else {
        return Err(failed("没有取得测试数据"));
    };
    let context = Context {
        nic: nic.as_ref(),
        used,
        peer: [None; 2],
        given: plan.given,
        limit: plan.limit,
        peer_known: false,
    };
    Ok(bandwidth::report(task, context, measured).await)
}

#[test]
fn parses_output() {
    // 节选自 iperf3 3.16 的 -J 输出。
    let raw = r#"warning: something
{"start":{"version":"iperf 3.16"},"intervals":[
 {"streams":[],"sum":{"start":0,"end":1.0,"seconds":1.0,"bytes":12500000,"bits_per_second":1e8,"omitted":false,"sender":true}},
 {"streams":[],"sum":{"start":1,"end":2.0,"seconds":1.0,"bytes":25000000,"bits_per_second":2e8,"omitted":false,"sender":true}},
 {"streams":[],"sum":{"start":2,"end":2.001,"seconds":0.001,"bytes":0,"bits_per_second":0,"omitted":false,"sender":true}}],
 "end":{}}"#;
    let rates = parse(raw).map(|s| s.iter().map(|s| s.mbps()).collect::<Vec<_>>());
    assert_eq!(rates.ok(), Some(vec![100., 200.]));
    for (raw, expected) in [
        (
            r#"{"start":{},"intervals":[],"end":{},"error":"unable to connect to server: Connection refused"}"#,
            "iperf3 -s",
        ),
        (
            r#"{"error":"the server is busy running a test. try again later"}"#,
            "正忙",
        ),
        (r#"{"error":"odd"}"#, "报告错误：odd"),
        (r#"{"intervals":[]}"#, "无法解析"),
        ("iperf3: parameter error", "无法解析"),
        ("} {", "无法解析"),
    ] {
        let message = parse(raw).err().map(|e| e.message).unwrap_or_default();
        assert!(message.contains(expected), "{message}");
    }
}
