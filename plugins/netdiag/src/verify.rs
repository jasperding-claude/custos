use super::*;
use discover::Progress;
use futures_util::{StreamExt, stream};
use scan::{Limiter, Reply};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::IpAddr,
    sync::atomic::{AtomicUsize, Ordering},
};

const MAX_CHECKS: usize = 256;
const CONCURRENCY: usize = 64;
const MAX_TRACES: usize = 5;
const MAX_BANDWIDTH: usize = 10;
const BANDWIDTH_SECONDS: u64 = 5;
const PROBE_LIMIT: Duration = Duration::from_secs(600);
const TRACE_END: Duration = Duration::from_secs(640);

#[derive(Debug, PartialEq)]
struct Check {
    index: usize,
    label: String,
    host: String,
    port: Option<u16>,
    bandwidth: Option<Bandwidth>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bandwidth {
    port: u16,
    min: Option<f64>,
}

impl Bandwidth {
    fn parse(edge: &Value, id: &str) -> Result<Option<Self>> {
        let Some(v) = edge.get("bandwidth").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let wrong = |_| reject(format!("连线 {id} 的带宽测试端口或最低要求无效"));
        Ok(Some(Self {
            port: integer(v, "port", 1, 65535, 5201).map_err(wrong)? as u16,
            min: number(v, "min_mbps", 0.1, 1e6).map_err(wrong)?,
        }))
    }

    fn shortfall(self, up: f64, down: f64) -> Option<String> {
        let min = self.min?;
        let slow: Vec<_> = [("上行", up), ("下行", down)]
            .into_iter()
            .filter(|(_, v)| *v < min)
            .map(|(name, v)| format!("{name} {v:.1}"))
            .collect();
        (!slow.is_empty()).then(|| format!("带宽低于要求的 {min} Mbit/s：{}", slow.join("，")))
    }
}

fn reject(message: impl AsRef<str>) -> RpcError {
    error(code::INVALID_PARAMS, message.as_ref())
}

fn plan(graph: &Value, own: &HashSet<IpAddr>) -> Result<Vec<Check>> {
    let nodes = graph["nodes"].as_array().ok_or_else(invalid)?;
    let edges = graph["edges"].as_array().ok_or_else(invalid)?;
    let mut known: HashMap<&str, &Value> = HashMap::new();
    for node in nodes {
        let id = node["id"].as_str().ok_or_else(invalid)?;
        if known.insert(id, node).is_some() {
            return Err(reject(format!("节点 {id} 重复")));
        }
    }
    let name = |id: &str| {
        let label = known.get(id).and_then(|n| n["label"].as_str());
        label.filter(|s| !s.is_empty()).unwrap_or(id).to_owned()
    };
    let mut seen = HashSet::new();
    let mut checks = vec![];
    for (index, edge) in edges.iter().enumerate() {
        let id = edge["id"].as_str().ok_or_else(invalid)?;
        if !seen.insert(id) {
            return Err(reject(format!("连线 {id} 重复")));
        }
        let end = |key: &str| {
            let node = edge[key].as_str().ok_or_else(invalid)?;
            known
                .get(node)
                .map(|n| (node, *n))
                .ok_or_else(|| reject(format!("连线 {id} 的端点 {node} 不存在")))
        };
        let ((source, from), (target, to)) = (end("source")?, end("target")?);
        if source == target {
            return Err(reject(format!("连线 {id} 的两端是同一个节点")));
        }
        let port = match edge.get("port") {
            None | Some(Value::Null) => None,
            Some(p) => Some(
                p.as_u64()
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|p| *p > 0)
                    .ok_or_else(|| reject(format!("连线 {id} 的端口无效")))?,
            ),
        };
        let port = match (edge["protocol"].as_str(), port) {
            (Some("tcp") | None, Some(port)) => Some(port),
            (Some("route") | None, None) => None,
            (Some("tcp"), None) => return Err(reject(format!("连线 {id} 缺少端口"))),
            (Some("route"), Some(_)) => {
                return Err(reject(format!("连线 {id} 为网络链路，不应填写端口")));
            }
            _ => return Err(reject(format!("连线 {id} 的协议无效"))),
        };
        if !is_local(from, own) {
            continue;
        }
        let host = to["address"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                reject(format!(
                    "节点 {} 没有填写地址，无法验证连线 {id}",
                    name(target)
                ))
            })?;
        if probe::host(&json!(host)).is_err() {
            return Err(reject(format!(
                "节点 {} 的地址 {host} 不是有效的域名或 IP",
                name(target)
            )));
        }
        let label = match port {
            Some(port) => format!("{} → {}:{port}", name(source), name(target)),
            None => format!("{} → {}", name(source), name(target)),
        };
        checks.push(Check {
            index,
            label,
            host: host.into(),
            port,
            bandwidth: Bandwidth::parse(edge, id)?,
        });
    }
    if checks.len() > MAX_CHECKS {
        return Err(reject(format!(
            "从本机出发的连线有 {} 条，单次最多验证 {MAX_CHECKS} 条，请拆分网络图",
            checks.len()
        )));
    }
    if checks.iter().filter(|c| c.bandwidth.is_some()).count() > MAX_BANDWIDTH {
        return Err(reject(format!("单次最多对 {MAX_BANDWIDTH} 条连线测试带宽")));
    }
    Ok(checks)
}

fn is_local(node: &Value, own: &HashSet<IpAddr>) -> bool {
    node["kind"] == "local"
        || node["address"]
            .as_str()
            .and_then(|a| a.parse().ok())
            .is_some_and(|ip| own.contains(&ip))
}

fn own_addresses(interfaces: Result<sysinfo::Networks>) -> HashSet<IpAddr> {
    let Ok(interfaces) = interfaces else {
        return HashSet::new();
    };
    let networks = interfaces.list().values().flat_map(|d| d.ip_networks());
    networks.map(|n| n.addr).collect()
}

pub async fn topology(task: &Task, v: &Value) -> Result {
    let start = Instant::now();
    let mut opt = probe::Options::parse(v)?;
    let limit = Duration::from_millis(integer(v, "timeout_ms", 1, 60000, 3000)?);
    let duration = match v.get("duration_s") {
        None => None,
        Some(_) => Some(Duration::from_secs(integer(v, "duration_s", 1, 600, 1)?)),
    };
    let own = own_addresses(traffic::networks().await);
    let mut graph = v["topology"].clone();
    let checks = plan(&graph, &own)?;
    let planned = checks.len();
    check_duration(&checks, &mut opt, duration, limit)?;

    let total = graph["edges"].as_array().map_or(0, Vec::len);
    let mut notes = vec![];
    for node in graph["nodes"].as_array().into_iter().flatten() {
        if node["kind"] == "local"
            && let Some(address) = node["address"].as_str().filter(|a| !a.is_empty())
            && address.parse().is_ok_and(|ip| !own.contains(&ip))
        {
            notes.push(format!(
                "图中本机地址为 {address}，与当前机器不符。以下结果代表当前机器"
            ));
        }
    }
    task.ctx
        .log(
            LogLevel::Info,
            format!("共 {total} 条连线，其中 {planned} 条从本机出发，可以实测"),
        )
        .await;
    for note in &notes {
        task.ctx.log(LogLevel::Warn, note.clone()).await;
    }

    let progress = Progress::new(task);
    let limiter = Limiter::new(200);
    let done = AtomicUsize::new(0);
    let mut rows: Vec<(Check, Value)> = stream::iter(checks)
        .map(|check| {
            let (limiter, progress, done) = (&limiter, &progress, &done);
            async move {
                let until = duration.map(|d| Instant::now() + d);
                let label = check.label.as_str();
                let row = match check.port {
                    Some(port) => {
                        let log = |ok, message| task.log(ok, format!("[{label}] {message}"));
                        let target = probe::prepare(&check.host, port).await;
                        probe::group(log, target, opt, limit, until).await
                    }
                    None => echo(task, limiter, &check, opt, limit, until).await,
                };
                let status = row["status"].as_str().unwrap_or_default();
                task.note(&format!("{label}：{}", describe(status)));
                (
                    check,
                    row,
                    done.fetch_add(1, Ordering::Relaxed) + 1,
                    progress,
                )
            }
        })
        .buffer_unordered(CONCURRENCY)
        .then(|(check, row, n, progress)| async move {
            progress.set((0, 85), n, planned, "验证连线").await;
            (check, row)
        })
        .collect()
        .await;

    for (check, row) in &mut rows {
        if let Some(wanted) = check.bandwidth
            && ["ok", "unstable"].contains(&row["status"].as_str().unwrap_or_default())
        {
            progress.set((0, 85), planned, planned, "测试带宽").await;
            measure(task, check, wanted, row).await;
        }
    }

    let mut doctor = Doctor {
        task,
        limiter: &limiter,
        limit,
        until: start + TRACE_END,
        traces: 0,
        known: HashMap::new(),
    };
    let mut results = BTreeMap::new();
    for (check, mut row) in rows {
        if row["status"] == "failed" {
            let ip = row["ip"].as_str().and_then(|ip| ip.parse().ok());
            row["message"] = json!(doctor.examine(&check, ip).await);
        }
        results.insert(check.index, (check, row));
    }
    progress.set((85, 100), 1, 1, "完成").await;
    let summary = apply(&mut graph, &results);
    for (check, row) in results.values().filter(|(_, r)| r["status"] != "ok") {
        let status = row["status"].as_str().unwrap_or_default();
        let message = row["message"].as_str().unwrap_or_default();
        task.ctx
            .log(
                LogLevel::Warn,
                format!("[{}] {}：{message}", check.label, describe(status)),
            )
            .await;
    }
    let text = ["ok", "unstable", "failed", "unverified"]
        .map(|key| format!("{} {} 条", describe(key), summary[key]))
        .join("，");
    task.ctx.log(LogLevel::Info, format!("汇总：{text}")).await;
    graph["summary"] = summary;
    graph["summary"]["notes"] = json!(notes);
    Ok(graph)
}

fn describe(status: &str) -> &'static str {
    match status {
        "ok" => "连通",
        "unstable" => "不稳定",
        "failed" => "不通",
        _ => "未验证",
    }
}

fn apply(graph: &mut Value, results: &BTreeMap<usize, (Check, Value)>) -> Value {
    let mut summary = json!({"ok":0,"unstable":0,"failed":0,"unverified":0});
    let edges = graph["edges"].as_array_mut();
    for (index, edge) in edges.into_iter().flatten().enumerate() {
        let (status, metrics, message) = match results.get(&index) {
            Some((_, row)) => (
                row["status"].as_str().unwrap_or("unverified"),
                graph::metrics(row),
                row["message"].clone(),
            ),
            None => (
                "unverified",
                json!({}),
                json!("源端不是本机，须在源端机器上运行 Custos 验证"),
            ),
        };
        if let Some(count) = summary[status].as_u64() {
            summary[status] = json!(count + 1);
        }
        edge["status"] = json!(status);
        edge["message"] = message;
        edge["metrics"] = metrics;
    }
    summary
}

async fn measure(task: &Task, check: &Check, wanted: Bandwidth, row: &mut Value) {
    let label = &check.label;
    let plan = bandwidth::Plan {
        seconds: BANDWIDTH_SECONDS,
        streams: 1,
        limit: None,
        given: [None; 2],
    };
    task.ctx
        .log(
            LogLevel::Warn,
            format!("[{label}] 开始测试带宽，约 10 秒，会占用链路"),
        )
        .await;
    let host = row["ip"].as_str().unwrap_or(&check.host).to_owned();
    let mut speeds = [0.; 2];
    let mut problem = None;
    for (i, name) in ["上行", "下行"].into_iter().enumerate() {
        let samples = iperf::measure(task, &host, wanted.port, &plan, i == 1).await;
        match samples.map(|s| bandwidth::speed(&s)) {
            Ok(Some(speed)) => {
                speeds[i] = speed.average;
                task.log(
                    true,
                    format!("[{label}] {name}带宽 {:.1} Mbit/s", speed.average),
                )
                .await;
            }
            other => {
                let why = other.err().map_or("没有数据".into(), |e| e.message);
                task.log(false, format!("[{label}] {name}带宽未能测量：{why}"))
                    .await;
                problem = Some(why);
                break;
            }
        }
    }
    let message = match problem {
        Some(why) => {
            row["status"] = json!("unverified");
            Some(format!("已连通，但带宽未能测量：{why}"))
        }
        None => {
            row["up_mbps"] = json!(speeds[0]);
            row["down_mbps"] = json!(speeds[1]);
            let short = wanted.shortfall(speeds[0], speeds[1]);
            if short.is_some() {
                row["status"] = json!("unstable");
            }
            short
        }
    };
    if let Some(message) = message {
        let before = row["message"].as_str().unwrap_or_default();
        let joined = [before, &message]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("；");
        row["message"] = json!(joined);
    }
}

async fn echo(
    task: &Task,
    limiter: &Limiter,
    check: &Check,
    opt: probe::Options,
    limit: Duration,
    until: Option<Instant>,
) -> Value {
    echo_result(
        task,
        limiter,
        &check.label,
        opt,
        limit,
        until,
        probe::resolve(&check.host).await,
    )
    .await
}

async fn echo_result(
    task: &Task,
    limiter: &Limiter,
    label: &str,
    opt: probe::Options,
    limit: Duration,
    until: Option<Instant>,
    address: std::result::Result<IpAddr, &str>,
) -> Value {
    let unverified = |message: &str| json!({"status":"unverified","message":message});
    let ip = match address {
        Ok(IpAddr::V4(ip)) => ip,
        Ok(IpAddr::V6(_)) => return unverified("暂不支持对 IPv6 地址检查 ICMP，请填写端口"),
        Err(e) => {
            task.log(false, format!("[{label}] {e}")).await;
            return json!({"status":"failed","message":e});
        }
    };
    let mut samples = vec![];
    let mut sent = 0;
    for i in 1..=opt.count {
        if i > 1 {
            tokio::time::sleep(opt.interval).await;
            if until.is_some_and(|t| Instant::now() >= t) {
                break;
            }
        }
        sent = i;
        let reply = scan::sweep(limiter, &[ip], limit / 2, |_, _, _| async {}).await;
        let Ok(reply) = reply else {
            return unverified("系统不允许普通用户使用 ICMP，请填写端口后验证");
        };
        let ms = reply.get(&ip).copied();
        samples.extend(ms);
        let text = ms.map_or("无响应".into(), |ms| format!("响应 {ms:.3} 毫秒"));
        task.log(
            ms.is_some(),
            format!("[{label}] {ip} ICMP 第 {i} 次：{text}"),
        )
        .await;
    }
    if samples.is_empty() {
        return unverified("ICMP 无响应，可能被防火墙拦截，不能断定不通。填写端口可准确验证");
    }
    opt.counted(sent).metrics(&samples)
}

struct Doctor<'a> {
    task: &'a Task,
    limiter: &'a Limiter,
    limit: Duration,
    until: Instant,
    traces: usize,
    known: HashMap<IpAddr, String>,
}

impl Doctor<'_> {
    async fn examine(&mut self, check: &Check, ip: Option<IpAddr>) -> String {
        let Some(ip) = ip else {
            return format!("无法解析 {}，请检查域名和 DNS 服务器", check.host);
        };
        let Some(port) = check.port else {
            return "不通".into();
        };
        let label = &check.label;
        let reason = match probe::connect((ip, port).into(), self.limit).await {
            Ok(_) => "复查时已连通，可能是间歇性故障",
            Err(reason) => reason,
        };
        self.diagnose(label, ip, reason).await
    }

    async fn diagnose(&mut self, label: &str, ip: IpAddr, reason: &str) -> String {
        self.task
            .ctx
            .log(
                LogLevel::Info,
                format!("[{label}] 诊断：复查结果为{reason}"),
            )
            .await;
        match reason {
            "拒绝连接" => {
                return "主机可达但端口被拒绝：服务可能未启动或只监听其他地址，也可能被防火墙拒绝"
                    .into();
            }
            "连接超时" | "无路由或网络不可达" => (),
            other => return other.into(),
        }
        if let Some(known) = self.known.get(&ip) {
            return known.clone();
        }
        let message = self.locate(label, ip, reason).await;
        self.task
            .ctx
            .log(LogLevel::Info, format!("[{label}] 诊断：{message}"))
            .await;
        self.known.insert(ip, message.clone());
        message
    }

    async fn locate(&mut self, label: &str, ip: IpAddr, reason: &str) -> String {
        if let IpAddr::V4(v4) = ip
            && let Some(evidence) = self.alive(v4).await
        {
            return format!("主机可达（{evidence}），但端口无响应，可能被防火墙丢弃");
        }
        let left = self.until.saturating_duration_since(Instant::now());
        let limit = left.min(Duration::from_secs(45));
        let hops = if self.traces < MAX_TRACES && limit > Duration::from_secs(5) {
            self.traces += 1;
            icmp::route(self.task, &format!("[{label}] 诊断"), ip, 16, limit)
                .await
                .map(|(hops, ..)| hops)
                .ok()
        } else {
            None
        };
        let silent = hops
            .as_ref()
            .is_some_and(|hops| hops.iter().all(|h| h.address.is_none()));
        let gateway = if silent { self.gateway().await } else { None };
        breakpoint(ip, reason, hops.as_deref(), gateway)
    }

    async fn gateway(&self) -> Option<(std::net::Ipv4Addr, bool)> {
        let routes = platform::routing(&self.task.commands).await.ok()?;
        let gateway = routes
            .into_iter()
            .find_map(|(_, gateway)| gateway?.parse().ok())?;
        let answered = self.alive(gateway).await.is_some();
        self.task
            .ctx
            .log(
                LogLevel::Info,
                format!(
                    "诊断：本机网关 {gateway} {}",
                    if answered { "有响应" } else { "无响应" }
                ),
            )
            .await;
        Some((gateway, answered))
    }

    async fn alive(&self, ip: std::net::Ipv4Addr) -> Option<String> {
        let wait = Duration::from_secs(1);
        let reply = scan::sweep(self.limiter, &[ip], wait, |_, _, _| async {}).await;
        if reply.is_ok_and(|r| !r.is_empty()) {
            return Some("ICMP 有响应".into());
        }
        let tries = discover::LIVENESS.map(|port| async move {
            let reply = scan::connect(self.limiter, ip, port, wait).await;
            matches!(reply, Reply::Open(_) | Reply::Refused).then_some(port)
        });
        let answered = futures_util::future::join_all(tries).await;
        if let Some(port) = answered.into_iter().flatten().next() {
            return Some(format!("端口 {port} 有响应"));
        }
        let neighbors = platform::neighbors(&self.task.commands).await;
        neighbor(&neighbors, ip)
    }
}

fn neighbor(neighbors: &[std::net::Ipv4Addr], ip: std::net::Ipv4Addr) -> Option<String> {
    neighbors
        .contains(&ip)
        .then(|| "出现在同网段的邻居表中".into())
}

fn breakpoint(
    ip: IpAddr,
    reason: &str,
    hops: Option<&[icmp::Hop]>,
    gateway: Option<(std::net::Ipv4Addr, bool)>,
) -> String {
    let prefix = if reason == "无路由或网络不可达" {
        "网络不可达。"
    } else {
        ""
    };
    let Some(hops) = hops.filter(|h| !h.is_empty()) else {
        return format!("{prefix}主机无任何响应，可能离线、地址有误或被防火墙拦截");
    };
    if hops.iter().any(|h| h.ip() == Some(ip)) {
        return format!("{prefix}路由可到达主机，但端口无响应，可能被防火墙丢弃");
    }
    match hops.iter().rev().find_map(|h| h.ip().map(|a| (h.n, a))) {
        Some((n, address)) => format!(
            "{prefix}路由追踪在第 {n} 跳（{address}）之后无响应，断点可能在该设备或其后；目标也可能离线"
        ),
        None => match gateway {
            Some((gateway, true)) => format!(
                "{prefix}本机网关 {gateway} 正常，之后没有任何响应：目标可能离线，或中途链路不通、被防火墙拦截"
            ),
            Some((gateway, false)) => {
                format!("{prefix}本机网关 {gateway} 无响应，请先检查本机到网关的连接")
            }
            None => format!("{prefix}路由追踪没有任何一跳响应，请检查本机网关和路由"),
        },
    }
}

fn check_duration(
    checks: &[Check],
    opt: &mut probe::Options,
    duration: Option<Duration>,
    limit: Duration,
) -> Result<()> {
    let waves = checks.len().div_ceil(CONCURRENCY) as u32;
    let each = match duration {
        Some(duration) => {
            if opt.interval < Duration::from_millis(100) {
                return Err(reject("按时长探测时，间隔不能小于 100 毫秒"));
            }
            opt.count = u64::MAX;
            duration + limit
        }
        None => (limit + opt.interval) * opt.count as u32,
    } + Duration::from_secs(5);
    let measured = checks.iter().filter(|c| c.bandwidth.is_some()).count() as u64;
    let longest = each * waves + Duration::from_secs(measured * (2 * BANDWIDTH_SECONDS + 2));
    if longest > PROBE_LIMIT {
        return Err(reject(format!(
            "最长可能需要 {} 秒，超过 {} 秒的上限，请减少连线、次数、时长或单次超时",
            longest.as_secs(),
            PROBE_LIMIT.as_secs()
        )));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Value {
        json!({
            "nodes":[
                {"id":"me","label":"本机","kind":"local"},
                {"id":"db","label":"数据库","address":"10.0.0.8","x":10},
                {"id":"mq","address":"mq.example.com"},
                {"id":"blank"}
            ],
            "edges":[
                {"id":"a","source":"me","target":"db","protocol":"tcp","port":5432,
                 "status":"ok","metrics":{"avg_ms":9.0}},
                {"id":"b","source":"db","target":"mq","port":1883,
                 "status":"ok","metrics":{"avg_ms":9.0}},
                {"id":"c","source":"me","target":"mq"}
            ]
        })
    }

    #[test]
    fn plans_local_edges() {
        let none = HashSet::new();
        let checks = plan(&graph(), &none).unwrap_or_default();
        let labels: Vec<_> = checks.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["本机 → 数据库:5432", "本机 → mq"]);
        assert_eq!((checks[1].index, checks[1].port), (2, None));
        let own = [IpAddr::from([10, 0, 0, 8])].into();
        assert_eq!(plan(&graph(), &own).map(|c| c.len()).ok(), Some(3));
    }

    #[test]
    fn rejects_invalid_graphs() {
        let none = HashSet::new();
        let edge = |fields: Value| {
            let mut edge = json!({"id":"x","source":"me","target":"db"});
            for (k, v) in fields.as_object().into_iter().flatten() {
                edge[k] = v.clone();
            }
            let mut g = graph();
            g["edges"] = json!([edge]);
            g
        };
        let mut duplicate = graph();
        duplicate["nodes"][1]["id"] = json!("me");
        let mut twice = graph();
        twice["edges"][1]["id"] = json!("a");
        for (graph, expected) in [
            (duplicate, "节点 me 重复"),
            (twice, "连线 a 重复"),
            (edge(json!({"target":"gone"})), "端点 gone 不存在"),
            (edge(json!({"target":"me"})), "同一个节点"),
            (edge(json!({"target":"blank","port":1})), "没有填写地址"),
            (edge(json!({"port":0})), "端口无效"),
            (edge(json!({"port":70000})), "端口无效"),
            (edge(json!({"protocol":"tcp"})), "缺少端口"),
            (edge(json!({"protocol":"route","port":1})), "不应填写端口"),
            (
                edge(json!({"port":1,"bandwidth":{"port":0}})),
                "带宽测试端口",
            ),
            (
                edge(json!({"port":1,"bandwidth":{"min_mbps":"9"}})),
                "带宽测试端口",
            ),
        ] {
            let message = plan(&graph, &none).err().map(|e| e.message);
            assert!(
                message.as_deref().is_some_and(|m| m.contains(expected)),
                "{expected}: {message:?}"
            );
        }
        let mut bad = graph();
        bad["nodes"][1]["address"] = json!("-h");
        assert!(plan(&bad, &none).is_err_and(|e| e.message.contains("不是有效")));
        let mut many = graph();
        many["edges"] = (0..257)
            .map(|i| json!({"id":i.to_string(),"source":"me","target":"db","port":1}))
            .collect();
        assert!(plan(&many, &none).is_err_and(|e| e.message.contains("最多验证 256")));
    }

    #[test]
    fn writes_results_back() {
        let mut g = graph();
        let check = plan(&g, &HashSet::new()).unwrap_or_default().remove(0);
        let row =
            json!({"status":"unstable","avg_ms":2.0,"loss_percent":25.0,"message":"丢失 25%"});
        let summary = apply(&mut g, &[(0, (check, row))].into());
        assert_eq!(
            summary,
            json!({"ok":0,"unstable":1,"failed":0,"unverified":2})
        );
        assert_eq!(
            g["edges"][0]["metrics"],
            json!({"loss_percent":25.0,"avg_ms":2.0})
        );
        assert_eq!(g["edges"][1]["status"], "unverified");
        assert_eq!(g["edges"][1]["metrics"], json!({}));
        assert!(
            g["edges"][1]["message"]
                .as_str()
                .is_some_and(|m| m.contains("源端"))
        );
        assert_eq!(g["nodes"][1]["x"], 10);
    }

    #[test]
    fn bandwidth_requirement() {
        let edge = json!({"bandwidth":{"min_mbps":100}});
        let wanted = Bandwidth::parse(&edge, "a").ok().flatten();
        let wanted = wanted.unwrap_or_else(|| unreachable!());
        assert_eq!((wanted.port, wanted.min), (5201, Some(100.)));
        assert_eq!(wanted.shortfall(100., 250.), None);
        let text = wanted.shortfall(40., 250.).unwrap_or_default();
        assert!(
            text.contains("上行 40.0") && !text.contains("下行"),
            "{text}"
        );
        let free = Bandwidth {
            min: None,
            ..wanted
        };
        assert_eq!(free.shortfall(1., 1.), None);
        assert_eq!(Bandwidth::parse(&json!({}), "a").ok(), Some(None));
    }

    #[test]
    fn finds_breakpoint() {
        let ip = IpAddr::from([10, 9, 0, 1]);
        let hop = |n, address: Option<&str>| icmp::Hop {
            n,
            address: address.map(str::to_owned),
            times: vec![address.map(|_| 1.)],
        };
        let broken = [
            hop(1, Some("10.0.0.1")),
            hop(2, Some("10.1.0.1")),
            hop(3, None),
        ];
        let text = breakpoint(ip, "连接超时", Some(&broken), None);
        assert!(text.contains("第 2 跳（10.1.0.1）之后"), "{text}");
        let reached = [hop(1, Some("10.9.0.1"))];
        assert!(breakpoint(ip, "连接超时", Some(&reached), None).contains("可到达主机"));
        assert!(breakpoint(ip, "连接超时", Some(&[hop(1, None)]), None).contains("本机网关"));
        let silent = [hop(1, None), hop(2, None)];
        let gateway = std::net::Ipv4Addr::new(10, 0, 0, 1);
        let text = breakpoint(ip, "连接超时", Some(&silent), Some((gateway, true)));
        assert!(text.contains("10.0.0.1 正常"), "{text}");
        let text = breakpoint(ip, "连接超时", Some(&silent), Some((gateway, false)));
        assert!(text.contains("10.0.0.1 无响应"), "{text}");
        let none = breakpoint(ip, "无路由或网络不可达", None, None);
        assert!(
            none.starts_with("网络不可达") && none.contains("离线"),
            "{none}"
        );
    }
}

#[cfg(test)]
#[path = "tests/diagnostics.rs"]
mod diagnostics;
