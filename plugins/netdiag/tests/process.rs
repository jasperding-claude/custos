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

type Outcome = (Vec<(String, String)>, Vec<u64>, Value);

impl Process {
    /// 返回日志（级别与内容）、进度百分比和最终响应。
    fn collect(&self) -> Result<Outcome> {
        let (mut logs, mut progress) = (vec![], vec![]);
        loop {
            let message = self.read()?;
            let params = &message["params"];
            match message["method"].as_str() {
                Some("task.log") => logs.push((
                    params["level"].as_str().unwrap_or_default().to_owned(),
                    params["message"].as_str().unwrap_or_default().to_owned(),
                )),
                Some("task.progress") => progress.extend(params["percent"].as_u64()),
                _ => return Ok((logs, progress, message)),
            }
        }
    }
}

#[test]
fn discovers_loopback() -> Result {
    let listeners = [
        std::net::TcpListener::bind("127.0.0.1:0")?,
        std::net::TcpListener::bind("127.0.0.1:0")?,
    ];
    let mut open = vec![];
    for l in &listeners {
        open.push(l.local_addr()?.port());
    }
    open.sort_unstable();
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        l.local_addr()?.port()
    };
    let mut p = Process::start()?;
    p.invoke(
        "discover",
        json!({
            "networks":["127.0.0.1"], "ports":format!("{},{closed},{}", open[1], open[0]),
            "count":2, "interval_ms":0, "rate":1000
        }),
    )?;
    let (logs, progress, reply) = p.collect()?;
    let output = &reply["result"]["output"];
    let nodes = output["nodes"]
        .as_array()
        .ok_or_else(|| reply.to_string())?;
    let host = nodes
        .iter()
        .find(|n| n["id"] == "127.0.0.1")
        .ok_or("missing host")?;
    let ports: Vec<_> = host["ports"]
        .as_array()
        .ok_or("ports")?
        .iter()
        .map(|p| p["port"].as_u64())
        .collect();
    assert_eq!(
        ports,
        open.iter().map(|p| Some(u64::from(*p))).collect::<Vec<_>>()
    );
    let edges = output["edges"].as_array().ok_or("edges")?;
    for port in &open {
        let edge = edges
            .iter()
            .find(|e| e["port"] == *port)
            .ok_or("missing edge")?;
        assert_eq!(edge["protocol"], "tcp");
        assert_eq!(edge["status"], "ok");
        assert_eq!(edge["metrics"]["loss_percent"], 0.0);
        // 每次探测都有日志：扫描一次，稳定性两次。
        let count = logs
            .iter()
            .filter(|(level, m)| level == "info" && m.starts_with(&format!("127.0.0.1:{port} ")))
            .count();
        assert_eq!(count, 3, "{logs:?}");
    }
    assert!(
        edges
            .iter()
            .any(|e| e["protocol"] == "route" && e["status"] == "ok")
    );
    assert!(
        logs.iter()
            .any(|(level, m)| level == "debug" && m.contains(&format!(":{closed} 关闭")))
    );
    assert!(
        logs.iter()
            .any(|(_, m)| m.contains("存活 1 台，开放端口 2 个"))
    );
    assert!(
        progress.is_sorted() && progress.last() == Some(&100),
        "{progress:?}"
    );
    p.finish()
}

#[test]
fn cancelled_discovery_reports_findings() -> Result {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let mut p = Process::start()?;
    // 稳定性测量的间隔很长，任务停在这一阶段等待取消。
    p.invoke(
        "discover",
        json!({"networks":["127.0.0.1"],"ports":port.to_string(),"count":20,"interval_ms":5000}),
    )?;
    loop {
        let m = p.read()?;
        if m["params"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("稳定性第 1 次"))
        {
            break;
        }
    }
    p.send(json!({"method":"action.cancel","params":{"task_id":"t"}}))?;
    let (logs, _, reply) = p.collect()?;
    assert_eq!(reply["error"]["code"], -32001);
    let last = &logs.last().ok_or("missing summary")?.1;
    assert!(
        last.contains("已取消") && last.contains(&format!("开放 127.0.0.1:{port}")),
        "{last}"
    );
    p.finish()
}

#[test]
fn rejects_unsafe_scope() -> Result {
    let mut p = Process::start()?;
    for (action, input, expected) in [
        ("discover", json!({"networks":["8.8.8.8"]}), "公网"),
        (
            "discover",
            json!({"networks":["224.0.0.1"],"allow_public":true}),
            "组播",
        ),
        ("discover", json!({"networks":["10.0.0.0/16"]}), "1024"),
        (
            "discover",
            json!({"networks":["10.0.0.0/24"],"ports":"1-65535"}),
            "65535",
        ),
        (
            "discover",
            json!({"networks":["10.0.0.1"],"ports":"0"}),
            "端口格式",
        ),
        ("discover", json!({"networks":["-h"]}), "网段格式"),
        ("discover", json!({"rate":1001}), "输入格式"),
        (
            "discover",
            json!({"networks":["10.0.0.0/22"],"concurrency":1}),
            "存活",
        ),
        ("find_networks", json!({"networks":["10.0.0.0/15"]}), "/16"),
        ("find_networks", json!({"networks":["8.8.0.0/16"]}), "公网"),
    ] {
        p.invoke(action, input)?;
        let reply = p.read()?;
        assert_eq!(reply["error"]["code"], -32602, "{reply}");
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains(expected)),
            "{reply}"
        );
    }
    p.finish()
}

#[test]
fn finds_loopback_network() -> Result {
    let mut p = Process::start()?;
    p.invoke(
        "find_networks",
        json!({"networks":["127.0.0.0/24"],"rate":1000,"timeout_ms":100}),
    )?;
    let (logs, progress, reply) = p.collect()?;
    let rows = reply["result"]["output"]["rows"]
        .as_array()
        .ok_or_else(|| reply.to_string())?;
    assert_eq!(rows.len(), 1, "{reply}");
    assert_eq!(rows[0]["network"], "127.0.0.0/24");
    assert_eq!(rows[0]["address"], "127.0.0.1");
    assert!(logs.iter().any(|(_, m)| m.contains("不代表不可达")));
    assert_eq!(progress.last(), Some(&100));
    p.finish()
}

#[test]
fn verifies_topology() -> Result {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let open = listener.local_addr()?.port();
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        l.local_addr()?.port()
    };
    let graph = json!({
        "nodes":[
            {"id":"me","label":"本机","kind":"local"},
            {"id":"svc","label":"服务","address":"127.0.0.1","x":3},
            {"id":"far","label":"远端","address":"192.0.2.9"},
            {"id":"dns","address":"custos-missing.invalid"}
        ],
        "edges":[
            {"id":"up","source":"me","target":"svc","protocol":"tcp","port":open},
            {"id":"down","source":"me","target":"svc","protocol":"tcp","port":closed},
            {"id":"other","source":"far","target":"svc","protocol":"tcp","port":open},
            {"id":"name","source":"me","target":"dns","protocol":"tcp","port":1}
        ]
    });
    let mut p = Process::start()?;
    p.invoke(
        "verify_topology",
        json!({"topology":graph,"count":2,"interval_ms":0,"timeout_ms":2000}),
    )?;
    let (logs, progress, reply) = p.collect()?;
    let output = &reply["result"]["output"];
    let edges = output["edges"]
        .as_array()
        .ok_or_else(|| reply.to_string())?;
    let states: Vec<_> = edges.iter().map(|e| e["status"].as_str()).collect();
    assert_eq!(
        states,
        [
            Some("ok"),
            Some("failed"),
            Some("unverified"),
            Some("failed")
        ]
    );
    let says = |i: usize, text: &str| {
        let message = edges[i]["message"].as_str().unwrap_or_default();
        assert!(message.contains(text), "{message}");
    };
    says(1, "主机可达但端口被拒绝");
    says(2, "源端不是本机");
    says(3, "无法解析 custos-missing.invalid");
    assert_eq!(edges[0]["metrics"]["loss_percent"], 0.0);
    assert_eq!(output["nodes"][1]["x"], 3);
    assert_eq!(
        (&output["summary"]["ok"], &output["summary"]["failed"]),
        (&json!(1), &json!(2))
    );
    // 每次探测都有日志，并标明所属连线。
    let probes = logs
        .iter()
        .filter(|(_, m)| m.starts_with(&format!("[本机 → 服务:{open}]")) && m.contains("连通"))
        .count();
    assert_eq!(probes, 2, "{logs:?}");
    assert!(
        logs.iter()
            .any(|(_, m)| m.contains("连通 1 条，不稳定 0 条，不通 2 条，未验证 1 条"))
    );
    assert!(progress.is_sorted() && progress.last() == Some(&100));

    // 输出可以直接作为下一次的输入；按时长探测时忽略次数。
    let mut again = output.clone();
    again["edges"] = json!([again["edges"][0]]);
    let start = Instant::now();
    p.invoke(
        "verify_topology",
        json!({"topology":again,"count":1,"interval_ms":100,"duration_s":1}),
    )?;
    let (logs, _, reply) = p.collect()?;
    assert_eq!(reply["result"]["output"]["summary"]["ok"], 1, "{reply}");
    assert!((900..5000).contains(&(start.elapsed().as_millis() as u64)));
    assert!(
        logs.iter()
            .filter(|(_, m)| m.contains("连通 0") || m.contains("连通 1"))
            .count()
            >= 5
    );

    for (input, expected) in [
        (
            json!({"topology":{"nodes":[],"edges":[{"id":"a","source":"b","target":"c"}]}}),
            "不存在",
        ),
        (
            json!({"topology":again,"count":100,"timeout_ms":60000}),
            "超过 600 秒",
        ),
        (
            json!({"topology":again,"duration_s":5,"interval_ms":1}),
            "100 毫秒",
        ),
    ] {
        p.invoke("verify_topology", input)?;
        let reply = p.read()?;
        assert!(
            reply["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains(expected)),
            "{reply}"
        );
    }
    p.finish()
}

/// 启动监听，返回配对码。端口由系统分配。
fn listening(p: &mut Process, input: Value) -> Result<(u16, String)> {
    p.invoke("bandwidth_listen", input)?;
    loop {
        let message = p.read()?;
        let text = message["params"]["message"].as_str().unwrap_or_default();
        if message["method"] == "task.progress"
            && let Some(rest) = text.strip_prefix("配对码 ")
        {
            let (code, port) = rest.split_once("，端口 ").ok_or("format")?;
            return Ok((port.parse()?, code.into()));
        }
        assert!(message["method"].is_string(), "{message}");
        // 配对码不得写入日志。
        assert!(!text.contains("配对码"), "{text}");
    }
}

fn closed(port: u16) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn measures_bandwidth_on_loopback() -> Result {
    let (mut server, mut client) = (Process::start()?, Process::start()?);
    let (port, code) = listening(&mut server, json!({"port":0,"wait_s":60}))?;
    client.invoke(
        "bandwidth_test",
        json!({
            "host":"127.0.0.1","port":port,"code":code.to_lowercase(),
            "seconds":3,"streams":2,"limit_mbps":50,"up_mbps":100
        }),
    )?;
    let (logs, progress, reply) = client.collect()?;
    let output = &reply["result"]["output"];
    let rows = output["rows"].as_array().ok_or_else(|| reply.to_string())?;
    assert_eq!(rows.len(), 2);
    for row in rows {
        let rate = row["available"].as_f64().ok_or("rate")?;
        assert!((42.5..57.5).contains(&rate), "{reply}");
        // Windows 不统计回环网卡的流量。
        for key in ["used", "peer_used"] {
            assert_eq!(row[key].is_number(), !cfg!(windows), "{row}");
        }
    }
    assert_eq!(
        (&rows[0]["total"], &rows[0]["source"]),
        (&json!(100.0), &json!("用户填写"))
    );
    assert!(
        rows[1]["source"]
            .as_str()
            .is_some_and(|s| s.contains("估算"))
    );
    assert!(output["notes"].as_array().is_some_and(|n| n.len() == 3));
    for direction in ["上行", "下行"] {
        let count = logs
            .iter()
            .filter(|(_, m)| m.starts_with(&format!("{direction}第 ")))
            .count();
        assert_eq!(count, 3, "{logs:?}");
    }
    assert!(!logs.iter().any(|(_, m)| m.contains(&code)));
    assert!(progress.is_sorted() && progress.last() == Some(&100));

    let (logs, _, reply) = server.collect()?;
    assert!(reply["result"]["output"]["items"].is_array(), "{reply}");
    assert!(
        !logs
            .iter()
            .any(|(_, m)| m.contains(&code) || m.contains(&code.replace('-', "")))
    );
    // 配对码一次有效，完成后端口关闭。
    assert!(closed(port));
    client.finish()?;
    server.finish()
}

#[test]
fn bandwidth_pairing_failures() -> Result {
    let (mut server, mut client) = (Process::start()?, Process::start()?);
    let (port, code) = listening(&mut server, json!({"port":0,"wait_s":60}))?;
    // 只连接不配对的一方只能收到一行随机数，也不计入失败次数。
    for _ in 0..8 {
        use std::io::Read;
        let mut socket = std::net::TcpStream::connect(("127.0.0.1", port))?;
        socket.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
        let mut received = vec![];
        socket.set_read_timeout(Some(LIMIT))?;
        let _ = socket.read_to_end(&mut received);
        assert!(received.len() < 200, "{}", received.len());
    }
    let wrong = if code == "AAAA-AAAA" {
        "BBBB-BBBB"
    } else {
        "AAAA-AAAA"
    };
    for i in 0..5 {
        client.invoke(
            "bandwidth_test",
            json!({"host":"127.0.0.1","port":port,"code":wrong,"seconds":3}),
        )?;
        let (_, _, reply) = client.collect()?;
        let message = reply["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("配对码不正确"), "{i}: {reply}");
    }
    let (_, _, reply) = server.collect()?;
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("5 次")),
        "{reply}"
    );
    assert!(closed(port));

    // 无人连接时自动关闭。
    let (port, _) = listening(&mut server, json!({"port":0,"wait_s":1}))?;
    let (_, _, reply) = server.collect()?;
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("超时")),
        "{reply}"
    );
    assert!(closed(port));

    // 取消后立即释放端口。
    let (port, _) = listening(&mut server, json!({"port":0}))?;
    server.send(json!({"method":"action.cancel","params":{"task_id":"t"}}))?;
    assert_eq!(server.collect()?.2["error"]["code"], -32001);
    assert!(closed(port));
    client.finish()?;
    server.finish()
}

#[test]
fn bandwidth_peer_disconnects() -> Result {
    let (mut server, mut client) = (Process::start()?, Process::start()?);
    let (port, code) = listening(&mut server, json!({"port":0,"wait_s":60}))?;
    let start = json!({"host":"127.0.0.1","port":port,"code":code,"seconds":30,"limit_mbps":10});
    client.invoke("bandwidth_test", start.clone())?;
    loop {
        let m = client.read()?;
        if m["params"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("上行第 1 秒"))
        {
            break;
        }
    }
    // 测试进行中，同一配对码不能再次使用。
    let mut other = Process::start()?;
    other.invoke("bandwidth_test", start)?;
    let (_, _, reply) = other.collect()?;
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("正在进行其他测试")),
        "{reply}"
    );
    other.finish()?;
    drop(client);
    let (_, _, reply) = server.collect()?;
    assert!(
        reply["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("断开")),
        "{reply}"
    );
    assert!(closed(port));
    server.finish()
}
