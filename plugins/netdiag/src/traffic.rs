use super::*;
use std::collections::BTreeMap;
use sysinfo::Networks;
type Counts = BTreeMap<String, [u64; 2]>;
pub async fn networks() -> Result<Networks> {
    read_networks(tokio::task::spawn_blocking(
        Networks::new_with_refreshed_list,
    ))
    .await
}
async fn read_networks(job: tokio::task::JoinHandle<Networks>) -> Result<Networks> {
    job.await.map_err(|_| failed("读取网卡失败"))
}

pub async fn local(task: &Task) -> Result {
    let start = Instant::now();
    let interfaces = networks().await;
    describe(
        task,
        start,
        interfaces,
        platform::routing(&task.commands),
        dns::system(),
    )
    .await
}
async fn describe(
    task: &Task,
    start: Instant,
    interfaces: Result<Networks>,
    routes: impl Future<Output = Result<Vec<(String, Option<String>)>>>,
    servers: impl Future<Output = Result<hickory_resolver::config::ResolverConfig>>,
) -> Result {
    let interfaces = interfaces.unwrap_or_else(|_| Networks::new());
    let mut items = vec![];
    if interfaces.is_empty() {
        items.push(item("网卡", "未知"));
        task.log(false, "无法读取网卡信息".into()).await;
    }
    let mut list: Vec<_> = interfaces.list().iter().collect();
    list.sort_by_key(|(name, _)| name.as_str());
    items.extend(interface_items(list.into_iter().map(|(name, data)| {
        (name.as_str(), data.mac_address(), data.ip_networks())
    })));
    let routes = routes.await.unwrap_or_default();
    if routes.is_empty() {
        items.push(item("路由", "未知"));
        task.log(false, "无法读取路由和网关".into()).await;
    }
    let mut gateways = std::collections::BTreeSet::new();
    for (route, gw) in routes {
        if platform::notable(&route, gw.as_deref()) {
            items.push(item("路由", route));
        }
        gateways.extend(gw);
    }
    items.push(item(
        "网关",
        if gateways.is_empty() {
            "未知".into()
        } else {
            gateways.into_iter().collect::<Vec<_>>().join("，")
        },
    ));
    let servers = servers
        .await
        .map(|c| {
            c.name_servers()
                .iter()
                .map(|s| s.ip.to_string())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join("，")
        })
        .unwrap_or_else(|_| "未知".into());
    if servers.is_empty() || servers == "未知" {
        task.log(false, "无法读取 DNS 服务器".into()).await;
        items.push(item("DNS 服务器", "未知"));
    } else {
        items.push(item("DNS 服务器", servers));
    }
    task.log(
        true,
        format!(
            "本机网络第 1 次：读取 {} 张网卡，耗时 {:.2} 毫秒",
            interfaces.len(),
            probe::ms(start)
        ),
    )
    .await;
    Ok(json!({"items":items}))
}

fn interface_items<'a>(
    list: impl Iterator<Item = (&'a str, sysinfo::MacAddr, &'a [sysinfo::IpNetwork])>,
) -> Vec<Value> {
    let mut idle = vec![];
    let mut items = vec![];
    for (name, mac, networks) in list {
        if networks.is_empty() {
            idle.push(name);
            continue;
        }
        let addresses = networks
            .iter()
            .map(|n| {
                let bits = if n.addr.is_ipv4() { 32 } else { 128 };
                let host = bits - n.prefix.min(bits);
                let network = match n.addr {
                    std::net::IpAddr::V4(ip) => std::net::Ipv4Addr::from(
                        ip.to_bits() & u32::MAX.checked_shl(host.into()).unwrap_or(0),
                    )
                    .to_string(),
                    std::net::IpAddr::V6(ip) => std::net::Ipv6Addr::from(
                        ip.to_bits() & u128::MAX.checked_shl(host.into()).unwrap_or(0),
                    )
                    .to_string(),
                };
                format!("{}（网段 {network}/{}）", n.addr, n.prefix)
            })
            .collect::<Vec<_>>()
            .join("，");
        items.push(item(
            &format!("网卡 {name}"),
            format!("{} {addresses}", mac),
        ));
    }
    if !idle.is_empty() {
        items.push(item("无地址的网卡", idle.join("、")));
    }
    items
}

trait Counters {
    async fn snapshot(&self) -> Result<Counts>;
}

pub fn in_use(ips: &[std::net::IpAddr]) -> bool {
    use std::net::IpAddr;
    !ips.iter().any(IpAddr::is_loopback)
        && ips.iter().any(|ip| match ip {
            IpAddr::V4(ip) => !ip.is_link_local(),
            IpAddr::V6(ip) => !ip.is_unicast_link_local(),
        })
}

struct System {
    every: bool,
}
impl Counters for System {
    async fn snapshot(&self) -> Result<Counts> {
        Ok(networks()
            .await?
            .list()
            .iter()
            .filter(|(_, d)| {
                let ips: Vec<_> = d.ip_networks().iter().map(|n| n.addr).collect();
                !ips.is_empty() && (self.every || in_use(&ips))
            })
            .map(|(n, d)| (n.clone(), [d.total_received(), d.total_transmitted()]))
            .collect())
    }
}

#[derive(Default)]
struct Rate {
    current: Option<f64>,
    peak: f64,
    bits: f64,
    seconds: f64,
}

impl Rate {
    fn update(&mut self, delta: Option<u64>, seconds: f64) {
        self.current = delta.filter(|_| seconds > 0.).map(|bytes| {
            let bits = bytes as f64 * 8. / 1e6;
            self.seconds += seconds;
            self.bits += bits;
            let rate = bits / seconds;
            self.peak = self.peak.max(rate);
            rate
        });
    }
    fn row(&self, name: &str, dir: &str, link: Option<f64>, given: Option<f64>) -> Value {
        let total = given.or(link);
        let source = if given.is_some() {
            "用户填写"
        } else if link.is_some() {
            "网卡协商"
        } else {
            "未知"
        };
        let known = |x: Option<f64>| x.map(Value::from).unwrap_or(json!("未知"));
        let pair = self.current.zip(total);
        json!({
            "interface": name, "direction": dir,
            "current": known(self.current),
            "average": known((self.seconds > 0.).then(|| self.bits / self.seconds)),
            "peak": known((self.seconds > 0.).then_some(self.peak)),
            "link": known(link), "total": known(total), "source": source,
            "usage": known(pair.map(|(r,t)| 100.*r/t)),
            "remaining": known(pair.map(|(r,t)| (t-r).max(0.)))
        })
    }
}

struct Monitor {
    last: Option<[u64; 2]>,
    rates: [Rate; 2],
    link: Option<f64>,
}

impl Monitor {
    fn sample(&mut self, next: Option<[u64; 2]>, seconds: f64) {
        for (i, rate) in self.rates.iter_mut().enumerate() {
            rate.update(
                self.last
                    .zip(next)
                    .and_then(|(a, b)| b[i].checked_sub(a[i])),
                seconds,
            );
        }
        self.last = next;
    }
}

pub async fn usage(task: &Task, v: &Value) -> Result {
    let seconds = integer(v, "seconds", 1, 600, 10)?;
    let selected = v
        .get("interface")
        .map(|s| {
            s.as_str()
                .filter(|s| !s.is_empty() && s.chars().count() <= 256)
                .ok_or_else(invalid)
        })
        .transpose()?;
    let limits = [
        number(v, "down_mbps", 1e-6, 1e9)?,
        number(v, "up_mbps", 1e-6, 1e9)?,
    ];
    sample(
        task,
        System {
            every: selected.is_some(),
        },
        seconds,
        selected,
        limits,
    )
    .await
}

async fn sample(
    task: &Task,
    source: impl Counters,
    seconds: u64,
    selected: Option<&str>,
    limits: [Option<f64>; 2],
) -> Result {
    let initial = source.snapshot().await?;
    let mut last = Instant::now();
    let mut monitors = BTreeMap::new();
    for (name, counts) in initial {
        if selected.is_none_or(|s| s == name) {
            monitors.insert(
                name,
                Monitor {
                    last: Some(counts),
                    rates: Default::default(),
                    link: None,
                },
            );
        }
    }
    if monitors.is_empty() {
        return Err(failed("找不到活动网卡"));
    }
    let mut ticker =
        tokio::time::interval_at(last + Duration::from_secs(1), Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    for i in 1..=seconds {
        ticker.tick().await;
        let snapshot = source.snapshot().await?;
        let now = Instant::now();
        let dt = (now - last).as_secs_f64();
        last = now;
        for (name, m) in &mut monitors {
            m.sample(snapshot.get(name).copied(), dt);
            let (ok, msg) = match (m.rates[0].current, m.rates[1].current) {
                (Some(rx), Some(tx)) => (true, format!("收 {rx:.3} 发 {tx:.3} Mbps")),
                _ if m.last.is_none() => (false, "网卡已断开".into()),
                _ => (false, "计数器变化，重新建立基线".into()),
            };
            task.log(ok, format!("{name} 第 {i} 次（{dt:.3} 秒）：{msg}"))
                .await;
        }
    }
    let mut rows = vec![];
    for (name, mut m) in monitors {
        if m.last.is_some() {
            m.link = platform::speed(&task.commands, &name).await;
        }
        for (i, dir) in ["下行", "上行"].iter().enumerate() {
            rows.push(m.rates[i].row(&name, dir, m.link, limits[i]));
        }
    }
    Ok(table(
        &[
            ("interface", "网卡"),
            ("direction", "方向"),
            ("current", "当前 Mbps"),
            ("average", "平均 Mbps"),
            ("peak", "峰值 Mbps"),
            ("link", "链路 Mbps"),
            ("total", "总带宽 Mbps"),
            ("source", "来源"),
            ("usage", "利用率（%）"),
            ("remaining", "剩余估算 Mbps"),
        ],
        rows,
    ))
}

#[test]
fn interfaces_in_use() {
    let used = |ips: &[&str]| {
        let ips: Vec<_> = ips.iter().filter_map(|s| s.parse().ok()).collect();
        in_use(&ips)
    };
    assert!(used(&["10.0.0.5", "fe80::1"]));
    assert!(used(&["2001:db8::1"]));
    assert!(!used(&["127.0.0.1", "::1", "fe80::1"]));
    assert!(!used(&["fe80::1"]));
    assert!(!used(&["169.254.3.4"]));
}

#[test]
fn simulated_counters() {
    let mut m = Monitor {
        last: Some([100, 0]),
        rates: Default::default(),
        link: None,
    };
    m.sample(Some([125100, 250000]), 1.);
    m.sample(Some([625100, 375000]), 2.);
    let down = m.rates[0].row("eth", "下行", None, None);
    assert_eq!(down["current"], 2.);
    assert_eq!(down["peak"], 2.);
    assert_eq!(down["average"], 5. / 3.);
    for key in ["link", "total", "source", "remaining", "usage"] {
        assert_eq!(down[key], "未知")
    }
    let up = m.rates[1].row("eth", "上行", Some(100.), Some(10.));
    assert_eq!(up["peak"], 2.);
    assert_eq!(up["usage"], 5.);
    assert_eq!(up["remaining"], 9.5);
    assert_eq!(up["source"], "用户填写");
    assert_eq!(
        m.rates[0].row("eth", "下行", Some(20.), None)["remaining"],
        18.
    );
    m.last = Some([u64::MAX - 10, u32::MAX as u64]);
    m.sample(Some([10, 5]), 1.);
    assert!(m.rates.iter().all(|r| r.current.is_none() && r.peak == 2.));
    m.sample(Some([1, 0]), 1.);
    assert!(m.rates.iter().all(|r| r.current.is_none()));
    m.sample(None, 1.);
    m.sample(Some([900000000, 900000000]), 1.);
    assert!(m.rates.iter().all(|r| r.current.is_none() && r.peak == 2.));
    m.sample(Some([900125000, 900125000]), 1.);
    assert!(m.rates.iter().all(|r| r.current == Some(1.)));
}

#[cfg(test)]
#[path = "tests/interfaces.rs"]
mod interfaces;
