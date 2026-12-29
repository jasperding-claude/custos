use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const LIMIT: Duration = Duration::from_secs(15);

struct Process(Child, mpsc::Receiver<String>, Instant);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Process {
    fn start() -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut child = Command::new(env!("CARGO_BIN_EXE_custos-netdiag"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().ok_or("missing stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                if !matches!(reader.read_line(&mut line),Ok(n) if n>0) || tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut plugin = Self(child, rx, deadline);
        plugin.send(json!({"id":1,"method":"initialize","params":{"protocol_versions":[0],"core_version":"0.1.0","data_dir":".","locale":"zh-CN"}}))?;
        assert_eq!(plugin.read()?["result"]["plugin"]["id"], "custos.netdiag");
        Ok(plugin)
    }
    fn send(&mut self, mut request: Value) -> Result {
        request["jsonrpc"] = json!("2.0");
        writeln!(self.0.stdin.as_mut().ok_or("missing stdin")?, "{request}")?;
        Ok(())
    }
    fn read(&self) -> Result<Value> {
        let line = self
            .1
            .recv_timeout(LIMIT.min(self.2.saturating_duration_since(Instant::now())))?;
        assert!(line.ends_with('\n'));
        Ok(serde_json::from_str(&line)?)
    }
    fn wait(&mut self) -> Result {
        let deadline = self.2.min(Instant::now() + LIMIT);
        loop {
            if let Some(status) = self.0.try_wait()? {
                assert!(status.success());
                return Ok(());
            }
            assert!(Instant::now() < deadline, "plugin did not exit");
            std::thread::yield_now();
        }
    }
    fn invoke(&mut self, action: &str, input: Value) -> Result {
        self.send(json!({"id":2,"method":"action.invoke","params":{"action":action,"input":input,"task_id":"t","connection":null}}))
    }
}

impl Process {
    fn finish(&mut self) -> Result {
        drop(self.0.stdin.take());
        self.wait()
    }
}
#[test]
fn tcp_logs_before_response() -> Result {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let mut listener = Some(listener);
    let mut p = Process::start()?;
    for ok in [true, false] {
        p.invoke(
            "tcp_check",
            json!({"targets":[{"host":"127.0.0.1","port":port}],"count":3,"interval_ms":0}),
        )?;
        for i in 1..=3 {
            let log = p.read()?;
            assert_eq!(log["method"], "task.log");
            assert_eq!(log["params"]["level"], if ok { "info" } else { "warn" });
            let msg = log["params"]["message"].as_str().ok_or("log")?;
            assert!(
                msg.contains(&format!("127.0.0.1:{port}"))
                    && msg.contains(&format!("第 {i} 次"))
                    && msg.contains(if ok { "毫秒" } else { "拒绝连接" })
            );
        }
        let reply = p.read()?;
        let row = &reply["result"]["output"]["rows"][0];
        assert_eq!(row["success"], if ok { 3 } else { 0 });
        assert_eq!(row["ip"], "127.0.0.1");
        if ok {
            drop(listener.take());
        }
    }
    p.finish()
}
#[test]
fn cancel_after_first_log() -> Result {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let mut p = Process::start()?;
    p.invoke("tcp_check",json!({"targets":[{"host":"127.0.0.1","port":listener.local_addr()?.port()}],"interval_ms":60000}))?;
    assert_eq!(p.read()?["method"], "task.log");
    p.send(json!({"method":"action.cancel","params":{"task_id":"t"}}))?;
    let summary = p.read()?;
    assert_eq!(summary["method"], "task.log");
    assert!(
        summary["params"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("已完成 1 次，成功 1 次"))
    );
    assert_eq!(p.read()?["error"]["code"], -32001);
    p.finish()
}

#[test]
fn bounds_before_io() -> Result {
    let mut p = Process::start()?;
    let pair = json!({"host":"127.0.0.1","port":80});
    for (name, v) in [
        ("tcp_check", json!({"targets":vec![pair.clone();257]})),
        ("tcp_check", json!({"targets":[pair],"count":0})),
        (
            "tcp_check",
            json!({"targets":vec![pair.clone();65],"count":4,"timeout_ms":60000}),
        ),
        (
            "ping",
            json!({"host":"127.0.0.1","count":100,"interval_ms":60000}),
        ),
        ("tcp_check", json!({"targets":[pair],"timeout_ms":-1})),
        ("tcp_check", json!({"targets":[pair],"interval_ms":60001})),
        ("tcp_check", json!({"targets":[pair],"jitter_ms":-1})),
        ("tcp_check", json!({"targets":[pair],"loss_percent":101})),
        ("tcp_check", json!({"targets":[pair],"jitter_percent":null})),
        ("tls_inspect", json!({"host":"localhost","port":65536})),
        ("traffic_usage", json!({"seconds":601})),
        ("traffic_usage", json!({"up_mbps":0})),
        ("traffic_usage", json!({"down_mbps":-2})),
        ("traceroute", json!({"host":"localhost","max_hops":65})),
        ("ping", json!({"host":"-h"})),
        ("traceroute", json!({"host":"example.com;id"})),
    ] {
        p.invoke(name, v)?;
        assert_eq!(p.read()?["error"]["code"], -32602);
    }
    p.finish()
}

#[test]
fn inspect_invalid_certificates() -> Result {
    use rcgen::{CertificateParams, KeyPair, date_time_ymd};
    use tokio_rustls::rustls::{self, ServerConfig, ServerConnection};
    let mut p = Process::start()?;
    for expired in [false, true] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let mut params = CertificateParams::new(vec!["localhost".into()])?;
        if expired {
            params.not_before = date_time_ymd(2000, 1, 1);
            params.not_after = date_time_ymd(2001, 1, 1);
        }
        let key = KeyPair::generate()?;
        let cert = params.self_signed(&key)?;
        #[allow(deprecated)]
        let provider = rustls::crypto::ring::default_provider();
        let config = ServerConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )?;
        let mut server = ServerConnection::new(config.into())?;
        let worker = std::thread::spawn(move || -> std::io::Result<usize> {
            use std::io::Read;
            let (mut socket, _) = listener.accept()?;
            socket.set_read_timeout(Some(LIMIT))?;
            while server.is_handshaking() {
                server.complete_io(&mut socket)?;
            }
            let mut byte = [0];
            match (rustls::Stream::new(&mut server, &mut socket)).read(&mut byte) {
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    Ok(0)
                }
                result => result,
            }
        });
        p.invoke(
            "tls_inspect",
            json!({"host":"127.0.0.1","port":port,"sni":if expired{"wrong.test"}else{"localhost"}}),
        )?;
        assert_eq!(p.read()?["method"], "task.log");
        let reply = p.read()?;
        let items = reply["result"]["output"]["items"]
            .as_array()
            .ok_or_else(|| reply.to_string())?;
        assert!(
            items
                .iter()
                .any(|i| i["label"] == "受信任" && i["value"] == false)
        );
        let text = reply.to_string();
        for part in ["自签名", "有效期", "证书链", "Mozilla", "TLS 1."] {
            assert!(text.contains(part), "{text}")
        }
        assert_eq!(text.contains("已过期"), expired);
        assert_eq!(text.contains("不匹配"), expired);
        assert_eq!(worker.join().map_err(|_| "server")??, 0);
    }
    p.finish()
}

#[test]
fn legacy_protocol_alert() -> Result {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        use std::io::Read;
        let (mut socket, _) = listener.accept()?;
        socket.set_read_timeout(Some(LIMIT))?;
        let mut header = [0; 5];
        socket.read_exact(&mut header)?;
        let size = u16::from_be_bytes([header[3], header[4]]);
        socket.read_exact(&mut vec![0; size.into()])?;
        // 模拟旧服务拒绝协商时发送的致命 protocol_version 告警。
        socket.write_all(&[21, 3, 1, 0, 2, 2, 70])
    });
    let mut p = Process::start()?;
    p.invoke("tls_inspect", json!({"host":"127.0.0.1","port":port}))?;
    assert_eq!(p.read()?["params"]["level"], "warn");
    assert!(
        p.read()?["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("TLS 1.0/1.1"))
    );
    server.join().map_err(|_| "server")??;
    p.finish()
}

#[test]
fn ordered_results_and_precision() -> Result {
    let first = std::net::TcpListener::bind("127.0.0.1:0")?;
    let second = std::net::TcpListener::bind("127.0.0.1:0")?;
    let ports = [first.local_addr()?.port(), second.local_addr()?.port()];
    let mut p = Process::start()?;
    p.invoke(
        "tcp_check",
        json!({"count":1,"targets":ports.map(|port|json!({"host":"127.0.0.1","port":port}))}),
    )?;
    for _ in ports {
        assert_eq!(p.read()?["method"], "task.log");
    }
    let reply = p.read()?;
    for (i, port) in ports.iter().enumerate() {
        let row = &reply["result"]["output"]["rows"][i];
        assert_eq!(row["port"], *port);
        for v in row.as_object().ok_or("row")?.values() {
            assert!(!v.is_array() && !v.is_object());
            if let Some(x) = v.as_f64() {
                assert!((x * 1000. - (x * 1000.).round()).abs() < 1e-6);
            }
        }
    }
    p.finish()
}
