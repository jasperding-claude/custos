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
    let (refused, timeout, unreachable) = if cfg!(windows) {
        (10061, 10060, [10050, 10051, 10064, 10065])
    } else if cfg!(target_os = "macos") {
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
    if cfg!(windows) {
        (
            "ping",
            vec![if v6 { "-6" } else { "-4" }, "-n", "1", "-w", "3000"],
        )
    } else if cfg!(target_os = "macos") {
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
    if cfg!(windows) {
        (
            "tracert",
            vec![if v6 { "-6" } else { "-4" }, "-d", "-w", "3000", "-h"],
        )
    } else if cfg!(target_os = "macos") {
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
    let dirs = if cfg!(windows) {
        vec![r"C:\Windows\System32"]
    } else {
        vec!["/sbin", "/usr/sbin", "/bin", "/usr/bin"]
    };
    for dir in dirs {
        let mut path = PathBuf::from(dir).join(tool);
        if cfg!(windows) {
            path.set_extension("exe");
        }
        if tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
            return Ok(path);
        }
    }
    Err(error(code::TOOL_MISSING, &format!("缺少系统工具 {tool}")))
}

// 每次调用最多运行一个系统命令。外层取消会丢弃读取 future，随后显式终止并回收进程。
#[derive(Default)]
pub struct Commands(tokio::sync::Mutex<Option<tokio::process::Child>>);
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
        let err = || failed("系统命令读取失败");
        let mut out = BufReader::new(child.stdout.take().ok_or_else(err)?).split(b'\n');
        let mut errors = BufReader::new(child.stderr.take().ok_or_else(err)?).split(b'\n');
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
                if let Some(bytes) = bytes.map_err(|_| err())? {
                    let line = decode(&bytes);
                    if raw.len() + line.len() > 262144 {
                        return Err(failed("系统输出过长"));
                    }
                    raw.push_str(&line);
                    raw.push('\n');
                    emit(line).await;
                }
            }
            child.wait().await.map_err(|_| err())?;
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
                    parts.get(1).copied().filter(|s| ip(s))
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
                    .filter(|s| ip(s) && *s != "0.0.0.0" && *s != "::")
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
    let (tool, args, kind) = if cfg!(windows) {
        ("route", vec!["print"], Format::Windows)
    } else if cfg!(target_os = "macos") {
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
            let text = tokio::fs::read_to_string("/proc/net/route")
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
        } else if let Ok(raw) = tokio::fs::read_to_string("/proc/net/ipv6_route").await {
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

// 只接受驱动报告的协商值。虚拟接口及无数据的平台保留未知。
pub async fn speed(commands: &Commands, name: &str) -> Option<f64> {
    let speed = if cfg!(target_os = "linux") {
        tokio::fs::read_to_string(PathBuf::from("/sys/class/net").join(name).join("speed"))
            .await
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()?
    } else if cfg!(target_os = "macos") {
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
    // 按三种系统的已知输出格式编写，非现场采集。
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
        if std::env::var_os("CUSTOS_NETDIAG_FIXTURE").is_some() {
            use std::io::Write;
            let mut out = std::io::stdout();
            assert!(writeln!(out, "ready").and_then(|_| out.flush()).is_ok());
            loop {
                std::thread::park()
            }
        }
    }
    #[tokio::test]
    async fn stream_and_reap() -> std::io::Result<()> {
        let commands = Commands::default();
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args(["--exact", "platform::tests::fixture", "--nocapture"])
            .env("CUSTOS_NETDIAG_FIXTURE", "1");
        let ready = tokio::sync::Notify::new();
        let run = commands.run(&mut cmd, Duration::from_secs(3), |line| {
            if line.contains("ready") {
                ready.notify_one()
            }
            async {}
        });
        tokio::select! {
            _ = ready.notified() => {},
            _ = run => return Err(Error::other("missing live output"))
        }
        assert!(commands.0.lock().await.is_some());
        commands.stop().await;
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
        // 按中文 Windows 的格式编写。
        let codes = if cfg!(windows) {
            [10061, 10060, 10051]
        } else if cfg!(target_os = "macos") {
            [61, 60, 51]
        } else {
            [111, 110, 101]
        };
        for (code, msg) in codes
            .into_iter()
            .zip(["拒绝连接", "连接超时", "无路由或网络不可达"])
        {
            assert_eq!(raw_reason(code), msg);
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
