//! 网段、端口范围、限速器，以及单次 TCP 和 ICMP 探测。
use super::*;
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};
use tokio::{
    net::{TcpStream, UdpSocket},
    time::sleep_until,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Net {
    base: u32,
    prefix: u8,
}

impl Net {
    pub fn new(ip: Ipv4Addr, prefix: u8) -> Self {
        let prefix = prefix.min(32);
        Self {
            base: ip.to_bits() & mask(prefix),
            prefix,
        }
    }

    pub fn prefix(self) -> u8 {
        self.prefix
    }

    pub fn contains(self, ip: Ipv4Addr) -> bool {
        ip.to_bits() & mask(self.prefix) == self.base
    }

    pub fn covers(self, other: Self) -> bool {
        self.prefix <= other.prefix && self.contains(other.base.into())
    }

    /// 可用主机地址，除 /31、/32 外不含网络地址和广播地址。
    pub fn hosts(self) -> impl Iterator<Item = Ipv4Addr> {
        let last = self.base | !mask(self.prefix);
        let skip = u32::from(self.prefix < 31);
        (self.base + skip..=last - skip).map(Ipv4Addr::from)
    }

    pub fn size(self) -> u64 {
        let all = 1u64 << (32 - self.prefix);
        if self.prefix < 31 { all - 2 } else { all }
    }

    /// 拆分为 /24；本身不大于 /24 时返回自身。
    pub fn blocks(self) -> impl Iterator<Item = Self> {
        let count = 1u32 << 24u8.saturating_sub(self.prefix);
        let prefix = self.prefix.max(24);
        (0..count).map(move |i| Self {
            base: self.base + (i << 8),
            prefix,
        })
    }
}

fn mask(prefix: u8) -> u32 {
    u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0)
}

impl std::fmt::Display for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.base), self.prefix)
    }
}

impl std::str::FromStr for Net {
    type Err = ();
    // 只接受规范的 IPv4，IPv6 及映射地址一律拒绝，避免绕过范围检查。
    fn from_str(s: &str) -> std::result::Result<Self, ()> {
        let (ip, prefix) = match s.trim().split_once('/') {
            Some((ip, p)) => (ip, p.parse().ok().filter(|p| *p <= 32).ok_or(())?),
            None => (s.trim(), 32),
        };
        Ok(Self::new(ip.parse().map_err(|_| ())?, prefix))
    }
}

#[derive(Debug, PartialEq)]
pub enum Scope {
    Allowed,
    /// 公网地址，须由用户显式开启。
    Public,
    /// 组播、保留及本网络地址，任何情况下都不探测。
    Forbidden,
}

/// `routes` 为本机路由表中的网段。前缀小于 8 的视为默认路由的变体
/// （VPN 常以 0.0.0.0/1 覆盖默认路由），不能据此放行公网。
pub fn scope(net: Net, routes: &[Net]) -> Scope {
    let any = |list: &[(u8, u8, u8)]| {
        list.iter()
            .map(|(a, b, p)| Net::new(Ipv4Addr::new(*a, *b, 0, 0), *p))
            .any(|r| r.covers(net) || net.covers(r))
    };
    if any(&[(0, 0, 8), (224, 0, 3)]) {
        return Scope::Forbidden;
    }
    let private = [
        (10, 0, 8),
        (172, 16, 12),
        (192, 168, 16),
        (169, 254, 16),
        (100, 64, 10),
        (127, 0, 8),
    ];
    let inside = private
        .iter()
        .map(|(a, b, p)| Net::new(Ipv4Addr::new(*a, *b, 0, 0), *p))
        .chain(routes.iter().copied().filter(|r| r.prefix >= 8))
        .any(|r| r.covers(net));
    if inside {
        Scope::Allowed
    } else {
        Scope::Public
    }
}

/// 运维常用端口。名称只依据端口号推测。
pub const SERVICES: &[(u16, &str)] = &[
    (21, "FTP"),
    (22, "SSH"),
    (23, "Telnet"),
    (53, "DNS"),
    (80, "HTTP"),
    (111, "RPC"),
    (135, "Windows RPC"),
    (389, "LDAP"),
    (443, "HTTPS"),
    (445, "SMB"),
    (873, "rsync"),
    (1433, "SQL Server"),
    (1521, "Oracle"),
    (1883, "MQTT"),
    (2049, "NFS"),
    (2181, "ZooKeeper"),
    (2379, "etcd"),
    (3000, "Grafana"),
    (3306, "MySQL"),
    (3389, "远程桌面"),
    (5236, "达梦"),
    (5432, "PostgreSQL"),
    (5601, "Kibana"),
    (5672, "RabbitMQ"),
    (5900, "VNC"),
    (6030, "TDengine"),
    (6041, "TDengine REST"),
    (6379, "Redis"),
    (6443, "Kubernetes"),
    (7001, "WebLogic"),
    (8080, "HTTP"),
    (8083, "MQTT WebSocket"),
    (8086, "InfluxDB"),
    (8123, "ClickHouse"),
    (8443, "HTTPS"),
    (8848, "Nacos"),
    (8883, "MQTT TLS"),
    (9000, "HTTP"),
    (9090, "Prometheus"),
    (9092, "Kafka"),
    (9200, "Elasticsearch"),
    (11211, "Memcached"),
    (15672, "RabbitMQ 管理"),
    (18083, "EMQX 控制台"),
    (26379, "Redis Sentinel"),
    (27017, "MongoDB"),
    (54321, "人大金仓"),
];

pub fn service(port: u16) -> Option<&'static str> {
    SERVICES
        .iter()
        .find(|(p, _)| *p == port)
        .map(|(_, name)| *name)
}

/// 解析 `22,80,8000-8100`，去重并排序。
pub fn ports(text: &str) -> Option<Vec<u16>> {
    let mut seen = std::collections::BTreeSet::new();
    for part in text.split([',', '，', ' ']).filter(|s| !s.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b) = (a.parse::<u16>().ok()?, b.parse::<u16>().ok()?);
        if a == 0 || a > b {
            return None;
        }
        seen.extend(a..=b);
    }
    (!seen.is_empty()).then(|| seen.into_iter().collect())
}

/// 所有探测共用的限速器，均匀放行。
pub struct Limiter {
    step: Duration,
    next: tokio::sync::Mutex<Instant>,
}

impl Limiter {
    pub fn new(rate: u64) -> Self {
        Self {
            step: Duration::from_secs_f64(1. / rate.max(1) as f64),
            next: tokio::sync::Mutex::new(Instant::now()),
        }
    }

    pub async fn acquire(&self) {
        let slot = {
            let mut next = self.next.lock().await;
            let slot = (*next).max(Instant::now());
            *next = slot + self.step;
            slot
        };
        sleep_until(slot).await;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reply {
    Open(f64),
    Refused,
    Silent,
    Unreachable,
    /// 本机原因导致无法探测，不代表端口关闭。
    Failed,
}

impl Reply {
    /// 对端有明确回应，无论端口是否开放。
    pub fn alive(self) -> bool {
        matches!(self, Self::Open(_) | Self::Refused)
    }

    pub fn text(self) -> String {
        match self {
            Self::Open(ms) => format!("开放 {ms:.3} 毫秒"),
            Self::Refused => "关闭（拒绝连接）".into(),
            Self::Silent => "无响应（超时）".into(),
            Self::Unreachable => "无路由或网络不可达".into(),
            Self::Failed => "本机资源不足或系统错误，未能探测".into(),
        }
    }

    /// 单次探测的日志级别：关闭与无响应在批量扫描中属于正常情况。
    pub fn level(self) -> LogLevel {
        match self {
            Self::Open(_) => LogLevel::Info,
            Self::Failed => LogLevel::Warn,
            _ => LogLevel::Debug,
        }
    }
}

/// 建立普通 TCP 连接，成功后立即关闭，不收发数据。
pub async fn connect(limiter: &Limiter, ip: Ipv4Addr, port: u16, limit: Duration) -> Reply {
    for attempt in 0..20 {
        limiter.acquire().await;
        let start = Instant::now();
        match timeout(platform::patience(limit), TcpStream::connect((ip, port))).await {
            Err(_) => return Reply::Silent,
            Ok(Ok(_)) => return Reply::Open(probe::ms(start)),
            Ok(Err(e)) if platform::exhausted(&e) => {
                tokio::time::sleep(Duration::from_millis(50 * (attempt + 1))).await;
            }
            Ok(Err(e)) => {
                return match platform::reason(&e) {
                    "拒绝连接" => Reply::Refused,
                    "连接超时" => Reply::Silent,
                    "无路由或网络不可达" => Reply::Unreachable,
                    // 对端重置等情况说明有主机响应，但端口不可用。
                    _ if e.kind() == io::ErrorKind::ConnectionReset => Reply::Refused,
                    _ => Reply::Failed,
                };
            }
        }
    }
    Reply::Failed
}

fn echo(sequence: u16) -> [u8; 16] {
    let mut packet = [0; 16];
    packet[0] = 8;
    packet[6..8].copy_from_slice(&sequence.to_be_bytes());
    packet[8..].copy_from_slice(b"custos..");
    let mut sum: u32 = packet
        .chunks(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], c[1]])))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    packet[2..4].copy_from_slice(&(!(sum as u16)).to_be_bytes());
    packet
}

// Linux 只返回 ICMP 部分，macOS 会带上 IP 头。
fn is_echo_reply(packet: &[u8]) -> bool {
    let body = match packet.first() {
        Some(b) if b >> 4 == 4 => packet.get(usize::from(b & 15) * 4..),
        _ => Some(packet),
    };
    body.is_some_and(|b| b.first() == Some(&0) && b.len() >= 8)
}

/// 用非特权 ICMP 套接字批量发送回显请求，未响应的重发一次。
/// 每次有结果时调用 `event`。系统不允许此类套接字时返回错误，由调用方降级。
pub async fn sweep<F: Future<Output = ()>>(
    limiter: &Limiter,
    targets: &[Ipv4Addr],
    wait: Duration,
    mut event: impl FnMut(Ipv4Addr, u8, f64) -> F,
) -> io::Result<HashMap<Ipv4Addr, f64>> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    let mut sent: HashMap<Ipv4Addr, Instant> = HashMap::new();
    let mut alive = HashMap::new();
    let mut buf = [0; 1500];
    for round in 1..=2 {
        let mut queue = targets
            .iter()
            .enumerate()
            .filter(|(_, ip)| !alive.contains_key(*ip))
            .map(|(i, ip)| (i, *ip))
            .collect::<Vec<_>>()
            .into_iter();
        let mut next = queue.next();
        let mut deadline = Instant::now() + wait;
        // 固定住许可，收到响应时不丢弃已排到的发送时刻。
        let mut permit = Box::pin(limiter.acquire());
        // 发送与接收交替进行，避免大量响应积压在套接字缓冲区中丢失。
        while next.is_some() || (Instant::now() < deadline && alive.len() < targets.len()) {
            tokio::select! {
                _ = &mut permit, if next.is_some() => {
                    if let Some((i, ip)) = next {
                        // 发送失败等同于没有响应，后续由 TCP 与邻居表补充判断。
                        let _ = socket.send_to(&echo(i as u16), SocketAddr::from((ip, 0))).await;
                        sent.insert(ip, Instant::now());
                    }
                    next = queue.next();
                    permit = Box::pin(limiter.acquire());
                    deadline = Instant::now() + wait;
                }
                result = socket.recv_from(&mut buf) => match result {
                    Ok((n, from)) => {
                        if let IpAddr::V4(ip) = from.ip()
                            && is_echo_reply(&buf[..n])
                            && let Some(at) = sent.get(&ip)
                            && !alive.contains_key(&ip)
                        {
                            let ms = probe::ms(*at);
                            alive.insert(ip, ms);
                            event(ip, round, ms).await;
                        }
                    }
                    // Linux 会把 ICMP 差错作为套接字错误返回，不影响其他目标。
                    Err(_) => tokio::time::sleep(Duration::from_millis(1)).await,
                },
                _ = sleep_until(deadline), if next.is_none() => break,
            }
        }
    }
    Ok(alive)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(s: &str) -> Net {
        s.parse().unwrap_or(Net::new(Ipv4Addr::UNSPECIFIED, 0))
    }

    #[test]
    fn networks() {
        assert_eq!(net("192.168.1.77/24").to_string(), "192.168.1.0/24");
        assert_eq!(net("10.0.0.1").to_string(), "10.0.0.1/32");
        for (s, first, last, size) in [
            ("10.0.0.0/30", "10.0.0.1", "10.0.0.2", 2),
            ("10.0.0.0/31", "10.0.0.0", "10.0.0.1", 2),
            ("10.0.0.9/32", "10.0.0.9", "10.0.0.9", 1),
            ("10.0.4.0/22", "10.0.4.1", "10.0.7.254", 1022),
            (
                "255.255.255.255/32",
                "255.255.255.255",
                "255.255.255.255",
                1,
            ),
        ] {
            let hosts: Vec<_> = net(s).hosts().map(|h| h.to_string()).collect();
            assert_eq!(hosts.first().map(String::as_str), Some(first));
            assert_eq!(hosts.last().map(String::as_str), Some(last));
            assert_eq!((hosts.len() as u64, net(s).size()), (size, size));
        }
        assert_eq!(net("10.1.0.0/16").blocks().count(), 256);
        assert_eq!(
            net("10.1.0.0/16").blocks().last().map(|n| n.to_string()),
            Some("10.1.255.0/24".into())
        );
        assert!(net("10.1.2.0/25").blocks().eq([net("10.1.2.0/25")]));
        for bad in [
            "10.0.0.0/33",
            "10.0.0",
            "::ffff:10.0.0.1",
            "010.0.0.1",
            "a",
            "",
            "1.1.1.1/",
            "/24",
        ] {
            assert!(bad.parse::<Net>().is_err(), "{bad}");
        }
    }

    #[test]
    fn scopes() {
        let routes = [
            net("0.0.0.0/0"),
            net("0.0.0.0/1"),
            net("128.0.0.0/1"),
            net("203.0.113.0/24"),
        ];
        for ok in [
            "10.9.0.0/16",
            "172.31.0.0/24",
            "192.168.0.0/24",
            "169.254.1.0/24",
            "100.64.0.0/24",
            "127.0.0.1/32",
            "203.0.113.128/25",
        ] {
            assert_eq!(scope(net(ok), &routes), Scope::Allowed, "{ok}");
        }
        for public in [
            "8.8.8.8/32",
            "172.32.0.0/24",
            "100.128.0.0/24",
            "192.169.0.0/24",
            "203.0.112.0/23",
            "11.0.0.0/8",
        ] {
            assert_eq!(scope(net(public), &routes), Scope::Public, "{public}");
        }
        for bad in [
            "224.0.0.1/32",
            "255.255.255.255/32",
            "0.0.0.0/8",
            "240.0.0.0/24",
        ] {
            assert_eq!(scope(net(bad), &routes), Scope::Forbidden, "{bad}");
        }
    }

    #[test]
    fn port_lists() {
        assert_eq!(ports("443, 22，80-82,81"), Some(vec![22, 80, 81, 82, 443]));
        assert_eq!(ports("1-65535").map(|p| p.len()), Some(65535));
        for bad in ["", "0", "65536", "9-1", "a", "1-", "-1", "1-2-3"] {
            assert_eq!(ports(bad), None, "{bad}");
        }
        assert!(SERVICES.is_sorted_by(|a, b| a.0 < b.0));
        assert_eq!(service(5432), Some("PostgreSQL"));
        assert_eq!(service(1), None);
    }

    #[test]
    fn icmp_packets() {
        let packet = echo(0x1234);
        let sum: u32 = packet
            .chunks(2)
            .map(|c| u32::from(u16::from_be_bytes([c[0], c[1]])))
            .sum();
        assert_eq!((sum & 0xffff) + (sum >> 16), 0xffff);
        let mut reply = packet;
        reply[0] = 0;
        assert!(is_echo_reply(&reply));
        assert!(!is_echo_reply(&packet));
        let mut with_header = vec![0x45; 1];
        with_header.resize(20, 0);
        with_header.extend(reply);
        assert!(is_echo_reply(&with_header));
        assert!(!is_echo_reply(&with_header[..20]));
        assert!(!is_echo_reply(&[]));
    }

    #[tokio::test(start_paused = true)]
    async fn limits_rate_globally() {
        let limiter = Limiter::new(100);
        let start = Instant::now();
        futures_util::future::join_all((0..201).map(|_| limiter.acquire())).await;
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_secs(2), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(2300), "{elapsed:?}");
    }

    #[tokio::test]
    async fn classifies_connections() -> io::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let limiter = Limiter::new(1000);
        let ip = Ipv4Addr::LOCALHOST;
        let limit = Duration::from_secs(5);
        assert!(matches!(
            connect(&limiter, ip, port, limit).await,
            Reply::Open(_)
        ));
        drop(listener);
        assert_eq!(connect(&limiter, ip, port, limit).await, Reply::Refused);
        assert!(Reply::Refused.alive() && !Reply::Silent.alive() && !Reply::Unreachable.alive());
        Ok(())
    }
}
