mod common;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
    time::{sleep, timeout},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const BIN: &str = env!("CARGO_BIN_EXE_custosd");
type Stream = BufReader<TcpStream>;
struct Server {
    child: Child,
    port: u16,
    token: String,
}

fn daemon(data: &Path) -> Command {
    let mut command = Command::new(BIN);
    command
        .arg("--data-dir")
        .arg(data)
        .args(["--port", "0", "--key-store", "file"])
        .kill_on_drop(true);
    command
}
fn launch(data: &Path) -> Result<Child> {
    Ok(daemon(data).spawn()?)
}
impl Server {
    async fn start(data: &Path) -> Result<Self> {
        Self::wait_ready(data, launch(data)?).await
    }
    async fn wait_ready(data: &Path, mut child: Child) -> Result<Self> {
        loop {
            if child.try_wait()?.is_some() {
                return Err("daemon exited during startup".into());
            }
            if let Ok(bytes) = tokio::fs::read(data.join("runtime.json")).await {
                let v: Value = serde_json::from_slice(&bytes)?;
                if Some(v["pid"].as_u64().ok_or("missing pid")?) == child.id().map(u64::from) {
                    let port = v["port"].as_u64().ok_or("missing port")?.try_into()?;
                    assert_ne!(port, 0);
                    let token = tokio::fs::read_to_string(data.join("token")).await?;
                    return Ok(Self { child, port, token });
                }
            }
            sleep(Duration::from_millis(10)).await;
        }
    }

    async fn open(
        &self,
        path: &str,
        body: Option<Value>,
        after: Option<i64>,
        status: u16,
    ) -> Result<Stream> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await?;
        let method = if body.is_some() { "POST" } else { "GET" };
        let data = body.map(|b| b.to_string()).unwrap_or_default();
        let resume = after
            .map(|i| format!("Last-Event-ID: {i}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "{method} /api/{path} HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n{resume}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            self.port,
            self.token,
            data.len()
        );
        stream.write_all(req.as_bytes()).await?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        assert_eq!(
            line.split_whitespace().nth(1),
            Some(status.to_string().as_str())
        );
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 {
                return Err("unexpected EOF".into());
            }
            if line == "\r\n" {
                return Ok(reader);
            }
        }
    }
    async fn call(&self, path: &str, body: Option<Value>, status: u16) -> Result<Value> {
        let mut bytes = Vec::new();
        self.open(path, body, None, status)
            .await?
            .read_to_end(&mut bytes)
            .await?;
        Ok(if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        })
    }
}

async fn event(stream: &mut Stream) -> Result<Value> {
    let mut id = None;
    let mut kind = String::new();
    let mut data = Value::Null;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Err("SSE ended early".into());
        }
        if let Some(s) = line.strip_prefix("id:") {
            id = Some(s.trim().parse::<i64>()?)
        }
        if let Some(s) = line.strip_prefix("event:") {
            kind = s.trim().to_owned()
        }
        if let Some(s) = line.strip_prefix("data:") {
            data = serde_json::from_str(s)?
        }
        if line.trim().is_empty() && id.is_some() {
            assert_eq!(data["id"].as_i64(), id);
            assert_eq!(data["kind"], kind);
            return Ok(data);
        }
    }
}

#[tokio::test]
async fn singleton_and_restart() -> Result {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("new");
    let runtime = data.join("runtime.json");
    timeout(Duration::from_secs(30), async {
        let mut first = Server::start(&data).await?;
        let bytes = tokio::fs::read(&runtime).await?;
        assert!(!launch(&data)?.wait().await?.success());
        assert_eq!(tokio::fs::read(&runtime).await?, bytes);
        first.call("info", None, 200).await?;
        first.child.kill().await?;
        assert!(runtime.exists());
        let mut second = Server::start(&data).await?;
        assert!(second.token == first.token);
        #[cfg(unix)]
        {
            let status = Command::new("kill")
                .arg("-TERM")
                .arg(second.child.id().ok_or("missing pid")?.to_string())
                .status()
                .await?;
            assert!(status.success());
        }
        #[cfg(windows)]
        second.call("shutdown", Some(Value::Null), 202).await?;
        assert!(second.child.wait().await?.success());
        assert!(!runtime.exists());
        assert!(data.join("custosd.lock").exists());
        Result::Ok(())
    })
    .await?
}
fn build_echo() -> Result<PathBuf> {
    let out = std::process::Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "-p",
            "custos-echo",
            "--message-format=json",
        ])
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for line in out.stdout.split(|b| *b == b'\n') {
        if let Ok(v) = serde_json::from_slice::<Value>(line)
            && v["target"]["name"] == "custos-echo"
            && let Some(path) = v["executable"].as_str()
        {
            return Ok(path.into());
        }
    }
    Err("echo binary missing".into())
}

#[tokio::test]
async fn reconnect_and_shutdown() -> Result {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path();
    let exe = common::install(&data.join("plugins"), &build_echo()?)?;
    #[cfg(windows)]
    drop(exe);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::rename(&exe, exe.with_file_name("real"))?;
        fs::write(
            &exe,
            "#!/bin/sh\necho $$ > \"$0.pid\"\nexec \"$(dirname \"$0\")/real\"\n",
        )?;
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700))?;
    }
    timeout(Duration::from_secs(30), async {
        let mut server = Server::start(data).await?;
        let mut stream = server.open("events", None, None, 200).await?;
        let count = |ms: u32| {
            Some(json!({
                "plugin": "custos.echo", "action": "count",
                "input": {"count": 8, "interval_ms": ms}
            }))
        };
        server.call("tasks", count(25), 201).await?;
        let mut seen = Vec::new();
        loop {
            let v = event(&mut stream).await?;
            let progress = v["kind"] == "progress";
            seen.push(v);
            if progress {
                break;
            }
        }
        drop(stream);
        let cursor = seen
            .last()
            .and_then(|v| v["id"].as_i64())
            .ok_or("no cursor")?;
        let mut stream = server.open("events", None, Some(cursor), 200).await?;
        loop {
            let v = event(&mut stream).await?;
            let done = v["payload"]["state"] == "succeeded";
            seen.push(v);
            if done {
                break;
            }
        }
        assert_eq!(seen.len(), 12);
        assert_eq!(
            server.call("tasks/1/events", None, 200).await?["items"],
            json!(seen)
        );
        assert_eq!(
            server.call("tasks/1", None, 200).await?["result"]["text"],
            "8"
        );
        server.call("tasks", count(5000), 201).await?;
        while event(&mut stream).await?["kind"] != "progress" {}
        server
            .call("tasks/2/cancel", Some(Value::Null), 202)
            .await?;
        while event(&mut stream).await?["payload"]["state"] != "cancelled" {}
        server.call("tasks", count(5000), 201).await?;
        while event(&mut stream).await?["kind"] != "progress" {}
        #[cfg(unix)]
        let pid = tokio::fs::read_to_string(exe.with_extension("pid")).await?;
        server.call("shutdown", Some(Value::Null), 202).await?;
        assert!(server.child.wait().await?.success());
        assert_eq!(stream.read_to_end(&mut Vec::new()).await?, 0);
        assert!(!data.join("runtime.json").exists());
        #[cfg(unix)]
        assert!(
            !Command::new("kill")
                .args(["-0", pid.trim()])
                .output()
                .await?
                .status
                .success()
        );
        Result::Ok(())
    })
    .await?
}

#[cfg(unix)]
async fn signal(kind: &str, pid: &str) -> Result {
    let status = Command::new("kill").args([kind, pid]).status().await?;
    assert!(status.success());
    Ok(())
}

#[cfg(unix)]
async fn interrupted_shutdown(over_http: bool) -> Result {
    let tmp = tempfile::tempdir()?;
    let mut server = Server::start(tmp.path()).await?;
    let pid = server.child.id().ok_or("missing pid")?.to_string();
    let mut events = server.open("events", None, None, 200).await?;
    let mut pending = BufReader::new(TcpStream::connect(("127.0.0.1", server.port)).await?);
    let headers = format!(
        "POST /api/tasks HTTP/1.1\r\nHost: localhost:{}\r\nAuthorization: Bearer {}\r\nExpect: 100-continue\r\nContent-Length: 100\r\n\r\n",
        server.port, server.token
    );
    pending.write_all(headers.as_bytes()).await?;
    let mut line = String::new();
    pending.read_line(&mut line).await?;
    assert!(line.contains("100 Continue"));
    if over_http {
        server.call("shutdown", Some(json!({})), 202).await?;
    } else {
        signal("-INT", &pid).await?;
    }
    assert_eq!(events.read_to_end(&mut Vec::new()).await?, 0);
    signal("-TERM", &pid).await?;
    assert_eq!(server.child.wait().await?.code(), Some(1));
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn signal_during_shutdown_forces_exit() -> Result {
    timeout(Duration::from_secs(30), interrupted_shutdown(false)).await??;
    timeout(Duration::from_secs(30), interrupted_shutdown(true)).await?
}

#[tokio::test]
async fn unpublishable_address_stops_the_daemon() -> Result {
    let tmp = tempfile::tempdir()?;
    fs::create_dir_all(tmp.path().join("runtime.json/occupied"))?;
    let mut child = launch(tmp.path())?;
    let status = timeout(Duration::from_secs(30), child.wait()).await??;
    assert_eq!(status.code(), Some(1));
    assert!(tmp.path().join("runtime.json/occupied").is_dir());
    Ok(())
}

#[path = "common/connections.rs"]
mod connections;
