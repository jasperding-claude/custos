use super::*;
use std::{
    io::{Error, ErrorKind},
    path::PathBuf,
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};

pub fn patience(limit: Duration) -> Duration {
    patience_for(NATIVE, limit)
}

fn patience_for(kind: Format, limit: Duration) -> Duration {
    if matches!(kind, Format::Windows) {
        limit.max(Duration::from_secs(3))
    } else {
        limit
    }
}

pub fn reason(e: &Error) -> &'static str {
    match e.kind() {
        ErrorKind::ConnectionRefused => "拒绝连接",
        ErrorKind::TimedOut => "连接超时",
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable | ErrorKind::NetworkDown => {
            "无路由或网络不可达"
        }
        _ => raw_reason(e.raw_os_error().unwrap_or_default()),
    }
}

fn raw_reason(code: i32) -> &'static str {
    raw_reason_for(NATIVE, code)
}

fn raw_reason_for(kind: Format, code: i32) -> &'static str {
    let (refused, timeout, unreachable) = if matches!(kind, Format::Windows) {
        (10061, 10060, [10050, 10051, 10064, 10065])
    } else if matches!(kind, Format::Mac) {
        (61, 60, [50, 51, 64, 65])
    } else {
        (111, 110, [100, 101, 112, 113])
    };
    if code == refused {
        "拒绝连接"
    } else if code == timeout {
        "连接超时"
    } else if unreachable.contains(&code) {
        "无路由或网络不可达"
    } else {
        "其他连接错误"
    }
}

pub fn ping(v6: bool) -> (&'static str, Vec<&'static str>) {
    ping_for(NATIVE, v6)
}

fn ping_for(kind: Format, v6: bool) -> (&'static str, Vec<&'static str>) {
    if matches!(kind, Format::Windows) {
        (
            "ping",
            vec![if v6 { "-6" } else { "-4" }, "-n", "1", "-w", "3000"],
        )
    } else if matches!(kind, Format::Mac) {
        if v6 {
            ("ping6", vec!["-n", "-c", "1"])
        } else {
            ("ping", vec!["-n", "-c", "1", "-W", "3000"])
        }
    } else {
        (
            "ping",
            vec![if v6 { "-6" } else { "-4" }, "-n", "-c", "1", "-W", "3"],
        )
    }
}

pub fn trace(v6: bool) -> (&'static str, Vec<&'static str>) {
    trace_for(NATIVE, v6)
}

fn trace_for(kind: Format, v6: bool) -> (&'static str, Vec<&'static str>) {
    if matches!(kind, Format::Windows) {
        (
            "tracert",
            vec![if v6 { "-6" } else { "-4" }, "-d", "-w", "3000", "-h"],
        )
    } else if matches!(kind, Format::Mac) {
        (
            if v6 { "traceroute6" } else { "traceroute" },
            vec!["-n", "-q", "1", "-w", "3", "-m"],
        )
    } else {
        (
            "traceroute",
            vec![
                if v6 { "-6" } else { "-4" },
                "-n",
                "-q",
                "1",
                "-w",
                "3",
                "-m",
            ],
        )
    }
}

fn decode(bytes: &[u8]) -> String {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .unwrap_or_else(|_| encoding_rs::GBK.decode(bytes).0.into_owned())
}

async fn executable(tool: &str) -> Result<PathBuf> {
    executable_for(NATIVE, tool).await
}

async fn executable_for(kind: Format, tool: &str) -> Result<PathBuf> {
    let dirs = if matches!(kind, Format::Windows) {
        vec![r"C:\Windows\System32"]
    } else {
        vec!["/sbin", "/usr/sbin", "/bin", "/usr/bin"]
    };
    let mut dirs: Vec<PathBuf> = dirs.into_iter().map(PathBuf::from).collect();
    if tool == "iperf3" {
        if !matches!(kind, Format::Windows) {
            dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        dirs.extend(std::env::split_paths(&path).filter(|p| p.is_absolute()));
    }
    for dir in dirs {
        let mut path = dir.join(tool);
        if matches!(kind, Format::Windows) {
            path.set_extension("exe");
        }
        if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
            return Ok(path);
        }
    }
    Err(error(code::TOOL_MISSING, &format!("缺少系统工具 {tool}")))
}

fn read_error() -> RpcError {
    failed("系统命令读取失败")
}
fn command_error(_: std::io::Error) -> RpcError {
    read_error()
}

#[cfg(test)]
type Outputs = std::sync::Mutex<std::collections::VecDeque<(String, Result<Option<String>>)>>;

#[derive(Default)]
pub struct Commands(
    tokio::sync::Mutex<Option<tokio::process::Child>>,
    #[cfg(test)] pub Outputs,
);
impl Commands {
    pub async fn stop(&self) {
        if let Some(mut child) = self.0.lock().await.take() {
            let _ = child.kill().await;
        }
    }
    pub async fn lines<F, Fut>(
        &self,
        tool: &str,
        args: &[&str],
        limit: Duration,
        emit: F,
    ) -> Result<Option<String>>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = ()>,
    {
        #[cfg(test)]
        {
            let scripted = self.1.lock().unwrap().pop_front();
            if let Some((text, result)) = scripted {
                let mut emit = emit;
                for line in text.lines() {
                    emit(line.into()).await;
                }
                return result;
            }
        }
        let path = executable(tool).await?;
        self.run(Command::new(path).args(args), limit, emit).await
    }
    async fn run<F, Fut>(
        &self,
        command: &mut Command,
        limit: Duration,
        mut emit: F,
    ) -> Result<Option<String>>
    where
        F: FnMut(String) -> Fut,
        Fut: Future<Output = ()>,
    {
        let mut slot = self.0.lock().await;
        let child = slot.insert(
            command
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|e| {
                    if e.kind() == ErrorKind::NotFound {
                        error(code::TOOL_MISSING, "缺少系统工具")
                    } else {
                        failed("系统命令启动失败")
                    }
                })?,
        );

        let mut out = BufReader::new(child.stdout.take().ok_or_else(read_error)?).split(b'\n');
        let mut errors = BufReader::new(child.stderr.take().ok_or_else(read_error)?).split(b'\n');
        let read = async {
            let mut raw = String::new();
            let (mut stdout_open, mut stderr_open) = (true, true);
            while stdout_open || stderr_open {
                let bytes = tokio::select! {
                    line = out.next_segment(), if stdout_open => {
                        stdout_open = line.as_ref().is_ok_and(Option::is_some);
                        line
                    },
                    line = errors.next_segment(), if stderr_open => {
                        stderr_open = line.as_ref().is_ok_and(Option::is_some);
                        line
                    }
                };
                if let Some(bytes) = bytes.map_err(command_error)? {
                    let line = decode(&bytes);
                    if raw.len() + line.len() > 4 << 20 {
                        return Err(failed("系统输出过长"));
                    }
                    raw.push_str(&line);
                    raw.push('\n');
                    emit(line).await;
                }
            }
            child.wait().await.map_err(command_error)?;
            Ok(raw)
        };
        let result = timeout(limit, read).await;
        if !matches!(result, Ok(Ok(_))) {
            let _ = child.kill().await;
        }
        slot.take();
        result.ok().transpose()
    }
    async fn capture(&self, tool: &str, args: &[&str]) -> Result<String> {
        self.lines(tool, args, Duration::from_secs(5), |_| async {})
            .await?
            .ok_or_else(|| failed("系统命令超时"))
    }
}

#[derive(Clone, Copy)]
enum Format {
    Linux,
    Mac,
    Windows,
}

const NATIVE: Format = if cfg!(windows) {
    Format::Windows
} else if cfg!(target_os = "macos") {
    Format::Mac
} else {
    Format::Linux
};

fn routes(text: &str, kind: Format) -> Vec<(String, Option<String>)> {
    use std::net::IpAddr;
    text.lines()
        .filter_map(|line| {
            let parts: Vec<_> = line.split_whitespace().collect();
            let first = *parts.first()?;
            let ip = |s: &str| {
                s.split('%')
                    .next()
                    .is_some_and(|s| s.parse::<IpAddr>().is_ok())
            };
            let gateway = match kind {
                Format::Linux => {
                    if !parts.contains(&"dev") && !parts.contains(&"via") {
                        return None;
                    }
                    parts.windows(2).find(|w| w[0] == "via").map(|w| w[1])
                }
                Format::Mac => {
                    if !(first == "default"
                        || first.starts_with(|c: char| c.is_ascii_digit())
                        || first.contains(':'))
                        || parts.len() < 4
                    {
                        return None;
                    }
                    parts
                        .get(1)
                        .copied()
                        .filter(|s| ip(s) && parts[2].contains('G'))
                }
                Format::Windows => {
                    if parts.len() >= 5 && ip(first) && ip(parts[1]) {
                        Some(parts[2])
                    } else if parts.len() >= 4
                        && first.parse::<u32>().is_ok()
                        && parts[2].contains(':')
                    {
                        Some(parts[3])
                    } else {
                        return None;
                    }
                }
            };
            Some((
                line.trim().to_owned(),
                gateway
                    .filter(|s| {
                        ip(s)
                            && !["0.0.0.0", "::", "fe80::"]
                                .contains(&s.split('%').next().unwrap_or_default())
                    })
                    .map(str::to_owned),
            ))
        })
        .collect()
}

fn proc_routes(text: &str) -> Vec<(String, Option<String>)> {
    let addr = |s: &str| {
        u32::from_str_radix(s, 16)
            .ok()
            .map(|v| std::net::Ipv4Addr::from(v.to_ne_bytes()))
    };
    text.lines()
        .filter_map(|line| {
            let p: Vec<_> = line.split_whitespace().collect();
            let dst = addr(p.get(1)?)?;
            let gw = addr(p.get(2)?)?;
            let prefix = addr(p.get(7)?)?.to_bits().count_ones();
            Some((
                format!("{dst}/{prefix} 网关 {gw} 网卡 {}", p[0]),
                (!gw.is_unspecified()).then(|| gw.to_string()),
            ))
        })
        .collect()
}

pub async fn routing(commands: &Commands) -> Result<Vec<(String, Option<String>)>> {
    routing_for(NATIVE, commands, std::path::Path::new("/proc/net")).await
}

async fn routing_for(
    kind: Format,
    commands: &Commands,
    root: &std::path::Path,
) -> Result<Vec<(String, Option<String>)>> {
    let (tool, args, kind) = if matches!(kind, Format::Windows) {
        ("route", vec!["print"], Format::Windows)
    } else if matches!(kind, Format::Mac) {
        ("netstat", vec!["-rn"], Format::Mac)
    } else {
        (
            "ip",
            vec!["-o", "route", "show", "table", "all"],
            Format::Linux,
        )
    };

    let mut list = match commands.capture(tool, &args).await {
        Ok(raw) => {
            let rows = routes(&raw, kind);
            if rows.is_empty() {
                vec![(raw, None)]
            } else {
                rows
            }
        }
        Err(e) if matches!(kind, Format::Linux) => {
            let text = tokio::fs::read_to_string(root.join("route"))
                .await
                .map_err(|_| e)?;
            proc_routes(&text)
        }
        Err(e) => return Err(e),
    };
    if matches!(kind, Format::Linux) {
        if let Ok(raw) = commands
            .capture("ip", &["-6", "-o", "route", "show", "table", "all"])
            .await
        {
            list.extend(routes(&raw, kind));
        } else if let Ok(raw) = tokio::fs::read_to_string(root.join("ipv6_route")).await {
            list.extend(raw.lines().filter_map(|line| {
                let p: Vec<_> = line.split_whitespace().collect();
                let addr = |s: &str| {
                    u128::from_str_radix(s, 16)
                        .ok()
                        .map(std::net::Ipv6Addr::from)
                };
                let dst = addr(p.first()?)?;
                let prefix = u8::from_str_radix(p.get(1)?, 16).ok()?;
                let gw = addr(p.get(4)?)?;
                Some((
                    format!("{dst}/{prefix} 网关 {gw} 网卡 {}", p.last()?),
                    (!gw.is_unspecified()).then(|| gw.to_string()),
                ))
            }));
        }
    }
    Ok(list)
}

pub async fn speed(commands: &Commands, name: &str) -> Option<f64> {
    speed_for(
        NATIVE,
        commands,
        name,
        std::path::Path::new("/sys/class/net"),
    )
    .await
}

async fn speed_for(
    kind: Format,
    commands: &Commands,
    name: &str,
    root: &std::path::Path,
) -> Option<f64> {
    let speed = if matches!(kind, Format::Linux) {
        tokio::fs::read_to_string(root.join(name).join("speed"))
            .await
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()?
    } else if matches!(kind, Format::Mac) {
        let text = commands.capture("ifconfig", &[name]).await.ok()?;
        let media = text
            .lines()
            .find(|s| s.contains("media:"))?
            .split_once('(')?
            .1;
        media_speed(media)?
    } else {
        return None;
    };
    (speed > 0 && speed != u32::MAX).then_some(speed as f64)
}

#[test]
fn route_formats() {
    for (kind, sample, gw) in [
        (
            Format::Mac,
            "Destination Gateway Flags Netif Expire\ndefault 192.168.0.1 UGScg en0",
            "192.168.0.1",
        ),
        (
            Format::Linux,
            "default via 10.0.0.1 dev eth0 proto dhcp metric 10",
            "10.0.0.1",
        ),
        (
            Format::Windows,
            "网络目标 网络掩码 网关 接口 跃点数\n0.0.0.0 0.0.0.0 192.168.1.1 192.168.1.2 25",
            "192.168.1.1",
        ),
        (Format::Windows, "12 281 ::/0 fe80::1", "fe80::1"),
        (Format::Mac, "default fe80::1%en0 UGcIg en0", "fe80::1%en0"),
    ] {
        let rows = routes(sample, kind);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.as_deref(), Some(gw));
    }
    let rows = proc_routes("eth0 00000000 0100000A 0003 0 0 0 00000000");
    assert_eq!(rows[0].1.as_deref(), Some("10.0.0.1"));
}

#[tokio::test]
async fn missing_tool() {
    assert!(matches!(executable("custos-missing-tool").await,Err(e) if e.code==code::TOOL_MISSING))
}

#[cfg(test)]
mod tests {
    #[test]
    fn fixture() {
        if let Ok(address) = std::env::var("CUSTOS_NETDIAG_FIXTURE") {
            use std::io::Read;
            let mut control = std::net::TcpStream::connect(address).unwrap();
            loop {
                let mut byte = [0];
                control.read_exact(&mut byte).unwrap();
                assert_eq!(byte, [1]);
                println!("ready");
            }
        }
    }

    #[tokio::test]
    async fn stream_and_reap() -> std::io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let commands = Commands::default();
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(["--exact", "platform::tests::fixture", "--nocapture"])
            .env("CUSTOS_NETDIAG_FIXTURE", listener.local_addr()?.to_string());
        let ready = tokio::sync::Notify::new();
        let run = commands.run(&mut cmd, Duration::from_secs(15), |line| {
            if line.contains("ready") {
                ready.notify_one()
            }
            async {}
        });
        let handshake = async {
            let (mut control, _) = listener.accept().await?;
            control.write_all(&[1]).await?;
            ready.notified().await;
            Ok::<_, Error>(control)
        };
        let mut control = tokio::select! {
            result = handshake => result?,
            _ = run => return Err(Error::other("missing live output"))
        };
        {
            let mut child = commands.0.lock().await;
            assert_eq!(child.as_mut().unwrap().try_wait().unwrap(), None);
        }
        commands.stop().await;
        let closed = timeout(Duration::from_secs(15), control.read(&mut [0])).await?;
        assert!(matches!(
            closed.as_ref().map_err(Error::kind),
            Ok(0) | Err(ErrorKind::ConnectionReset)
        ));
        assert!(commands.0.lock().await.is_none());
        assert!(matches!(
            commands.run(&mut cmd, Duration::ZERO, |_| async {}).await,
            Ok(None)
        ));
        assert!(commands.0.lock().await.is_none());
        Ok(())
    }

    use super::*;
    #[test]
    fn localized() {
        for (kind, codes) in [
            (Format::Windows, [10061, 10060, 10051]),
            (Format::Mac, [61, 60, 51]),
            (Format::Linux, [111, 110, 101]),
        ] {
            for (code, msg) in codes
                .into_iter()
                .zip(["拒绝连接", "连接超时", "无路由或网络不可达"])
            {
                assert_eq!(raw_reason_for(kind, code), msg);
            }
        }
        let sample = "来自 192.0.2.1 的回复: 字节=32 时间<1ms TTL=64";
        assert_eq!(decode(&encoding_rs::GBK.encode(sample).0), sample);
        for (kind, label) in [
            (ErrorKind::TimedOut, "连接超时"),
            (ErrorKind::NetworkUnreachable, "无路由或网络不可达"),
            (ErrorKind::ConnectionRefused, "拒绝连接"),
            (ErrorKind::Other, "其他连接错误"),
        ] {
            assert_eq!(reason(&Error::new(kind, "refused timeout")), label);
        }
    }
}

fn media_speed(media: &str) -> Option<u32> {
    let normalized = media.trim().to_ascii_lowercase();
    let speed = normalized.split_once("base")?.0;
    if let Some(g) = speed.strip_suffix('g') {
        g.parse::<u32>().ok()?.checked_mul(1000)
    } else {
        speed.parse().ok()
    }
}
#[test]
fn mac_speed() {
    assert_eq!(media_speed("10Gbase-T"), Some(10000));
    assert_eq!(media_speed("2500Base-T"), Some(2500));
    assert_eq!(media_speed("auto"), None);
}

pub fn exhausted(e: &Error) -> bool {
    exhausted_for(NATIVE, e)
}

fn exhausted_for(kind: Format, e: &Error) -> bool {
    e.raw_os_error()
        .is_some_and(|c| exhaustion_codes(kind).contains(&c))
}

#[cfg(test)]
pub fn exhaustion_error() -> Error {
    Error::from_raw_os_error(exhaustion_codes(NATIVE)[0])
}

fn exhaustion_codes(kind: Format) -> &'static [i32] {
    if matches!(kind, Format::Windows) {
        &[10024, 10048, 10049, 10055]
    } else if matches!(kind, Format::Mac) {
        &[23, 24, 48, 49, 55]
    } else {
        &[23, 24, 98, 99, 105]
    }
}

fn parse_neighbors(text: &str, kind: Format) -> Vec<std::net::Ipv4Addr> {
    text.lines()
        .filter_map(|line| {
            let p: Vec<_> = line.split_whitespace().collect();
            let (ip, mac) = match kind {
                Format::Linux => {
                    let flags = u32::from_str_radix(p.get(2)?.strip_prefix("0x")?, 16).ok()?;
                    (flags & 2 != 0).then_some((*p.first()?, *p.get(3)?))?
                }
                Format::Mac => (p.get(1)?.strip_prefix('(')?.strip_suffix(')')?, *p.get(3)?),
                Format::Windows => (*p.first()?, *p.get(1)?),
            };
            let mac: Vec<u8> = mac
                .split([':', '-'])
                .map(|h| u8::from_str_radix(h, 16).ok())
                .collect::<Option<_>>()?;
            (mac.len() == 6 && mac.iter().any(|b| *b != 0) && mac[0] & 1 == 0)
                .then(|| ip.parse().ok())?
        })
        .collect()
}

pub async fn neighbors(commands: &Commands) -> Vec<std::net::Ipv4Addr> {
    neighbors_for(NATIVE, commands).await
}

async fn neighbors_for(kind: Format, commands: &Commands) -> Vec<std::net::Ipv4Addr> {
    if matches!(kind, Format::Linux) {
        let text = tokio::fs::read_to_string("/proc/net/arp")
            .await
            .unwrap_or_default();
        return parse_neighbors(&text, Format::Linux);
    }
    let (args, kind) = if matches!(kind, Format::Windows) {
        ("-a", Format::Windows)
    } else {
        ("-an", Format::Mac)
    };
    parse_neighbors(
        &commands.capture("arp", &[args]).await.unwrap_or_default(),
        kind,
    )
}

pub fn notable(line: &str, gateway: Option<&str>) -> bool {
    notable_for(line, gateway, cfg!(windows))
}
fn notable_for(line: &str, gateway: Option<&str>, windows: bool) -> bool {
    let first = line.split_whitespace().next().unwrap_or_default();
    if first == "default" {
        return gateway.is_some();
    }
    if ["local", "broadcast", "multicast", "anycast"].contains(&first) {
        return false;
    }
    match route_destination(line, windows) {
        Some((ip, prefix)) => {
            prefix < 32 && !ip.is_loopback() && !ip.is_link_local() && !ip.is_multicast()
        }
        None => {
            let (addr, prefix) = first.split_once('/').unwrap_or((first, "128"));
            prefix != "128"
                && addr
                    .parse::<std::net::Ipv6Addr>()
                    .is_ok_and(|ip| !ip.is_unicast_link_local() && !ip.is_multicast())
                || !first.contains(':') && !first.contains('.')
        }
    }
}

pub fn destination(line: &str) -> Option<(std::net::Ipv4Addr, u8)> {
    route_destination(line, cfg!(windows))
}

fn route_destination(line: &str, windows: bool) -> Option<(std::net::Ipv4Addr, u8)> {
    let mut words = line.split_whitespace();
    let first = words.next()?;
    let (addr, prefix) = match first.split_once('/') {
        Some((a, p)) => (a, Some(p.parse::<u8>().ok().filter(|p| *p <= 32)?)),
        None => (first, None),
    };
    let mut octets = [0; 4];
    let parts: Vec<_> = addr.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    for (slot, part) in octets.iter_mut().zip(&parts) {
        *slot = part.parse().ok()?;
    }
    let prefix = match prefix {
        Some(p) => p,
        None if windows => {
            let mask = words.next()?.parse::<std::net::Ipv4Addr>().ok()?.to_bits();
            (mask.leading_ones() == mask.count_ones()).then_some(mask.count_ones() as u8)?
        }
        None => 8 * parts.len() as u8,
    };
    Some((octets.into(), prefix))
}

#[test]
fn mac_gateways() {
    let table = "Internet:\n\
        Destination        Gateway            Flags               Netif Expire\n\
        default            10.6.0.1           UGScg                 en0\n\
        10.6/18            link#11            UCS                   en0      !\n\
        10.6.0.1/32        link#11            UCS                   en0      !\n\
        10.6.0.1           2:0:0:0:0:5        UHLWIir               en0   1165\n\
        127                127.0.0.1          UCS                   lo0\n\
        127.0.0.1          127.0.0.1          UH                    lo0\n\
        169.254            link#11            UCS                   en0      !\n\
        224.0.0/4          link#11            UmCS                  en0      !\n\
        default            fe80::%utun0       UGcIg               utun0\n\
        ::1                ::1                UHL                   lo0\n\
        fe80::%utun0/64    fe80::73a0%utun0   UcI                 utun0\n\
        ff00::/8           ::1                UmCI                  lo0";
    let rows = routes(table, Format::Mac);
    let gateways: Vec<_> = rows.iter().filter_map(|(_, g)| g.as_deref()).collect();
    assert_eq!(gateways, ["10.6.0.1"]);
    let shown: Vec<_> = rows
        .iter()
        .filter(|(line, gateway)| notable_for(line, gateway.as_deref(), false))
        .filter_map(|(line, _)| line.split_whitespace().next())
        .collect();
    for (line, expected) in [
        ("default via 10.0.0.1 dev eth0", true),
        ("10.0.0.0/24 dev eth0 proto kernel", true),
        ("local 10.0.0.5 dev eth0 table local", false),
        ("broadcast 10.0.0.255 dev eth0 table local", false),
        ("2001:db8::/32 dev eth0", true),
        ("fe80::/64 dev eth0", false),
    ] {
        assert_eq!(
            notable_for(line, Some("10.0.0.1"), false),
            expected,
            "{line}"
        );
    }
    assert_eq!(shown, ["default", "10.6/18"]);
}

#[test]
fn neighbor_and_route_tables() {
    for (kind, text) in [
        (
            Format::Linux,
            "IP address HW type Flags HW address Mask Device\n\
             10.0.0.1 0x1 0x2 02:fc:00:00:00:05 * eth0\n\
             10.0.0.2 0x1 0x0 00:00:00:00:00:00 * eth0",
        ),
        (
            Format::Mac,
            "? (10.0.0.1) at 2:fc:0:0:0:5 on en0 ifscope [ethernet]\n\
             ? (10.0.0.2) at (incomplete) on en0 ifscope [ethernet]\n\
             ? (10.0.0.255) at ff:ff:ff:ff:ff:ff on en0 ifscope [ethernet]\n\
             ? (224.0.0.251) at 1:0:5e:0:0:fb on en0 ifscope permanent [ethernet]",
        ),
        (
            Format::Windows,
            "接口: 10.0.0.9 --- 0x4\n  Internet 地址         物理地址              类型\n\
             \x20 10.0.0.1  02-fc-00-00-00-05  动态\n\
             \x20 10.0.0.255  ff-ff-ff-ff-ff-ff  静态",
        ),
    ] {
        assert_eq!(
            parse_neighbors(text, kind),
            [std::net::Ipv4Addr::new(10, 0, 0, 1)]
        );
    }
    for (line, windows, expected) in [
        (
            "10.8.0.0/16 via 10.0.0.1 dev eth0",
            false,
            Some("10.8.0.0/16"),
        ),
        ("10.8.0.3 dev tun0 scope link", false, Some("10.8.0.3/32")),
        ("192.168.1 link#6 UCS en0", false, Some("192.168.1.0/24")),
        ("172.16/12 10.0.0.1 UGSc en0", false, Some("172.16.0.0/12")),
        (
            "10.0.0.0 255.255.0.0 1.1.1.1 2.2.2.2 25",
            true,
            Some("10.0.0.0/16"),
        ),
        (
            "0.0.0.0 0.0.0.0 1.1.1.1 2.2.2.2 25",
            true,
            Some("0.0.0.0/0"),
        ),
        ("default via 10.0.0.1 dev eth0", false, None),
        ("fe80::/64 dev eth0", false, None),
    ] {
        assert_eq!(
            route_destination(line, windows).map(|(a, p)| format!("{a}/{p}")),
            expected.map(str::to_owned),
            "{line}"
        );
    }
}

#[cfg(test)]
#[path = "tests/systems.rs"]
mod systems;
