//! 带宽测试：两端配对后互相收发数据，以接收方统计为准。
//!
//! 所有连接都由发起端建立。监听端先发送随机数，发起端以配对码为密钥计算应答，
//! 配对码本身不在网络上传输。配对成功后立即作废，后续数据连接改用由双方随机数派生的密钥。
//! 未通过验证的连接只会收到一行随机数，不会触发数据发送。
use super::*;
use ring::{hmac, rand::SecureRandom};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

const VERSION: &str = "custos-bandwidth-1";
/// 去掉易混淆的 I、O、0、1，共 32 个字符。
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const MAX_FAILURES: usize = 5;
const MAX_PENDING: usize = 32;
const HANDSHAKE: Duration = Duration::from_secs(5);
const BASELINE: u64 = 5;
/// 等待对端下一条控制消息的上限。
const PATIENCE: Duration = Duration::from_secs(20);

type Control = BufReader<TcpStream>;

fn broken(_: std::io::Error) -> RpcError {
    failed("对端中途断开连接")
}

async fn send(stream: &mut Control, message: Value) -> Result<()> {
    let line = format!("{message}\n");
    timeout(PATIENCE, stream.get_mut().write_all(line.as_bytes()))
        .await
        .map_err(|_| failed("对端没有响应"))?
        .map_err(broken)
}

async fn receive(stream: &mut Control, limit: Duration) -> Result<Value> {
    let mut line = vec![];
    // 限制长度，避免对端不断发送而占满内存。
    let mut bounded = (&mut *stream).take(4096);
    timeout(limit, bounded.read_until(b'\n', &mut line))
        .await
        .map_err(|_| failed("对端没有响应"))?
        .map_err(broken)?;
    if line.is_empty() {
        return Err(failed("对端中途断开连接"));
    }
    serde_json::from_slice(&line)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| failed("对端不是 Custos 带宽测试服务"))
}

// ---- 配对 ----

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| failed("无法取得安全随机数"))?;
    Ok(bytes)
}

fn new_code() -> Result<String> {
    let bytes = random::<8>()?;
    Ok(bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(b % 32)]))
        .collect())
}

/// 忽略大小写、空格和连字符。
fn clean_code(text: &str) -> Option<String> {
    let code: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (code.len() == 8 && code.bytes().all(|b| ALPHABET.contains(&b))).then_some(code)
}

fn key(secret: &[u8]) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, secret)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    (text.is_ascii() && text.len().is_multiple_of(2))
        .then(|| {
            (0..text.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
                .collect()
        })
        .flatten()
}

fn statement(role: &str, theirs: &str, ours: &str, detail: &str) -> String {
    format!("{role}|{theirs}|{ours}|{detail}")
}

fn session_key(secret: &hmac::Key, server: &str, client: &str) -> hmac::Key {
    let text = statement("session", server, client, "");
    key(hmac::sign(secret, text.as_bytes()).as_ref())
}

struct Link {
    stream: Control,
    detail: String,
    session: hmac::Key,
}

/// 发起端：以 `secret` 应答监听端，并确认对方同样持有它。
async fn join(addr: SocketAddr, secret: &hmac::Key, detail: &str) -> Result<Link> {
    let socket = probe::connect(addr, HANDSHAKE)
        .await
        .map_err(|e| failed(&format!("无法连接对端 {addr}：{e}")))?;
    let _ = socket.set_nodelay(true);
    let mut stream = BufReader::new(socket);
    let hello = timeout(HANDSHAKE, receive(&mut stream, PATIENCE))
        .await
        .map_err(|_| {
            failed("对端没有响应，可能正在进行其他测试，或端口不是 Custos 带宽测试服务")
        })??;
    let server = hello["nonce"].as_str().unwrap_or_default().to_owned();
    if hello["custos"] != VERSION || server.len() != 64 {
        return Err(failed("对端不是 Custos 带宽测试服务，或版本不兼容"));
    }
    let client = hex(&random::<32>()?);
    let proof = hmac::sign(
        secret,
        statement("client", &server, &client, detail).as_bytes(),
    );
    send(
        &mut stream,
        json!({"nonce":client,"detail":detail,"proof":hex(proof.as_ref())}),
    )
    .await?;
    let answer = receive(&mut stream, HANDSHAKE)
        .await
        .map_err(|_| failed("配对失败，对端已关闭监听"))?;
    let expected = statement("server", &server, &client, detail);
    let proof = answer["proof"].as_str().and_then(unhex).unwrap_or_default();
    if hmac::verify(secret, expected.as_bytes(), &proof).is_err() {
        return Err(failed("配对失败：配对码不正确或已使用"));
    }
    Ok(Link {
        stream,
        detail: detail.into(),
        session: session_key(secret, &server, &client),
    })
}

enum Greeting {
    Accepted(Box<Link>),
    /// 应答错误，计入失败次数。
    Denied,
    /// 端口扫描、中途断开等，没有尝试配对。
    Ignored,
}

/// 监听端：验证一个新连接。
async fn greet(socket: TcpStream, secret: hmac::Key) -> Greeting {
    let _ = socket.set_nodelay(true);
    let mut stream = BufReader::new(socket);
    let Ok(nonce) = random::<32>() else {
        return Greeting::Ignored;
    };
    let server = hex(&nonce);
    let hello = json!({"custos":VERSION,"nonce":server});
    if send(&mut stream, hello).await.is_err() {
        return Greeting::Ignored;
    }
    let Ok(reply) = receive(&mut stream, HANDSHAKE).await else {
        return Greeting::Ignored;
    };
    let text = |key: &str| reply[key].as_str().unwrap_or_default().to_owned();
    let (client, detail) = (text("nonce"), text("detail"));
    let expected = statement("client", &server, &client, &detail);
    let proof = unhex(&text("proof")).unwrap_or_default();
    if client.len() != 64 || hmac::verify(&secret, expected.as_bytes(), &proof).is_err() {
        let _ = send(&mut stream, json!({"error":"denied"})).await;
        return Greeting::Denied;
    }
    let proof = hmac::sign(
        &secret,
        statement("server", &server, &client, &detail).as_bytes(),
    );
    if send(&mut stream, json!({"proof":hex(proof.as_ref())}))
        .await
        .is_err()
    {
        return Greeting::Ignored;
    }
    Greeting::Accepted(Box::new(Link {
        session: session_key(&secret, &server, &client),
        stream,
        detail,
    }))
}

/// 逐个返回通过验证的连接。每个新连接独立验证，恶意或缓慢的连接不会妨碍其他连接。
struct Gate<'a> {
    listener: &'a TcpListener,
    secret: hmac::Key,
    pending: JoinSet<Greeting>,
}

impl<'a> Gate<'a> {
    fn new(listener: &'a TcpListener, secret: hmac::Key) -> Self {
        Self {
            listener,
            secret,
            pending: JoinSet::new(),
        }
    }

    /// 应答错误时返回 `None`。
    async fn next(&mut self) -> Option<Link> {
        loop {
            tokio::select! {
                socket = self.listener.accept(), if self.pending.len() < MAX_PENDING => match socket {
                    Ok((socket, _)) => {
                        self.pending.spawn(greet(socket, self.secret.clone()));
                    }
                    // 文件描述符暂时耗尽等情况，稍后重试。
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                },
                Some(result) = self.pending.join_next() => match result {
                    Ok(Greeting::Accepted(link)) => return Some(*link),
                    Ok(Greeting::Denied) => return None,
                    _ => (),
                },
            }
        }
    }

    /// 收集属于本次会话且用途为 `detail` 的连接。
    async fn collect(&mut self, count: usize, detail: &str) -> Result<Vec<Link>> {
        let mut links = vec![];
        let end = Instant::now() + PATIENCE;
        while links.len() < count {
            let link = tokio::time::timeout_at(end, self.next())
                .await
                .map_err(|_| failed("对端没有建立测试连接"))?;
            links.extend(link.filter(|link| link.detail == detail));
        }
        Ok(links)
    }
}

// ---- 收发 ----

/// 多个连接共用的限速器。允许少量追赶，以抵消定时器的误差。
struct Pace {
    rate: f64,
    next: tokio::sync::Mutex<Instant>,
}

impl Pace {
    async fn wait(&self, bytes: usize) {
        let slot = {
            let mut next = self.next.lock().await;
            let slot = (*next).max(Instant::now() - Duration::from_millis(50));
            *next = slot + Duration::from_secs_f64(bytes as f64 / self.rate);
            slot
        };
        tokio::time::sleep_until(slot).await;
    }
}

/// 持续发送，直到返回值被丢弃。内容为随机数，避免链路上的压缩使结果偏高。
fn pump(links: Vec<Link>, limit: Option<f64>) -> Result<JoinSet<()>> {
    let rate = limit.map(|mbps| mbps * 1e6 / 8.);
    let size = rate.map_or(131072, |r| ((r / 50.) as usize).clamp(1024, 131072));
    let mut data = vec![0; size];
    ring::rand::SystemRandom::new()
        .fill(&mut data)
        .map_err(|_| failed("无法取得安全随机数"))?;
    let data = Arc::new(data);
    let pace = rate.map(|rate| {
        Arc::new(Pace {
            rate,
            next: tokio::sync::Mutex::new(Instant::now()),
        })
    });
    let mut tasks = JoinSet::new();
    for link in links {
        let (data, pace) = (data.clone(), pace.clone());
        tasks.spawn(async move {
            let mut stream = link.stream.into_inner();
            loop {
                if let Some(pace) = &pace {
                    pace.wait(data.len()).await;
                }
                if stream.write_all(&data).await.is_err() {
                    return;
                }
            }
        });
    }
    Ok(tasks)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub bytes: u64,
    pub seconds: f64,
}

impl Sample {
    pub fn mbps(self) -> f64 {
        self.bytes as f64 * 8. / 1e6 / self.seconds.max(1e-9)
    }
}

/// 接收并逐秒统计。
struct Drain {
    count: Arc<AtomicU64>,
    readers: JoinSet<()>,
    ticker: tokio::time::Interval,
    last: Instant,
}

impl Drain {
    fn new(links: Vec<Link>) -> Self {
        let count = Arc::new(AtomicU64::new(0));
        let mut readers = JoinSet::new();
        for mut link in links {
            let count = count.clone();
            readers.spawn(async move {
                let mut buffer = vec![0; 262144];
                while let Ok(n @ 1..) = link.stream.read(&mut buffer).await {
                    count.fetch_add(n as u64, Ordering::Relaxed);
                }
            });
        }
        let last = Instant::now();
        let second = Duration::from_secs(1);
        let mut ticker = tokio::time::interval_at(last + second, second);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            count,
            readers,
            ticker,
            last,
        }
    }

    /// 下一秒的数据。任一连接提前断开即视为失败。
    async fn next(&mut self) -> Result<Sample> {
        tokio::select! {
            _ = self.ticker.tick() => (),
            _ = self.readers.join_next() => return Err(failed("对端中途断开连接")),
        }
        let now = Instant::now();
        let sample = Sample {
            bytes: self.count.swap(0, Ordering::Relaxed),
            seconds: (now - self.last).as_secs_f64(),
        };
        self.last = now;
        Ok(sample)
    }
}

// ---- 统计 ----

/// 一个方向的结果。平均、最低和最高值不含第一秒，此时 TCP 仍在提速。
#[derive(Debug, PartialEq)]
pub struct Speed {
    pub average: f64,
    pub min: f64,
    pub max: f64,
    pub bytes: u64,
    pub seconds: f64,
}

pub fn speed(samples: &[Sample]) -> Option<Speed> {
    let steady = samples.get(usize::from(samples.len() >= 3)..)?;
    let rates = steady.iter().map(|s| s.mbps());
    let total = |list: &[Sample]| Sample {
        bytes: list.iter().map(|s| s.bytes).sum(),
        seconds: list.iter().map(|s| s.seconds).sum(),
    };
    let all = total(samples);
    (!steady.is_empty()).then(|| Speed {
        average: total(steady).mbps(),
        min: rates.clone().fold(f64::INFINITY, f64::min),
        max: rates.fold(0., f64::max),
        bytes: all.bytes,
        seconds: all.seconds,
    })
}

/// 总量及其来源。
fn total(
    used: Option<f64>,
    available: f64,
    given: Option<f64>,
    link: Option<f64>,
) -> (f64, &'static str) {
    if let Some(given) = given {
        (given, "用户填写")
    } else if let Some(link) = link {
        (link, "本机网卡速率，不代表整条链路")
    } else {
        (used.unwrap_or(0.) + available, "估算：已用 + 可用")
    }
}

/// 测试期间除测试外的流量与测试前相比是否明显变化。
/// 网卡计数含报文头，约多出 5%，因此以测试速度的 10% 为容差。
fn shifted(before: f64, during: f64, tested: f64) -> bool {
    (during - before).abs() > tested * 0.1 + 1.
}

/// 与对端通信所用的网卡。
pub struct Nic {
    ip: IpAddr,
    name: String,
}

pub struct Snapshot {
    /// 依次为接收、发送的字节数。
    counts: [u64; 2],
    at: Instant,
}

impl Snapshot {
    /// 到 `later` 为止的平均速率；计数器重置时没有结果。
    fn rate(&self, later: &Self, index: usize) -> Option<f64> {
        let bytes = later.counts[index].checked_sub(self.counts[index])?;
        let seconds = (later.at - self.at).as_secs_f64();
        Some(Sample { bytes, seconds }.mbps())
    }
}

impl Nic {
    pub async fn find(ip: IpAddr) -> Option<Self> {
        let networks = traffic::networks().await.ok()?;
        let owns = |d: &sysinfo::NetworkData| d.ip_networks().iter().any(|n| n.addr == ip);
        let (name, _) = networks.list().iter().find(|(_, d)| owns(d))?;
        Some(Self {
            ip,
            name: name.clone(),
        })
    }

    /// 按路由选择访问 `target` 时使用的网卡，不发送任何报文。
    pub async fn towards(target: IpAddr) -> Option<Self> {
        let any: IpAddr = if target.is_ipv4() {
            Ipv4Addr::UNSPECIFIED.into()
        } else {
            std::net::Ipv6Addr::UNSPECIFIED.into()
        };
        let socket = tokio::net::UdpSocket::bind((any, 0)).await.ok()?;
        socket.connect((target, 9)).await.ok()?;
        Self::find(socket.local_addr().ok()?.ip()).await
    }

    pub async fn read(&self) -> Option<Snapshot> {
        let networks = traffic::networks().await.ok()?;
        let data = networks.list().get(&self.name)?;
        Some(Snapshot {
            counts: [data.total_received(), data.total_transmitted()],
            at: Instant::now(),
        })
    }

    /// 测试前的现有流量，依次为接收、发送。
    pub async fn used(&self) -> [Option<f64>; 2] {
        let before = self.read().await;
        tokio::time::sleep(Duration::from_secs(BASELINE)).await;
        let after = self.read().await;
        match before.zip(after) {
            Some((a, b)) => [a.rate(&b, 0), a.rate(&b, 1)],
            None => [None; 2],
        }
    }
}

/// 两个方向的名称，以及对应的网卡计数下标（上行为发送）。
pub const DIRECTIONS: [(&str, usize); 2] = [("上行", 1), ("下行", 0)];

/// 一个方向的测量，供生成结果表格。
pub struct Measured {
    pub speed: Speed,
    /// 测试期间扣除测试流量后的其他流量。
    pub background: Option<f64>,
}

impl Measured {
    pub fn new(
        samples: &[Sample],
        span: Option<(Snapshot, Snapshot)>,
        index: usize,
    ) -> Result<Self> {
        let speed = speed(samples).ok_or_else(|| failed("没有取得测试数据"))?;
        let tested = Sample {
            bytes: speed.bytes,
            seconds: speed.seconds,
        }
        .mbps();
        let background = span
            .and_then(|(a, b)| a.rate(&b, index))
            .map(|rate| (rate - tested).max(0.));
        Ok(Self { speed, background })
    }
}

pub struct Context<'a> {
    pub nic: Option<&'a Nic>,
    /// 本机和对端测试前的流量，依次为接收、发送。
    pub used: [Option<f64>; 2],
    pub peer: [Option<f64>; 2],
    /// 用户填写的上行、下行总带宽。
    pub given: [Option<f64>; 2],
    pub limit: Option<f64>,
    pub peer_known: bool,
}

pub async fn report(task: &Task, context: Context<'_>, measured: [Measured; 2]) -> Value {
    let link = match context.nic {
        Some(nic) if !nic.ip.is_loopback() => platform::speed(&task.commands, &nic.name).await,
        _ => None,
    };
    let mut rows = vec![];
    for (i, m) in measured.iter().enumerate() {
        let (name, index) = DIRECTIONS[i];
        let used = context.used[index];
        let available = m.speed.average;
        let (all, source) = total(used, available, context.given[i], link);
        let mut notes = vec![];
        if let (Some(before), Some(during)) = (used, m.background)
            && shifted(before, during, available)
        {
            notes.push(format!(
                "测试期间其他流量约 {during:.1} Mbit/s，与测试前的 {before:.1} Mbit/s 相差较大，结果可能不准"
            ));
        }
        if context.limit.is_some_and(|limit| available >= limit * 0.9) {
            let estimated = context.given[i].or(link).is_none();
            notes.push(format!(
                "已达到限速，实际可用带宽{}可能更高",
                if estimated { "和总量" } else { "" }
            ));
        }
        let message = notes.join("；");
        let known = |v: Option<f64>| v.map_or(json!("未知"), |v| json!(v));
        let text = |v: Option<f64>| v.map_or("未知".into(), |v| format!("{v:.1}"));
        task.ctx
            .log(
                if notes.is_empty() {
                    LogLevel::Info
                } else {
                    LogLevel::Warn
                },
                format!(
                    "{name}：已用 {}，可用 {available:.1}，总量 {all:.1} Mbit/s（{source}）{message}",
                    text(used)
                ),
            )
            .await;
        rows.push(json!({
            "direction": name, "used": known(used), "available": available,
            "total": all, "source": source, "min": m.speed.min, "max": m.speed.max,
            // 对端的接收对应本机的发送。
            "peer_used": known(context.peer[1 - index]),
            "megabytes": m.speed.bytes as f64 / 1e6, "seconds": m.speed.seconds,
            "message": message,
        }));
    }
    let mut columns = vec![
        ("direction", "方向"),
        ("used", "已用 Mbit/s"),
        ("available", "可用 Mbit/s"),
        ("total", "总量 Mbit/s"),
        ("source", "总量来源"),
        ("message", "说明"),
        ("min", "最低 Mbit/s"),
        ("max", "最高 Mbit/s"),
    ];
    if context.peer_known {
        columns.push(("peer_used", "对端已用 Mbit/s"));
    }
    columns.extend([("megabytes", "传输 MB"), ("seconds", "时长（秒）")]);
    let mut output = table(&columns, rows);
    output["notes"] = json!([
        "可用带宽为实测平均值，已剔除开始提速的第 1 秒。",
        "已用只包含两端机器自身的流量；同一链路上其他机器占用的部分看不到，但会使可用值变小。",
        "测的是测试端口所在的路径，业务端口若经过不同的防火墙、代理或限速策略，速度可能不同。"
    ]);
    output
}

/// 每秒一条日志和进度，`done` 为此前已完成的秒数。
pub struct Meter<'a> {
    pub task: &'a Task,
    pub direction: &'a str,
    pub done: u64,
    pub all: u64,
}

impl Meter<'_> {
    pub async fn tick(&self, second: u64, sample: Sample) {
        let text = format!(
            "{}第 {second} 秒：{:.1} Mbit/s",
            self.direction,
            sample.mbps()
        );
        self.task.log(true, text).await;
        let percent = 100 * (self.done + second) / self.all.max(1);
        self.task
            .ctx
            .progress(
                Some(percent.min(100) as u8),
                format!("正在测试{}", self.direction),
            )
            .await;
    }
}

// ---- 监听端 ----

pub async fn listen(task: &Task, v: &Value) -> Result {
    let port = integer(v, "port", 0, 65535, 15201)? as u16;
    let wait = integer(v, "wait_s", 1, 480, 300)?;
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))
        .await
        .map_err(|e| {
            failed(&if e.kind() == std::io::ErrorKind::AddrInUse {
                format!("端口 {port} 已被占用，请换一个端口")
            } else {
                format!("无法监听端口 {port}：{}", e.kind())
            })
        })?;
    let port = listener.local_addr().map_err(broken)?.port();
    let code = new_code()?;
    let mut addresses = vec![];
    if let Ok(networks) = traffic::networks().await {
        for data in networks.list().values() {
            let ips: Vec<_> = data.ip_networks().iter().map(|n| n.addr).collect();
            if traffic::in_use(&ips) {
                addresses.extend(ips.into_iter().filter(IpAddr::is_ipv4));
            }
        }
    }
    let list: Vec<_> = addresses.iter().map(IpAddr::to_string).collect();
    task.ctx
        .log(
            LogLevel::Info,
            format!(
                "正在监听端口 {port}，本机地址 {}。{wait} 秒内无人连接将自动关闭",
                list.join("、")
            ),
        )
        .await;
    // 配对码不写入日志，只通过进度显示。它一次有效，且监听结束后作废。
    task.ctx
        .progress(
            Some(0),
            format!("配对码 {}-{}，端口 {port}", &code[..4], &code[4..]),
        )
        .await;

    let mut gate = Gate::new(&listener, key(code.as_bytes()));
    let end = Instant::now() + Duration::from_secs(wait);
    let mut failures = 0;
    let mut control = loop {
        let link = tokio::time::timeout_at(end, gate.next())
            .await
            .map_err(|_| failed("等待超时，没有对端连接，已关闭监听"))?;
        if let Some(link) = link {
            break link;
        }
        failures += 1;
        task.log(false, format!("第 {failures} 次配对失败")).await;
        if failures >= MAX_FAILURES {
            return Err(failed("连续 5 次配对失败，已关闭监听"));
        }
    };
    // 从此处起原配对码作废，只接受由本次会话派生的密钥。
    let mut gate = Gate::new(&listener, control.session.clone());
    let peer = control.stream.get_ref().peer_addr().map_err(broken)?.ip();
    let local = control.stream.get_ref().local_addr().map_err(broken)?.ip();
    let plan: Value = serde_json::from_str(&control.detail).unwrap_or_default();
    let seconds = integer(&plan, "seconds", 1, 60, 10)?;
    let streams = integer(&plan, "streams", 1, 8, 1)? as usize;
    let limit = number(&plan, "limit_mbps", 0.1, 1e5)?;
    task.log(true, format!("已与 {peer} 配对")).await;
    task.ctx
        .progress(Some(5), format!("已与 {peer} 配对"))
        .await;

    let nic = Nic::find(local).await;
    let used = match &nic {
        Some(nic) => nic.used().await,
        None => [None; 2],
    };
    send(&mut control.stream, json!({"used":used})).await?;

    let all = 2 * seconds;
    // 对端的上行，由本机接收。
    let mut drain = Drain::new(gate.collect(streams, "up").await?);
    let meter = Meter {
        task,
        direction: "接收",
        done: 0,
        all,
    };
    let mut up = vec![];
    for second in 1..=seconds {
        let sample = drain.next().await?;
        up.push(sample);
        meter.tick(second, sample).await;
        let line = json!({"bytes":sample.bytes,"seconds":sample.seconds});
        send(&mut control.stream, line).await?;
    }
    send(&mut control.stream, json!({"done":true})).await?;

    drop(drain);
    let sending = pump(gate.collect(streams, "down").await?, limit)?;
    let limit = Duration::from_secs(seconds) + PATIENCE;
    let reply = receive(&mut control.stream, limit).await?;
    drop(sending);
    let show = |v: Option<f64>| v.map_or("未知".into(), |v| format!("{v:.1} Mbit/s"));
    let received = speed(&up).map(|s| s.average);
    let sent = reply["average"].as_f64();
    task.ctx
        .log(
            LogLevel::Info,
            format!("测试完成：接收 {}，发送 {}", show(received), show(sent)),
        )
        .await;
    Ok(json!({"items":[
        item("对端", peer.to_string()),
        item("接收", show(received)),
        item("发送", show(sent)),
        item("测试前本机接收流量", show(used[0])),
        item("测试前本机发送流量", show(used[1])),
        item("监听端口", format!("{port}（已关闭）")),
    ]}))
}

// ---- 发起端 ----

pub struct Plan {
    pub seconds: u64,
    pub streams: u64,
    pub limit: Option<f64>,
    pub given: [Option<f64>; 2],
}

impl Plan {
    pub fn parse(v: &Value) -> Result<Self> {
        Ok(Self {
            seconds: integer(v, "seconds", 1, 60, 10)?,
            streams: integer(v, "streams", 1, 8, 1)?,
            limit: number(v, "limit_mbps", 0.1, 1e5)?,
            given: [
                number(v, "up_mbps", 0.1, 1e6)?,
                number(v, "down_mbps", 0.1, 1e6)?,
            ],
        })
    }

    pub async fn announce(&self, task: &Task) {
        let limit = match self.limit {
            Some(limit) => format!("限速 {limit} Mbit/s"),
            None => "不限速，会尽可能占满链路，可能影响现场业务".into(),
        };
        task.ctx
            .log(
                LogLevel::Warn,
                format!("每个方向测试 {} 秒，{limit}", self.seconds),
            )
            .await;
    }
}

async fn open(addr: SocketAddr, key: &hmac::Key, detail: &str, count: u64) -> Result<Vec<Link>> {
    let mut links = vec![];
    for _ in 0..count {
        links.push(join(addr, key, detail).await?);
    }
    Ok(links)
}

pub async fn snapshot(nic: &Option<Nic>) -> Option<Snapshot> {
    nic.as_ref()?.read().await
}

pub async fn test(task: &Task, v: &Value) -> Result {
    let host = probe::host(&v["host"])?;
    let port = integer(v, "port", 1, 65535, 15201)? as u16;
    let code = v["code"].as_str().and_then(clean_code).ok_or_else(|| {
        error(
            code::INVALID_PARAMS,
            "配对码格式不正确，应为 8 位字母和数字",
        )
    })?;
    let plan = Plan::parse(v)?;
    plan.announce(task).await;
    let ip = probe::resolve(host).await.map_err(failed)?;
    let addr = SocketAddr::new(ip, port);
    let mut detail = json!({"seconds":plan.seconds,"streams":plan.streams});
    if let Some(limit) = plan.limit {
        detail["limit_mbps"] = json!(limit);
    }
    let mut control = join(addr, &key(code.as_bytes()), &detail.to_string()).await?;
    task.log(true, format!("已与 {addr} 配对")).await;
    let local = control.stream.get_ref().local_addr().map_err(broken)?.ip();
    let nic = Nic::find(local).await;
    task.ctx
        .progress(Some(0), format!("测量现有流量，约 {BASELINE} 秒"))
        .await;
    let used = async {
        match &nic {
            Some(nic) => nic.used().await,
            None => [None; 2],
        }
    };
    let (used, reply) = tokio::join!(
        used,
        receive(
            &mut control.stream,
            Duration::from_secs(BASELINE) + PATIENCE
        )
    );
    let reply = reply?;
    let peer = [reply["used"][0].as_f64(), reply["used"][1].as_f64()];

    let all = BASELINE + 2 * plan.seconds;
    let meter = |direction, done| Meter {
        task,
        direction,
        done,
        all,
    };

    let links = open(addr, &control.session, "up", plan.streams).await?;
    let before = snapshot(&nic).await;
    let sending = pump(links, plan.limit)?;
    let mut samples = vec![];
    loop {
        let message = receive(&mut control.stream, PATIENCE).await?;
        if message["done"] == true {
            break;
        }
        let sample = Sample {
            bytes: message["bytes"].as_u64().unwrap_or(0),
            seconds: message["seconds"].as_f64().unwrap_or(1.),
        };
        samples.push(sample);
        meter("上行", BASELINE)
            .tick(samples.len() as u64, sample)
            .await;
        if samples.len() as u64 > plan.seconds {
            return Err(failed("对端返回了无效的数据"));
        }
    }
    let span = before.zip(snapshot(&nic).await);
    drop(sending);
    let up = Measured::new(&samples, span, DIRECTIONS[0].1)?;

    let links = open(addr, &control.session, "down", plan.streams).await?;
    let before = snapshot(&nic).await;
    let mut drain = Drain::new(links);
    let mut samples = vec![];
    for second in 1..=plan.seconds {
        let sample = drain.next().await?;
        samples.push(sample);
        meter("下行", BASELINE + plan.seconds)
            .tick(second, sample)
            .await;
    }
    let span = before.zip(snapshot(&nic).await);
    let down = Measured::new(&samples, span, DIRECTIONS[1].1)?;
    send(&mut control.stream, json!({"average":down.speed.average})).await?;
    let context = Context {
        nic: nic.as_ref(),
        used,
        peer,
        given: plan.given,
        limit: plan.limit,
        peer_known: true,
    };
    Ok(report(task, context, [up, down]).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() -> Result<()> {
        let code = new_code()?;
        assert_eq!(clean_code(&code).as_ref(), Some(&code));
        let typed = format!("{}-{} ", &code[..4], &code[4..]).to_lowercase();
        assert_eq!(clean_code(&typed), Some(code));
        for bad in ["", "ABCD", "ABCDEFGHJ", "ABCDEFG0", "ABCDEFG中"] {
            assert_eq!(clean_code(bad), None, "{bad}");
        }
        assert_ne!(new_code()?, new_code()?);
        assert_eq!(unhex("0aff"), Some(vec![10, 255]));
        for bad in ["0", "zz", "中文"] {
            assert_eq!(unhex(bad), None);
        }
        Ok(())
    }

    #[test]
    fn statistics() {
        let sample = |mbps: f64| Sample {
            bytes: (mbps * 1e6 / 8.) as u64,
            seconds: 1.,
        };
        // 第一秒不计入平均、最低和最高，但计入传输总量。
        let s = speed(&[sample(8.), sample(80.), sample(120.)]);
        let s = s.unwrap_or_else(|| unreachable!());
        assert_eq!((s.average, s.min, s.max), (100., 80., 120.));
        assert_eq!((s.bytes, s.seconds), (26_000_000, 3.));
        // 样本太少时全部计入。
        assert_eq!(speed(&[sample(8.)]).map(|s| s.average), Some(8.));
        assert_eq!(speed(&[]), None);
    }

    #[test]
    fn three_numbers() {
        // 用户填写优先于网卡速率，都没有时为估算。
        assert_eq!(
            total(Some(30.), 60., Some(100.), Some(1000.)),
            (100., "用户填写")
        );
        assert_eq!(total(Some(30.), 60., None, Some(1000.)).0, 1000.);
        let (all, source) = total(Some(30.), 60., None, None);
        assert_eq!(all, 90.);
        assert!(source.contains("估算"));
        assert_eq!(total(None, 60., None, None).0, 60.);
    }

    #[test]
    fn background_changes() -> Result<()> {
        assert!(!shifted(5., 9., 100.));
        assert!(shifted(5., 40., 100.));
        assert!(shifted(40., 5., 100.));
        let at = Instant::now();
        let snap = |bytes, seconds| Snapshot {
            counts: [0, bytes],
            at: at + Duration::from_secs(seconds),
        };
        let samples = [Sample {
            bytes: 12_500_000,
            seconds: 1.,
        }; 4];
        // 网卡共发送 150 Mbit/s，其中测试占 100。
        let m = Measured::new(&samples, Some((snap(0, 0), snap(75_000_000, 4))), 1)?;
        assert_eq!(m.background, Some(50.));
        // 计数器重置后没有结果，而不是错误的数值。
        let m = Measured::new(&samples, Some((snap(10, 0), snap(5, 4))), 1)?;
        assert_eq!(m.background, None);
        Ok(())
    }
}
