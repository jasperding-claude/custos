use super::*;
use futures_util::{StreamExt, stream};
use std::net::{IpAddr, SocketAddr};
use tokio::net::{TcpStream, lookup_host};

pub fn host(v: &Value) -> Result<&str> {
    let s = v.as_str().ok_or_else(invalid)?;
    if s.parse::<IpAddr>().is_ok() || valid_domain(s, false) {
        Ok(s)
    } else {
        Err(invalid())
    }
}

pub fn valid_domain(s: &str, service: bool) -> bool {
    s.len() <= 253
        && s.trim_end_matches('.')
            .bytes()
            .any(|b| b.is_ascii_alphabetic())
        && s.strip_suffix('.').unwrap_or(s).split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || (service && b == b'_'))
        })
}

pub fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.
}

pub async fn resolve(host: &str) -> std::result::Result<IpAddr, &'static str> {
    addresses(host)
        .await?
        .into_iter()
        .next()
        .ok_or("域名解析失败")
}
pub async fn addresses(host: &str) -> std::result::Result<Vec<IpAddr>, &'static str> {
    if let Ok(ip) = host.parse() {
        return Ok(vec![ip]);
    }
    lookup(lookup_host((host, 0))).await
}

async fn lookup<I: Iterator<Item = SocketAddr>>(
    request: impl Future<Output = std::io::Result<I>>,
) -> std::result::Result<Vec<IpAddr>, &'static str> {
    timeout(Duration::from_secs(5), request)
        .await
        .map_err(|_| "域名解析超时")?
        .ok()
        .map(|a| {
            let mut ips = vec![];
            for addr in a {
                if !ips.contains(&addr.ip()) {
                    ips.push(addr.ip())
                }
            }
            ips
        })
        .filter(|ips| !ips.is_empty())
        .ok_or("域名解析失败")
}

pub async fn connect(
    addr: SocketAddr,
    limit: Duration,
) -> std::result::Result<TcpStream, &'static str> {
    connect_with(tcp_stream(addr), limit).await
}

async fn connect_with(
    request: impl Future<Output = std::io::Result<TcpStream>>,
    limit: Duration,
) -> std::result::Result<TcpStream, &'static str> {
    timeout(platform::patience(limit), request)
        .await
        .map_err(|_| "连接超时")?
        .map_err(|e| platform::reason(&e))
}

pub async fn tcp_stream(addr: SocketAddr) -> std::io::Result<TcpStream> {
    check_peer(TcpStream::connect(addr).await?)
}

fn check_peer(stream: TcpStream) -> std::io::Result<TcpStream> {
    if let (Ok(local), Ok(peer)) = (stream.local_addr(), stream.peer_addr())
        && local == peer
    {
        return Err(std::io::ErrorKind::ConnectionRefused.into());
    }
    Ok(stream)
}

#[derive(Clone, Copy)]
pub struct Options {
    pub count: u64,
    pub interval: Duration,
    loss: f64,
    ratio: f64,
    jitter: f64,
}

impl Options {
    pub fn parse(v: &Value) -> Result<Self> {
        Ok(Self {
            count: integer(v, "count", 1, 100, 4)?,
            interval: Duration::from_millis(integer(v, "interval_ms", 0, 60000, 1000)?),
            loss: number(v, "loss_percent", 0., 100.)?.unwrap_or(1.),
            ratio: number(v, "jitter_percent", 0., 1000.)?.unwrap_or(50.),
            jitter: number(v, "jitter_ms", 0., 60000.)?.unwrap_or(10.),
        })
    }
    pub fn counted(self, count: u64) -> Self {
        Self { count, ..self }
    }

    pub fn metrics(self, samples: &[f64]) -> Value {
        let n = samples.len();
        let loss = 100. * (self.count - n as u64) as f64 / self.count as f64;
        let mut row = json!({"sent":self.count,"success":n,"loss_percent":loss,"status":"failed","min_ms":null,"max_ms":null,"avg_ms":null,"p95_ms":null,"jitter_ms":null,"message":""});
        if n > 0 {
            let avg = samples.iter().sum::<f64>() / n as f64;
            let jitter = samples.windows(2).map(|w| (w[0] - w[1]).abs()).sum::<f64>()
                / (n - 1).max(1) as f64;
            let mut sorted = samples.to_vec();
            sorted.sort_by(f64::total_cmp);
            row["p95_ms"] = json!(sorted[(95 * n).div_ceil(100) - 1]);
            row["min_ms"] = json!(sorted[0]);
            row["max_ms"] = json!(sorted[n - 1]);
            row["avg_ms"] = json!(avg);
            row["jitter_ms"] = json!(jitter);
            let mut reasons = vec![];
            if loss > 0. && loss >= self.loss {
                reasons.push(format!("丢失 {loss:.0}%"));
            }
            if jitter > avg * self.ratio / 100. && jitter > self.jitter {
                reasons.push(format!(
                    "延迟波动大：抖动 {jitter:.1} 毫秒，平均 {avg:.1} 毫秒"
                ));
            }
            row["status"] = json!(if reasons.is_empty() { "ok" } else { "unstable" });
            row["message"] = json!(reasons.join("，"));
        }
        row
    }
}

pub fn quality(extra: &[(&str, &str)], rows: Vec<Value>) -> Value {
    let mut cols = vec![("host", "目标"), ("ip", "实际地址")];
    cols.extend_from_slice(extra);
    cols.extend([
        ("status", "结论"),
        ("message", "说明"),
        ("sent", "发送"),
        ("success", "成功"),
        ("loss_percent", "丢失率（%）"),
        ("min_ms", "最小（毫秒）"),
        ("avg_ms", "平均（毫秒）"),
        ("p95_ms", "P95（毫秒）"),
        ("max_ms", "最大（毫秒）"),
        ("jitter_ms", "抖动（毫秒）"),
        ("resolve_ms", "解析（毫秒）"),
    ]);
    table(&cols, rows)
}

pub async fn choose<T, F: Future<Output = Result<T>>>(
    ips: &[IpAddr],
    mut attempt: impl FnMut(IpAddr) -> F,
) -> (Option<(IpAddr, T)>, Vec<String>) {
    let mut errors = vec![];
    for &ip in ips {
        match attempt(ip).await {
            Ok(value) => return (Some((ip, value)), errors),
            Err(e) => errors.push(format!("{ip}：{}", e.message)),
        }
    }
    (None, errors)
}

pub struct Target<'a> {
    name: &'a str,
    port: u16,
    ips: std::result::Result<Vec<IpAddr>, &'static str>,
    elapsed: f64,
}
pub async fn prepare(name: &str, port: u16) -> Target<'_> {
    let start = Instant::now();
    let ips = addresses(name).await;
    Target {
        name,
        port,
        ips,
        elapsed: ms(start),
    }
}
pub async fn group<F: Future<Output = ()>>(
    log: impl Fn(bool, String) -> F + Copy,
    target: Target<'_>,
    opt: Options,
    limit: Duration,
    until: Option<Instant>,
) -> Value {
    let Target {
        name,
        port,
        ips,
        elapsed,
    } = target;
    let mut samples = vec![];
    let mut reasons = vec![];
    let mut fixed: Option<IpAddr> = None;
    let mut sent = 0;
    for i in 1..=opt.count {
        if i > 1 {
            tokio::time::sleep(opt.interval).await;
            if until.is_some_and(|t| Instant::now() >= t) {
                break;
            }
        }
        sent = i;
        let list = match &ips {
            Ok(ips) => {
                if fixed.is_some() {
                    fixed.as_slice()
                } else {
                    ips.as_slice()
                }
            }
            Err(e) => {
                log(false, format!("{name}:{port} 第 {i} 次：{e}")).await;
                if reasons.is_empty() {
                    reasons.push(e.to_string())
                }
                continue;
            }
        };
        let (success, errors) = choose(list, |ip| async move {
            let addr = SocketAddr::new(ip, port);
            let start = Instant::now();
            let result = connect(addr, limit)
                .await
                .map(|_| ms(start))
                .map_err(failed);
            let msg = match &result {
                Ok(t) => format!("连通 {t:.3} 毫秒"),
                Err(e) => e.message.clone(),
            };
            log(result.is_ok(), format!("{name} {addr} 第 {i} 次：{msg}")).await;
            result
        })
        .await;
        for e in errors {
            if !reasons.contains(&e) {
                reasons.push(e)
            }
        }
        fixed = success
            .map(|(ip, t)| {
                samples.push(t);
                ip
            })
            .or_else(|| list.first().copied());
    }
    let row = opt.counted(sent).metrics(&samples);
    summary(row, name, port, fixed, elapsed, reasons)
}

fn summary(
    mut row: Value,
    name: &str,
    port: u16,
    fixed: Option<IpAddr>,
    elapsed: f64,
    mut reasons: Vec<String>,
) -> Value {
    row["host"] = json!(name);
    row["ip"] = json!(fixed);
    row["port"] = json!(port);
    row["resolve_ms"] = json!(elapsed);
    if let Some(why) = row["message"].as_str().filter(|s| !s.is_empty()) {
        reasons.insert(0, why.to_owned());
    }
    row["message"] = json!(reasons.join("、"));
    row
}

pub fn budget(opt: Options, limit: Duration, waves: usize, extra: usize, dns: bool) -> Result<()> {
    let ms = (limit.as_millis() * u128::from(opt.count)
        + opt.interval.as_millis() * u128::from(opt.count - 1)
        + if dns { 5000 } else { 0 })
        * waves as u128
        + limit.as_millis() * extra as u128;
    if ms > LIMIT.as_millis() {
        return Err(error(
            code::INVALID_PARAMS,
            "预计耗时超过 660 秒，请减少目标数、次数、间隔或单次超时",
        ));
    }
    Ok(())
}

pub async fn tcp(task: &Task, v: &Value) -> Result {
    let opt = Options::parse(v)?;
    let limit = Duration::from_millis(integer(v, "timeout_ms", 1, 60000, 3000)?);
    let targets = v["targets"]
        .as_array()
        .filter(|a| (1..=256).contains(&a.len()))
        .ok_or_else(invalid)?;
    let pairs = targets
        .iter()
        .map(|p| Ok((host(&p["host"])?, integer(p, "port", 1, 65535, 0)? as u16)))
        .collect::<Result<Vec<_>>>()?;
    let waves = pairs.len().div_ceil(32);
    let dns = pairs.iter().any(|(n, _)| n.parse::<IpAddr>().is_err());
    budget(opt, limit, waves, 0, dns)?;
    let targets: Vec<_> = stream::iter(
        pairs
            .into_iter()
            .map(|(n, p)| prepare(n, p))
            .collect::<Vec<_>>(),
    )
    .buffered(32)
    .collect()
    .await;
    let extra = targets
        .chunks(32)
        .map(|chunk| {
            chunk
                .iter()
                .map(|t| t.ips.as_ref().map_or(0, |a| a.len() - 1))
                .max()
                .unwrap_or_default()
        })
        .sum();
    budget(opt, limit, waves, extra, dns)?;
    let rows = stream::iter(
        targets
            .into_iter()
            .map(|t| group(|ok, msg| task.log(ok, msg), t, opt, limit, None))
            .collect::<Vec<_>>(),
    )
    .buffered(32)
    .collect()
    .await;
    Ok(quality(&[("port", "端口")], rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quality_cases() -> Result<()> {
        let opt = Options::parse(&json!({"count":3}))?;
        assert_eq!(opt.metrics(&[])["status"], "failed");
        let partial = opt.metrics(&[3., 1.]);
        assert_eq!(partial["status"], "unstable");
        assert_eq!(partial["p95_ms"], 3.);
        assert_eq!(partial["avg_ms"], 2.);
        assert_eq!(partial["jitter_ms"], 2.);
        assert_eq!(partial["message"], "丢失 33%");
        let shaky = opt.metrics(&[1., 50., 1.]);
        assert_eq!(shaky["status"], "unstable");
        assert_eq!(
            shaky["message"],
            "延迟波动大：抖动 49.0 毫秒，平均 17.3 毫秒"
        );
        assert_eq!(opt.metrics(&[1., 2., 1.])["message"], "");
        assert_eq!(opt.metrics(&[1., 2., 1.])["status"], "ok");
        assert_eq!(
            Options::parse(&json!({"count":2,"loss_percent":60}))?.metrics(&[7.])["status"],
            "ok"
        );
        Ok(())
    }
    #[test]
    fn targets() {
        for bad in ["-h", "x y", "x;y", "x\n", "a..b", "a.-b", "127.0.0.999"] {
            assert!(host(&json!(bad)).is_err())
        }
        assert!(host(&json!("::1")).is_ok())
    }
}

#[tokio::test]
async fn injected_addresses() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let closed: std::net::SocketAddr = "127.0.0.1:1".parse()?;
    let opt =
        Options::parse(&json!({"count":2,"interval_ms":0,"loss_percent":0,"jitter_ms":60000}))
            .unwrap();
    for (open, address) in [(true, listener.local_addr()?), (false, closed)] {
        let logs = std::cell::RefCell::new(vec![]);
        let target = Target {
            name: "example",
            port: address.port(),
            ips: Ok(vec!["::1".parse()?, "127.0.0.1".parse()?]),
            elapsed: 2.,
        };
        let row = group(
            |ok, msg| {
                logs.borrow_mut().push((ok, msg));
                std::future::ready(())
            },
            target,
            opt,
            Duration::from_millis(500),
            None,
        )
        .await;
        assert_eq!(row["sent"], 2);
        assert_eq!(row["ip"], if open { "127.0.0.1" } else { "::1" });
        assert_eq!(row["status"], if open { "ok" } else { "failed" });
        assert!(row["message"].as_str().is_some_and(|m| m.contains("::1")));
        let logs = logs.into_inner();
        assert_eq!(logs.len(), 3);
        assert!(logs[0].1.contains("[::1]") && logs[1].1.contains("127.0.0.1"));
        assert!(logs[2].1.contains(if open { "127.0.0.1" } else { "[::1]" }));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/connections.rs"]
mod connections;
