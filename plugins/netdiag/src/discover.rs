//! 探查可达网段，以及探测网段内的主机、端口和链路。
use super::*;
use futures_util::{StreamExt, stream};
use graph::{Graph, LOCAL};
use scan::{Limiter, Net, Reply, Scope};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    net::Ipv4Addr,
    sync::atomic::{AtomicU8, Ordering},
};

const MAX_HOSTS: u64 = 1024;
const MAX_PROBES: u64 = 65535;
/// 判断主机是否存活时尝试的端口。开放或拒绝都说明主机存在。
pub const LIVENESS: [u16; 5] = [22, 80, 443, 445, 3389];
/// 探查网关时的端口。范围大得多，只试最常见的管理端口。
const GATEWAY: [u16; 3] = [443, 80, 22];
// 各阶段从动作开始计算的截止时间，保证总时限前能给出已有结果。
const SCAN_END: Duration = Duration::from_secs(480);
const QUALITY_END: Duration = Duration::from_secs(540);
const TRACE_END: Duration = Duration::from_secs(640);

/// 存活主机及判断依据。
type Hosts = BTreeMap<Ipv4Addr, String>;
/// 每台主机的开放端口及其状态和指标。
type Open = BTreeMap<Ipv4Addr, BTreeMap<u16, Value>>;

struct Found {
    nets: Vec<Net>,
    hosts: Hosts,
    open: Open,
}

/// 本机视角的网络环境。
#[derive(Default)]
struct Env {
    local: Vec<(Ipv4Addr, Net)>,
    routes: Vec<Net>,
    gateways: BTreeSet<Ipv4Addr>,
}

impl Env {
    async fn load(task: &Task) -> Self {
        let mut env = Self::default();
        if let Ok(interfaces) = traffic::networks().await {
            for network in interfaces.list().values().flat_map(|d| d.ip_networks()) {
                if let std::net::IpAddr::V4(ip) = network.addr
                    && !ip.is_loopback()
                {
                    env.local.push((ip, Net::new(ip, network.prefix)));
                }
            }
        }
        env.local.sort();
        for (line, gateway) in platform::routing(&task.commands).await.unwrap_or_default() {
            env.routes
                .extend(platform::destination(&line).map(|(ip, p)| Net::new(ip, p)));
            env.gateways
                .extend(gateway.and_then(|g| g.parse::<Ipv4Addr>().ok()));
        }
        env
    }

    fn is_local(&self, ip: Ipv4Addr) -> bool {
        self.local.iter().any(|(own, _)| *own == ip)
    }

    fn on_link(&self, ip: Ipv4Addr) -> bool {
        ip.is_loopback() || self.local.iter().any(|(_, net)| net.contains(ip))
    }

    /// 未指定范围时探测的网段。过大的网段只取本机和网关所在的 /24，
    /// 第二项为被缩小的网段，由调用方告知用户。
    fn defaults(&self) -> (Vec<Net>, Vec<Net>) {
        let (mut nets, mut reduced) = (vec![], vec![]);
        for (own, net) in &self.local {
            if own.is_link_local() || net.prefix() > 30 {
                continue;
            }
            if net.size() <= MAX_HOSTS {
                nets.push(*net);
                continue;
            }
            reduced.push(*net);
            nets.push(Net::new(*own, 24));
            let near = self.gateways.iter().filter(|g| net.contains(**g));
            nets.extend(near.map(|g| Net::new(*g, 24)));
        }
        (distinct(nets), distinct(reduced))
    }
}

fn reject(message: impl AsRef<str>) -> RpcError {
    error(code::INVALID_PARAMS, message.as_ref())
}

/// 读取并校验用户填写的网段。
fn requested(v: &Value, env: &Env) -> Result<Vec<Net>> {
    let public = match v.get("allow_public") {
        None => false,
        Some(b) => b.as_bool().ok_or_else(invalid)?,
    };
    let Some(list) = v.get("networks") else {
        return Ok(vec![]);
    };
    let list = list
        .as_array()
        .filter(|a| a.len() <= 64)
        .ok_or_else(invalid)?;
    let mut nets = vec![];
    for item in list {
        let text = item.as_str().ok_or_else(invalid)?;
        let net: Net = text.parse().map_err(|()| {
            reject(format!(
                "网段格式不正确：{}。请使用 192.168.1.0/24 或单个 IPv4 地址",
                text.chars().take(64).collect::<String>()
            ))
        })?;
        match scan::scope(net, &env.routes) {
            Scope::Allowed => (),
            Scope::Public if public => (),
            Scope::Public => {
                return Err(reject(format!(
                    "{net} 含公网地址。确认已获授权后，开启“允许公网地址”再试"
                )));
            }
            Scope::Forbidden => {
                return Err(reject(format!("{net} 含组播或保留地址，不能探测")));
            }
        }
        nets.push(net);
    }
    Ok(nets)
}

/// 去掉重复及已被其他网段包含的网段。
fn distinct(mut nets: Vec<Net>) -> Vec<Net> {
    nets.sort_by_key(|n| (n.prefix(), *n));
    let mut kept: Vec<Net> = vec![];
    for net in nets {
        if !kept.iter().any(|k| k.covers(net)) {
            kept.push(net);
        }
    }
    kept.sort();
    kept
}

struct Options {
    limiter: Limiter,
    rate: u64,
    concurrency: usize,
    timeout: Duration,
}

impl Options {
    fn parse(v: &Value) -> Result<Self> {
        let rate = integer(v, "rate", 1, 1000, 200)?;
        Ok(Self {
            limiter: Limiter::new(rate),
            rate,
            concurrency: integer(v, "concurrency", 1, 200, 64)? as usize,
            timeout: Duration::from_millis(integer(v, "timeout_ms", 100, 5000, 800)?),
        })
    }

    /// 存活判断最坏情况下每个地址都要等到超时，注定做不完的组合应提前拒绝。
    fn check_liveness(&self, targets: usize, ports: usize) -> Result<()> {
        let probes = (targets * ports) as f64;
        let waiting = probes * self.timeout.as_secs_f64() / self.concurrency as f64;
        let seconds = waiting.max(probes / self.rate as f64);
        if seconds > SCAN_END.as_secs_f64() {
            return Err(reject(format!(
                "仅判断存活就可能需要 {seconds:.0} 秒，超过时间上限，请缩小网段、降低单次超时，或提高并发与速率"
            )));
        }
        Ok(())
    }

    async fn connect(&self, task: &Task, ip: Ipv4Addr, port: u16) -> Reply {
        let reply = scan::connect(&self.limiter, ip, port, self.timeout).await;
        let name = scan::service(port)
            .map(|s| format!("（{s}）"))
            .unwrap_or_default();
        task.probe(reply.level(), format!("{ip}:{port}{name} {}", reply.text()))
            .await;
        reply
    }
}

/// 只增不减的进度。各阶段占用固定区间。
pub struct Progress<'a> {
    task: &'a Task,
    last: AtomicU8,
}

impl<'a> Progress<'a> {
    pub fn new(task: &'a Task) -> Self {
        Self {
            task,
            last: AtomicU8::new(0),
        }
    }

    pub async fn set(&self, range: (u8, u8), done: usize, total: usize, stage: &str) {
        let span = usize::from(range.1 - range.0);
        let percent = range.0 + (span * done.min(total) / total.max(1)) as u8;
        if self.last.fetch_max(percent, Ordering::Relaxed) < percent {
            self.task
                .ctx
                .progress(Some(percent), format!("{stage} {done}/{total}"))
                .await;
        }
    }
}

/// 依次用 ICMP、TCP 和邻居表判断主机是否存活。
async fn alive(
    task: &Task,
    options: &Options,
    progress: &Progress<'_>,
    targets: &[Ipv4Addr],
    ports: &[u16],
    env: &Env,
) -> Hosts {
    let mut found = BTreeMap::new();
    for ip in targets.iter().filter(|ip| env.is_local(**ip)) {
        found.insert(*ip, "本机地址".to_string());
    }
    let remote: Vec<_> = targets
        .iter()
        .copied()
        .filter(|ip| !env.is_local(*ip))
        .collect();
    let swept = scan::sweep(
        &options.limiter,
        &remote,
        Duration::from_secs(1),
        |ip, round, ms| async move {
            task.probe(
                LogLevel::Info,
                format!("{ip} ICMP 第 {round} 次：响应 {ms:.3} 毫秒"),
            )
            .await;
        },
    )
    .await;
    match swept {
        Ok(replies) => {
            for ip in remote.iter().filter(|ip| !replies.contains_key(ip)) {
                task.probe(LogLevel::Debug, format!("{ip} ICMP 2 次均无响应"))
                    .await;
            }
            for ip in replies.into_keys() {
                task.note(&format!("存活 {ip}（ICMP）"));
                found.insert(ip, "ICMP".into());
            }
        }
        Err(_) => {
            task.ctx
                .log(
                    LogLevel::Info,
                    "系统不允许普通用户使用 ICMP，改用 TCP 与邻居表判断主机是否存活",
                )
                .await;
        }
    }
    progress.set((0, 8), 1, 1, "ICMP 探测").await;

    let rest: Vec<_> = remote
        .into_iter()
        .filter(|ip| !found.contains_key(ip))
        .collect();
    let total = rest.len();
    let mut checks = stream::iter(rest.iter().copied())
        .map(|ip| async move {
            for &port in ports {
                let reply = options.connect(task, ip, port).await;
                if reply.alive() {
                    return Some((ip, port));
                }
                if reply == Reply::Unreachable {
                    break;
                }
            }
            None
        })
        .buffer_unordered(options.concurrency)
        .enumerate();
    while let Some((i, result)) = checks.next().await {
        if let Some((ip, port)) = result {
            task.note(&format!("存活 {ip}（TCP {port}）"));
            found.insert(ip, format!("TCP {port}"));
        }
        progress.set((8, 25), i + 1, total, "判断主机存活").await;
    }
    drop(checks);
    // 前面的探测会触发地址解析。丢弃所有报文的主机，只要在同一网段就会出现在邻居表中。
    let silent: BTreeSet<_> = rest
        .into_iter()
        .filter(|ip| !found.contains_key(ip))
        .collect();
    for ip in platform::neighbors(&task.commands).await {
        if silent.contains(&ip) {
            task.probe(LogLevel::Info, format!("{ip} 出现在系统邻居表中"))
                .await;
            task.note(&format!("存活 {ip}（邻居表）"));
            found.insert(ip, "邻居表".into());
        }
    }
    found
}

fn ports_of(v: &Value) -> Result<Vec<u16>> {
    match v.get("ports") {
        None => Ok(scan::SERVICES.iter().map(|(p, _)| *p).collect()),
        Some(p) => p
            .as_str()
            .and_then(scan::ports)
            .ok_or_else(|| reject("端口格式不正确，请使用 22,80,8000-8100 的形式")),
    }
}

pub async fn discover(task: &Task, v: &Value) -> Result {
    let start = Instant::now();
    let options = Options::parse(v)?;
    let quality = probe::Options::parse(v)?;
    let ports = ports_of(v)?;
    let trace = match v.get("trace") {
        None => true,
        Some(b) => b.as_bool().ok_or_else(invalid)?,
    };
    let env = Env::load(task).await;
    let mut notes: Vec<String> = vec![];
    let mut nets = requested(v, &env)?;
    if nets.is_empty() {
        let (chosen, reduced) = env.defaults();
        if !reduced.is_empty() {
            let list = |nets: &[Net]| {
                let names: Vec<_> = nets.iter().map(Net::to_string).collect();
                names.join("、")
            };
            notes.push(format!(
                "本机网段 {} 超过 {MAX_HOSTS} 个地址，本次只探测 {}。要探测其他部分，请在“网段”中分批填写",
                list(&reduced),
                list(&chosen)
            ));
        }
        nets = chosen;
        if nets.is_empty() {
            return Err(reject("没有找到可探测的本机网段，请填写要探测的网段"));
        }
    }
    let nets = distinct(nets);
    let count = check_size(&nets, ports.len(), options.rate)?;
    let targets: Vec<_> = nets.iter().flat_map(|n| n.hosts()).collect();
    options.check_liveness(targets.len(), LIVENESS.len())?;
    let list: Vec<_> = nets.iter().map(Net::to_string).collect();
    task.ctx
        .log(
            LogLevel::Info,
            format!(
                "探测 {}：共 {} 个地址，每台存活主机检查 {} 个端口，最多 {count} 次端口探测，按每秒 {} 次计算端口扫描最长约 {} 秒",
                list.join("、"),
                targets.len(),
                ports.len(),
                options.rate,
                count.div_ceil(options.rate),
            ),
        )
        .await;
    for note in &notes {
        task.ctx.log(LogLevel::Warn, note.clone()).await;
    }

    let progress = Progress::new(task);
    let hosts = alive(task, &options, &progress, &targets, &LIVENESS, &env).await;

    // 按端口轮询各主机，避免短时间集中探测同一台设备。
    let pairs: Vec<_> = ports
        .iter()
        .flat_map(|port| hosts.keys().map(move |ip| (*ip, *port)))
        .collect();
    let total = pairs.len();
    let mut open: Open = BTreeMap::new();
    let mut done = 0;
    let mut failed = 0;
    let mut scan = stream::iter(pairs)
        .map(|(ip, port)| {
            let options = &options;
            async move { (ip, port, options.connect(task, ip, port).await) }
        })
        .buffer_unordered(options.concurrency)
        .take_until(Box::pin(tokio::time::sleep_until(start + SCAN_END)));
    while let Some((ip, port, reply)) = scan.next().await {
        done += 1;
        match reply {
            Reply::Open(ms) => {
                task.note(&format!(
                    "开放 {ip}:{port} {}",
                    scan::service(port).unwrap_or_default()
                ));
                open.entry(ip).or_default().insert(
                    port,
                    json!({"status":"ok","metrics":{"avg_ms":rounded(ms)}}),
                );
            }
            Reply::Failed => failed += 1,
            _ => (),
        }
        progress.set((25, 80), done, total, "扫描端口").await;
    }
    drop(scan);
    if done < total {
        notes.push(format!(
            "已到时间上限，还有 {} 次端口探测未执行。请缩小网段或端口范围后重试",
            total - done
        ));
    }
    if failed > 0 {
        notes.push(format!(
            "{failed} 次探测因本机资源不足未能完成，结果可能有遗漏"
        ));
    }

    measure(
        task, &options, quality, start, &mut open, &mut notes, &progress,
    )
    .await;
    let found = Found { nets, hosts, open };
    let mut graph = Graph::new(env.local.first().map(|(ip, _)| *ip));
    describe(&mut graph, &env, &found.hosts, &found.open);
    if trace {
        let until = start + TRACE_END;
        links(task, &mut graph, &env, &found, until, &mut notes).await;
    } else {
        for ip in found.hosts.keys().filter(|ip| !env.is_local(**ip)) {
            if env.on_link(*ip) {
                graph.direct(*ip);
            } else {
                graph.assumed(LOCAL, *ip, "未追踪链路");
            }
        }
    }
    progress.set((80, 100), 1, 1, "完成").await;
    Ok(report(task, graph, &found, notes).await)
}

/// 返回所有主机都存活时的端口探测次数，超出上限时说明如何调整。
fn check_size(nets: &[Net], ports: usize, rate: u64) -> Result<u64> {
    let hosts: u64 = nets.iter().map(|n| n.size()).sum();
    if hosts > MAX_HOSTS {
        return Err(reject(format!(
            "共 {hosts} 个地址，单次最多 {MAX_HOSTS} 个，请缩小网段或分批探测"
        )));
    }
    let probes = hosts * ports as u64;
    if probes > MAX_PROBES {
        return Err(reject(format!(
            "{hosts} 个地址 × {ports} 个端口共 {probes} 次探测，单次最多 {MAX_PROBES} 次，请缩小网段或端口范围"
        )));
    }
    if probes / rate > SCAN_END.as_secs() {
        return Err(reject(format!(
            "按每秒 {rate} 次计算，端口扫描最长需 {} 秒，超过时间上限，请提高速率或缩小范围",
            probes / rate
        )));
    }
    Ok(probes)
}

/// 对开放端口重复探测，得到稳定性指标。
async fn measure(
    task: &Task,
    options: &Options,
    quality: probe::Options,
    start: Instant,
    open: &mut Open,
    notes: &mut Vec<String>,
    progress: &Progress<'_>,
) {
    let targets: Vec<_> = open
        .iter()
        .flat_map(|(ip, ports)| ports.keys().map(move |p| (*ip, *p)))
        .collect();
    let total = targets.len();
    let mut results = stream::iter(targets)
        .map(|(ip, port)| async move {
            let mut samples = vec![];
            for i in 1..=quality.count {
                if i > 1 {
                    tokio::time::sleep(quality.interval).await;
                }
                let reply = scan::connect(&options.limiter, ip, port, options.timeout).await;
                if let Reply::Open(ms) = reply {
                    samples.push(ms);
                }
                task.log(
                    matches!(reply, Reply::Open(_)),
                    format!("{ip}:{port} 稳定性第 {i} 次：{}", reply.text()),
                )
                .await;
            }
            (ip, port, quality.metrics(&samples))
        })
        .buffer_unordered(options.concurrency)
        .take_until(Box::pin(tokio::time::sleep_until(start + QUALITY_END)))
        .enumerate();
    let mut done = 0;
    while let Some((i, (ip, port, row))) = results.next().await {
        done = i + 1;
        let metrics = graph::metrics(&row);
        // 扫描时已证实开放，复测全部失败说明不稳定，而不是从未连通。
        let status = if row["status"] == "ok" {
            "ok"
        } else {
            "unstable"
        };
        if let Some(slot) = open.get_mut(&ip).and_then(|p| p.get_mut(&port)) {
            let message = if row["status"] == "failed" {
                json!("扫描时开放，复测全部失败")
            } else {
                row["message"].clone()
            };
            *slot = json!({"status":status,"metrics":metrics,"message":message});
        }
        progress.set((80, 90), done, total, "测量稳定性").await;
    }
    if done < total {
        notes.push(format!("时间不足，{} 个开放端口未测量稳定性", total - done));
    }
}

fn describe(graph: &mut Graph, env: &Env, hosts: &Hosts, open: &Open) {
    let mut own = vec![];
    for (ip, evidence) in hosts {
        let ports: Vec<_> = open
            .get(ip)
            .into_iter()
            .flat_map(|p| p.keys())
            .map(|p| json!({"port":p,"service":scan::service(*p)}))
            .collect();
        if env.is_local(*ip) {
            own.extend(ports);
            continue;
        }
        let kind = if env.gateways.contains(ip) {
            "gateway"
        } else {
            "host"
        };
        let id = ip.to_string();
        graph.node(
            &id,
            json!({"label":id,"address":id,"kind":kind,"evidence":evidence,"ports":ports}),
        );
        for (port, state) in open.get(ip).into_iter().flatten() {
            let mut fields = state.clone();
            fields["protocol"] = json!("tcp");
            fields["port"] = json!(port);
            fields["service"] = json!(scan::service(*port));
            graph.edge(&format!("{ip}:{port}"), LOCAL, &id, fields);
        }
    }
    if !own.is_empty() {
        graph.node(LOCAL, json!({"ports":own}));
    }
}

/// 优先选开放端口最多的主机，其次选不在网段首尾的地址。首尾通常是网关自身，
/// 追踪到网关无法体现网段内主机的完整链路。
fn representative(far: &[Ipv4Addr], net: Net, open: &Open) -> Option<Ipv4Addr> {
    let ends = [net.hosts().next(), net.hosts().last()];
    far.iter().copied().max_by_key(|ip| {
        (
            open.get(ip).map_or(0, BTreeMap::len),
            !ends.contains(&Some(*ip)),
        )
    })
}

/// 每个非直连网段追踪一台代表主机，其余主机的链路只标为推测。
async fn links(
    task: &Task,
    graph: &mut Graph,
    env: &Env,
    found: &Found,
    until: Instant,
    notes: &mut Vec<String>,
) {
    let mut usable = true;
    for net in &found.nets {
        let (near, far): (Vec<_>, Vec<_>) = found
            .hosts
            .keys()
            .copied()
            .filter(|ip| net.contains(*ip) && !env.is_local(*ip))
            .partition(|ip| env.on_link(*ip));
        near.into_iter().for_each(|ip| graph.direct(ip));
        let Some(first) = representative(&far, *net, &found.open) else {
            continue;
        };
        let left = until.saturating_duration_since(Instant::now());
        let limit = left.min(Duration::from_secs(45));
        let hops = if usable && limit >= Duration::from_secs(5) {
            match icmp::route(task, "链路", first.into(), 16, limit).await {
                Ok((hops, _, _)) if !hops.is_empty() => Some(hops),
                Ok(_) => None,
                Err(e) => {
                    if e.code == code::TOOL_MISSING {
                        usable = false;
                        notes.push(format!("{}，未能追踪链路", e.message));
                    }
                    None
                }
            }
        } else {
            None
        };
        let (from, message) = match hops {
            Some(hops) => (
                graph.path(first, &hops),
                format!("依据同网段主机 {first} 的链路推测"),
            ),
            None => {
                graph.assumed(LOCAL, first, "未能追踪链路");
                (LOCAL.into(), "未能追踪链路".into())
            }
        };
        for ip in far.into_iter().filter(|ip| *ip != first) {
            graph.assumed(&from, ip, &message);
        }
    }
}

async fn report(task: &Task, graph: Graph, found: &Found, mut notes: Vec<String>) -> Value {
    let Found { nets, hosts, open } = found;
    let mut networks = vec![];
    for net in nets {
        let alive = hosts.keys().filter(|ip| net.contains(**ip)).count();
        let ports: usize = open
            .iter()
            .filter(|(ip, _)| net.contains(**ip))
            .map(|(_, p)| p.len())
            .sum();
        task.ctx
            .log(
                LogLevel::Info,
                format!("汇总 {net}：存活 {alive} 台，开放端口 {ports} 个"),
            )
            .await;
        networks.push(json!({"network":net.to_string(),"alive":alive,"open_ports":ports}));
    }
    for (ip, evidence) in hosts {
        let list: Vec<_> = open
            .get(ip)
            .into_iter()
            .flat_map(|p| p.keys())
            .map(|p| match scan::service(*p) {
                Some(name) => format!("{p}({name})"),
                None => p.to_string(),
            })
            .collect();
        let ports = if list.is_empty() {
            "未发现开放端口".into()
        } else {
            list.join(" ")
        };
        task.ctx
            .log(
                LogLevel::Info,
                format!("主机 {ip}（依据：{evidence}）：{ports}"),
            )
            .await;
    }
    if hosts.is_empty() {
        notes.push("未发现存活主机。防火墙可能丢弃探测报文，未发现不代表不存在".into());
    }
    notes.push("服务名称仅依据端口号推测；结果只代表本机视角".into());
    for note in &notes {
        task.ctx.log(LogLevel::Warn, note.clone()).await;
    }
    let mut output = graph.finish();
    output["summary"] = json!({"networks":networks,"notes":notes});
    output
}

/// 探查候选范围内有哪些 /24 网段可能可达。
pub async fn networks(task: &Task, v: &Value) -> Result {
    let options = Options::parse(v)?;
    let env = Env::load(task).await;
    let mut nets = requested(v, &env)?;
    if nets.is_empty() {
        nets = candidates(&env);
        if nets.is_empty() {
            return Err(reject("没有找到本机的私有网段，请填写候选网段"));
        }
    }
    if let Some(net) = nets.iter().find(|n| n.prefix() < 16) {
        return Err(reject(format!("{net} 过大，单个候选网段最大为 /16")));
    }
    let nets = distinct(nets);
    let blocks: BTreeSet<Net> = nets.iter().flat_map(|n| n.blocks()).collect();
    if blocks.len() > 1024 {
        return Err(reject(format!(
            "共 {} 个 /24 网段，单次最多 1024 个，请减少候选网段",
            blocks.len()
        )));
    }
    // 网关通常使用首个或最后一个地址。
    let targets: Vec<(Ipv4Addr, Net)> = blocks
        .iter()
        .flat_map(|net| {
            let ends: BTreeSet<_> = net
                .hosts()
                .next()
                .into_iter()
                .chain(net.hosts().last())
                .collect();
            ends.into_iter().map(move |ip| (ip, *net))
        })
        .collect();
    options.check_liveness(targets.len(), GATEWAY.len())?;
    let list: Vec<_> = nets.iter().map(Net::to_string).collect();
    task.ctx
        .log(
            LogLevel::Info,
            format!(
                "探查 {}：{} 个 /24 网段，{} 个常见网关地址，每秒最多 {} 次",
                list.join("、"),
                blocks.len(),
                targets.len(),
                options.rate
            ),
        )
        .await;
    let progress = Progress::new(task);
    let ips: Vec<_> = targets.iter().map(|(ip, _)| *ip).collect();
    let evidence = alive(task, &options, &progress, &ips, &GATEWAY, &env).await;
    let owner: HashMap<_, _> = targets.into_iter().collect();
    let mut rows: BTreeMap<Net, Value> = BTreeMap::new();
    for (own, _) in &env.local {
        if let Some(net) = blocks.iter().find(|b| b.contains(*own)) {
            rows.insert(*net, json!({"address":own,"evidence":"本机地址"}));
        }
    }
    for (ip, why) in &evidence {
        if let Some(net) = owner.get(ip) {
            rows.entry(*net)
                .or_insert_with(|| json!({"address":ip,"evidence":why}));
        }
    }
    let note = "未列出的网段不代表不可达：网关可能使用其他地址，或禁止探测";
    task.ctx
        .log(
            LogLevel::Info,
            format!("发现 {} 个可能可达的网段。{note}", rows.len()),
        )
        .await;
    let rows = rows
        .into_iter()
        .map(|(net, mut row)| {
            row["network"] = json!(net.to_string());
            row["path"] = json!(if env
                .local
                .iter()
                .any(|(_, l)| l.covers(net) || net.covers(*l))
            {
                "本机直连"
            } else if env.routes.iter().any(|r| r.prefix() >= 8 && r.covers(net)) {
                "路由表指定"
            } else {
                "默认路由"
            });
            row
        })
        .collect();
    progress.set((25, 100), 1, 1, "完成").await;
    Ok(table(
        &[
            ("network", "网段"),
            ("address", "有响应的地址"),
            ("evidence", "依据"),
            ("path", "路径"),
        ],
        rows,
    ))
}

/// 默认候选：本机私有地址所在的 /16，以及路由表中不大于 /16 的私有网段。
fn candidates(env: &Env) -> Vec<Net> {
    let own = env
        .local
        .iter()
        .filter(|(ip, _)| ip.is_private())
        .map(|(ip, _)| Net::new(*ip, 16));
    let routed = env
        .routes
        .iter()
        .copied()
        .filter(|r| (16..=30).contains(&r.prefix()))
        .filter(|r| r.hosts().next().is_some_and(|ip| ip.is_private()));
    own.chain(routed).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(s: &str) -> Net {
        s.parse().unwrap_or(Net::new(Ipv4Addr::UNSPECIFIED, 0))
    }

    fn env() -> Env {
        Env {
            local: vec![
                (Ipv4Addr::new(10, 1, 2, 3), net("10.1.2.0/24")),
                (Ipv4Addr::new(172, 17, 0, 1), net("172.17.0.0/16")),
                (Ipv4Addr::new(169, 254, 3, 4), net("169.254.0.0/16")),
                (Ipv4Addr::new(10, 8, 0, 6), net("10.8.0.6/32")),
            ],
            routes: vec![
                net("0.0.0.0/0"),
                net("192.168.40.0/22"),
                net("203.0.113.0/24"),
            ],
            gateways: [Ipv4Addr::new(10, 1, 2, 1)].into(),
        }
    }

    #[test]
    fn default_scope() {
        let env = env();
        // 过大的网段缩小为本机所在的 /24，链路本地与点对点地址不纳入。
        assert_eq!(
            env.defaults(),
            (
                vec![net("10.1.2.0/24"), net("172.17.0.0/24")],
                vec![net("172.17.0.0/16")]
            )
        );
        // 办公网常见的大网段：本机与网关相距较远时两处都探测。
        let office = Env {
            local: vec![(Ipv4Addr::new(10, 6, 53, 97), net("10.6.0.0/18"))],
            gateways: [Ipv4Addr::new(10, 6, 0, 1)].into(),
            ..Env::default()
        };
        let (chosen, reduced) = office.defaults();
        assert_eq!(chosen, [net("10.6.0.0/24"), net("10.6.53.0/24")]);
        assert_eq!(reduced, [net("10.6.0.0/18")]);
        assert!(check_size(&chosen, scan::SERVICES.len(), 200).is_ok());
        assert_eq!(
            distinct(candidates(&env)),
            [
                net("10.1.0.0/16"),
                net("10.8.0.0/16"),
                net("172.17.0.0/16"),
                net("192.168.40.0/22")
            ]
        );
        assert_eq!(
            distinct(vec![
                net("10.0.0.0/24"),
                net("10.0.0.0/25"),
                net("10.0.0.0/24")
            ]),
            [net("10.0.0.0/24")]
        );
    }

    #[test]
    fn requested_scope() {
        let env = env();
        let ask = |nets: Value, public: bool| {
            requested(&json!({"networks":nets,"allow_public":public}), &env)
                .map(|n| n.len())
                .map_err(|e| e.message)
        };
        assert_eq!(ask(json!(["10.0.0.0/24", "203.0.113.7"]), false), Ok(2));
        assert!(ask(json!(["8.8.8.8"]), false).is_err_and(|e| e.contains("公网")));
        assert_eq!(ask(json!(["8.8.8.8"]), true), Ok(1));
        assert!(ask(json!(["224.0.0.1"]), true).is_err_and(|e| e.contains("组播")));
        assert!(ask(json!(["::1"]), true).is_err_and(|e| e.contains("格式")));
        assert!(ask(json!([1]), true).is_err());
    }

    #[test]
    fn size_limits() {
        let check =
            |s: &str, ports, rate| check_size(&[net(s)], ports, rate).map_err(|e| e.message);
        assert_eq!(check("10.0.0.0/22", 47, 200), Ok(1022 * 47));
        assert!(check("10.0.0.0/21", 1, 200).is_err_and(|e| e.contains("缩小网段")));
        assert!(check("10.0.0.0/24", 65535, 1000).is_err_and(|e| e.contains("端口范围")));
        assert!(check("10.0.0.0/22", 47, 50).is_err_and(|e| e.contains("提高速率")));
        assert_eq!(check("10.0.0.1/32", 65535, 200), Ok(65535));
    }

    #[test]
    fn picks_representative() {
        let ip = |n| Ipv4Addr::new(10, 2, 0, n);
        let far = [ip(1), ip(10), ip(11), ip(254)];
        let range = net("10.2.0.0/24");
        let pick = |open| representative(&far, range, &open);
        let port = |p| (p, json!({}));
        assert_eq!(pick([(ip(10), [port(22)].into())].into()), Some(ip(10)));
        assert!(pick(Open::new()).is_some_and(|p| p == ip(10) || p == ip(11)));
        assert_eq!(representative(&[ip(1)], range, &Open::new()), Some(ip(1)));
        assert_eq!(representative(&[], range, &Open::new()), None);
    }

    #[test]
    fn describes_hosts() {
        let env = env();
        let ip = Ipv4Addr::new(10, 1, 2, 1);
        let own = Ipv4Addr::new(10, 1, 2, 3);
        let state = json!({"status":"ok","metrics":{"avg_ms":1.0}});
        let open = [
            (ip, [(22, state.clone()), (9999, state.clone())].into()),
            (own, [(80, state)].into()),
        ]
        .into();
        let hosts = [(ip, "ICMP".into()), (own, "本机地址".into())].into();
        let mut graph = Graph::new(Some(own));
        describe(&mut graph, &env, &hosts, &open);
        let out = graph.finish();
        assert_eq!(out["nodes"].as_array().map(Vec::len), Some(2));
        assert_eq!(out["nodes"][0]["ports"][0]["service"], "HTTP");
        assert_eq!(out["nodes"][1]["kind"], "gateway");
        assert_eq!(
            out["nodes"][1]["ports"][1],
            json!({"port":9999,"service":null})
        );
        // 本机自己的端口不产生连线。
        assert_eq!(out["edges"].as_array().map(Vec::len), Some(2));
        assert_eq!(out["edges"][0]["id"], "10.1.2.1:22");
        assert_eq!(out["edges"][0]["protocol"], "tcp");
        assert_eq!(out["edges"][0]["source"], "local");
    }
}
