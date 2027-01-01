use super::*;
use std::net::IpAddr;

fn delays(line: &str) -> Vec<f64> {
    line.match_indices("ms")
        .filter_map(|(index, _)| {
            let s = line[..index].trim_end();
            let prefix = s.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ',');
            let value = s[prefix.len()..].replace(',', ".").parse::<f64>().ok()?;
            Some(if prefix.ends_with('<') {
                value / 2.
            } else {
                value
            })
        })
        .collect()
}

#[derive(Debug, PartialEq)]
enum Reply {
    Time(f64),
    Lost,
    IcmpError,
    Unknown,
}

fn reply(line: &str) -> Reply {
    if (line.contains('=') || line.contains('<') || line.contains(':'))
        && !line.contains('/')
        && let Some(&t) = delays(line).first()
    {
        return Reply::Time(t);
    }
    let nums: Vec<_> = line
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .collect();
    if nums.starts_with(&["1", "1", "0", "0"]) && line.contains("0%") {
        return Reply::IcmpError;
    }
    if line.contains("100% packet loss")
        || line.contains("100.0% packet loss")
        || line.contains("100.0% loss")
        || (line.contains("100%") && nums.starts_with(&["1", "0", "1", "100"]))
        || line.contains("Unreachable")
        || line.contains("unreachable")
    {
        Reply::Lost
    } else {
        Reply::Unknown
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hop {
    pub n: u64,
    pub address: Option<String>,
    pub times: Vec<Option<f64>>,
}

impl Hop {
    pub fn ip(&self) -> Option<IpAddr> {
        self.address.as_deref()?.split('%').next()?.parse().ok()
    }
}

fn hop(line: &str) -> Option<Hop> {
    let mut words = line.split_whitespace();
    let n = words.next()?.parse().ok()?;
    let address = words
        .find(|w| {
            w.split('%')
                .next()
                .is_some_and(|s| s.parse::<IpAddr>().is_ok())
        })
        .map(str::to_owned);
    let mut times = vec![];
    for (i, part) in line.split('*').enumerate() {
        if i > 0 {
            times.push(None)
        }
        times.extend(delays(part).into_iter().map(Some));
    }
    (!times.is_empty()).then_some(Hop { n, address, times })
}

const NOTE: &str = "防火墙可能拦截 ICMP，无响应不代表主机不可达。小于 1 毫秒按 0.5 毫秒估算。";
async fn target<'a>(task: &Task, v: &'a Value) -> Result<(&'a str, IpAddr, f64)> {
    let name = probe::host(&v["host"])?;
    let start = Instant::now();
    resolved(task, name, start, probe::resolve(name).await).await
}

async fn resolved<'a>(
    task: &Task,
    name: &'a str,
    start: Instant,
    answer: std::result::Result<IpAddr, &str>,
) -> Result<(&'a str, IpAddr, f64)> {
    match answer {
        Ok(ip) => Ok((name, ip, probe::ms(start))),
        Err(e) => {
            task.log(false, format!("{name} 第 1 次：{e}")).await;
            Err(failed(e))
        }
    }
}

pub async fn ping(task: &Task, v: &Value) -> Result {
    let opt = probe::Options::parse(v)?;
    probe::budget(opt, Duration::from_secs(5), 1, 0, true)?;
    let (name, ip, elapsed) = target(task, v).await?;
    let addr = ip.to_string();
    let (tool, mut args) = platform::ping(ip.is_ipv6());
    args.push(&addr);
    let mut samples = vec![];
    let mut raw = String::new();
    let mut unknown = false;
    for i in 1..=opt.count {
        if i > 1 {
            tokio::time::sleep(opt.interval).await;
        }
        let mut result = Reply::Unknown;
        let text = task
            .commands
            .lines(tool, &args, Duration::from_secs(5), |line| {
                let parsed = reply(&line);
                let event = if result == Reply::Unknown && parsed != Reply::Unknown {
                    let (ok, msg) = match parsed {
                        Reply::IcmpError => (false, "收到 ICMP 错误，无有效响应".into()),
                        Reply::Time(t) => (true, format!("响应 {t} 毫秒")),
                        _ => (false, "无响应".into()),
                    };
                    result = parsed;
                    Some(task.log(ok, format!("{name} {ip} 第 {i} 次：{msg}")))
                } else {
                    None
                };
                async move {
                    if let Some(event) = event {
                        event.await
                    }
                }
            })
            .await;
        match text {
            Ok(Some(text)) => {
                if result == Reply::Unknown {
                    unknown = true;
                    task.log(false, format!("{name} {ip} 第 {i} 次：无法解析输出"))
                        .await;
                }
                raw.push_str(&text);
            }
            Ok(None) => {
                if result == Reply::Unknown {
                    task.log(false, format!("{name} {ip} 第 {i} 次：超时"))
                        .await;
                }
            }
            Err(e) if result == Reply::Unknown => {
                task.log(false, format!("{name} {ip} 第 {i} 次：{}", e.message))
                    .await;
                return Err(e);
            }
            Err(e) => return Err(e),
        }
        if let Reply::Time(t) = result {
            samples.push(t)
        }
    }
    let mut row = if unknown {
        json!({"status":"unverified","raw":raw})
    } else {
        opt.metrics(&samples)
    };
    row["host"] = json!(name);
    row["ip"] = json!(ip);
    row["resolve_ms"] = json!(elapsed);
    let note = if samples.len() as u64 == opt.count {
        ""
    } else {
        NOTE
    };
    let why = row["message"].as_str().unwrap_or_default();
    row["message"] = json!(match (why, note) {
        ("", note) => note.to_owned(),
        (why, "") => why.to_owned(),
        (why, note) => format!("{why}。{note}"),
    });
    let extra: &[_] = if unknown {
        &[("raw", "未能解析，原始输出")]
    } else {
        &[]
    };
    Ok(probe::quality(extra, vec![row]))
}

pub async fn route(
    task: &Task,
    name: &str,
    ip: IpAddr,
    max: u64,
    limit: Duration,
) -> Result<(Vec<Hop>, Vec<String>, String)> {
    let addr = ip.to_string();
    let count = max.to_string();
    let (tool, mut args) = platform::trace(ip.is_ipv6());
    args.extend([count.as_str(), addr.as_str()]);
    let mut hops = vec![];
    let mut unknown = vec![];
    let text = task
        .commands
        .lines(tool, &args, limit, |line| {
            let parsed = hop(&line);
            if let Some(hop) = &parsed {
                hops.push(hop.clone());
            } else if line.trim_start().starts_with(|c: char| c.is_ascii_digit()) {
                unknown.push(line);
            }
            async move {
                if let Some(Hop { n, address, times }) = parsed {
                    let address = address.as_deref().unwrap_or("未知");
                    for (i, t) in times.iter().enumerate() {
                        let msg = t
                            .map(|ms| format!("{ms} 毫秒"))
                            .unwrap_or_else(|| "无响应".into());
                        let log = format!("{name} {ip} 第 {n} 跳 {address} 第 {} 次：{msg}", i + 1);
                        task.log(t.is_some(), log).await;
                    }
                }
            }
        })
        .await;
    match text {
        Ok(Some(raw)) => Ok((hops, unknown, raw)),
        other => {
            let err = other.err().unwrap_or_else(|| failed("路由追踪超时"));
            task.log(
                false,
                format!("{name} {ip} 第 {} 跳：{}", hops.len() + 1, err.message),
            )
            .await;
            Err(err)
        }
    }
}

pub async fn trace(task: &Task, v: &Value) -> Result {
    let max = integer(v, "max_hops", 1, 64, 30)?;
    let (name, ip, _) = target(task, v).await?;
    let limit = Duration::from_secs(10 * max + 5);
    let (hops, unknown, raw) = route(task, name, ip, max, limit).await?;
    let mut rows: Vec<_> = hops
        .iter()
        .map(|hop| {
            let lost = hop.times.iter().filter(|t| t.is_none()).count();
            let delays = hop
                .times
                .iter()
                .map(|t| t.map(|n| format!("{n:.3}")).unwrap_or_else(|| "*".into()))
                .collect::<Vec<_>>()
                .join(" / ");
            let reached = hop.ip() == Some(ip) && hop.times.iter().any(Option::is_some);
            json!({
                "hop": hop.n, "ip": hop.address, "ms": delays,
                "reached": if reached {"是"} else {"否"},
                "lost": lost, "message": if lost > 0 {NOTE} else {""}
            })
        })
        .collect();
    if rows.is_empty() {
        task.log(false, format!("{name} {ip} 第 1 次：无法解析路由追踪输出"))
            .await;
        rows.push(json!({"message":raw}));
    } else {
        rows.extend(unknown.into_iter().map(|line| json!({"message":line})));
    }
    Ok(table(
        &[
            ("hop", "跳数"),
            ("reached", "本跳到达目标"),
            ("ip", "地址"),
            ("ms", "延迟（毫秒）"),
            ("lost", "未响应次数"),
            ("message", "说明或原始输出"),
        ],
        rows,
    ))
}

#[test]
fn ping_samples() {
    for (sample, ms) in [
        (
            "64 bytes from 127.0.0.1: icmp_seq=1 ttl=64 time=0.021 ms",
            0.021,
        ),
        ("16 bytes from ::1, icmp_seq=0 hlim=64 time=0.034 ms", 0.034),
        ("来自 192.168.1.1 的回复: 字节=32 时间<1ms TTL=128", 0.5),
        ("Reply from ::1: time=3ms", 3.),
    ] {
        assert_eq!(reply(sample), Reply::Time(ms))
    }
    for line in [
        "数据包: 已发送 = 1，已接收 = 0，丢失 = 1 (100% 丢失)，",
        "1 packets transmitted, 0 packets received, 100.0% packet loss",
        "1 packets transmitted, 0 received, 100% packet loss, time 0ms",
    ] {
        assert_eq!(reply(line), Reply::Lost);
    }
    assert_eq!(
        reply("数据包: 已发送 = 1，已接收 = 1，丢失 = 0 (0% 丢失)"),
        Reply::IcmpError
    );
    assert_eq!(reply("意外输出"), Reply::Unknown);
}

#[test]
fn traceroute_samples() {
    for (line, ip, times) in [
        (
            " 1  192.0.2.1  0.312 ms",
            Some("192.0.2.1"),
            vec![Some(0.312)],
        ),
        (
            " 1  2001:db8::1  1.236 ms",
            Some("2001:db8::1"),
            vec![Some(1.236)],
        ),
        (
            " 1    <1 ms    *   3 ms  192.168.0.1",
            Some("192.168.0.1"),
            vec![Some(0.5), None, Some(3.)],
        ),
        (" 1    *    *    *    请求超时。", None, vec![None; 3]),
    ] {
        assert_eq!(
            hop(line),
            Some(Hop {
                n: 1,
                address: ip.map(str::to_string),
                times
            })
        );
    }
    assert_eq!(hop("无法识别的输出"), None);
}

#[cfg(test)]
#[path = "tests/commands.rs"]
mod commands;
