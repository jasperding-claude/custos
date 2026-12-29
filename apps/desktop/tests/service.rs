//! 用真实的 custosd 验证服务管理与转发。
use custos_desktop::service::{Failure, Service};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

type Test<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn fail(e: Failure) -> Box<dyn std::error::Error + Send + Sync> {
    format!("{e:?}").into()
}

fn build(package: &str) -> Test<PathBuf> {
    let out = std::process::Command::new(env!("CARGO"))
        .args(["build", "--locked", "-p", package, "--message-format=json"])
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
        .split(|b| *b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find(|v| v["target"]["name"] == package && v["executable"].is_string())
        .and_then(|v| v["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| format!("{package} binary missing").into())
}

struct Lab {
    root: tempfile::TempDir,
}

impl Lab {
    /// 准备与 App 内相同的目录结构，以 echo 作为随包插件。
    fn new() -> Test<Self> {
        let root = tempfile::tempdir()?;
        let runtime = root.path().join("runtime");
        let plugin = runtime.join("plugins/custos.echo/0.1.0");
        fs::create_dir_all(plugin.join("bin"))?;
        fs::create_dir_all(plugin.join("schemas"))?;
        let suffix = std::env::consts::EXE_SUFFIX;
        fs::copy(build("custosd")?, runtime.join(format!("custosd{suffix}")))?;
        fs::copy(
            build("custos-echo")?,
            plugin.join(format!("bin/custos-echo{suffix}")),
        )?;
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins/echo");
        fs::copy(source.join("plugin.toml"), plugin.join("plugin.toml"))?;
        for file in fs::read_dir(source.join("schemas"))? {
            let file = file?;
            fs::copy(file.path(), plugin.join("schemas").join(file.file_name()))?;
        }
        Ok(Self { root })
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn service(&self) -> Test<Service> {
        Service::new(
            self.data(),
            self.root.path().join("runtime"),
            Duration::from_secs(60),
        )
        .map_err(fail)
    }

    fn pid(&self) -> Test<u64> {
        let v: Value = serde_json::from_slice(&fs::read(self.data().join("runtime.json"))?)?;
        Ok(v["pid"].as_u64().ok_or("pid")?)
    }
}

impl Drop for Lab {
    // 服务脱离测试进程运行，断言失败时也要清理。
    fn drop(&mut self) {
        if let Ok(pid) = self.pid() {
            let pid = pid.to_string();
            let _ = if cfg!(windows) {
                std::process::Command::new("taskkill")
                    .args(["/F", "/PID", &pid])
                    .status()
            } else {
                std::process::Command::new("kill")
                    .args(["-9", &pid])
                    .status()
            };
        }
    }
}

async fn count(service: &Service, interval: u32) -> Test<i64> {
    let body = json!({
        "plugin":"custos.echo","action":"count","input":{"count":3,"interval_ms":interval}
    });
    let reply = service
        .request("POST", "tasks", Some(body.to_string()))
        .await
        .map_err(fail)?;
    assert_eq!(reply.status, 201, "{}", reply.body);
    let task: Value = serde_json::from_str(&reply.body)?;
    Ok(task["id"].as_i64().ok_or("id")?)
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle() -> Test {
    let lab = tokio::task::spawn_blocking(Lab::new).await??;
    let (first, second) = (lab.service()?, lab.service()?);
    assert!(!first.status().await.running);
    assert!(matches!(first.request("GET", "plugins", None).await, Err(e) if e.code == "offline"));

    // 两个 App 同时启动，最终使用同一个服务。
    let (a, b) = tokio::join!(first.start(), second.start());
    let (a, b) = (a.map_err(fail)?, b.map_err(fail)?);
    assert!(a.running && a == b);
    let pid = lab.pid()?;
    first.start().await.map_err(fail)?;
    assert_eq!(lab.pid()?, pid);

    let token = fs::read_to_string(lab.data().join("token"))?;
    let plugins = first.request("GET", "plugins", None).await.map_err(fail)?;
    assert!(plugins.body.contains("custos.echo"));
    assert!(!format!("{plugins:?}{a:?}").contains(&token));
    for (method, path) in [
        ("POST", "shutdown"),
        ("GET", "../api/info"),
        ("DELETE", "tasks/1"),
        ("GET", "http://example.com"),
    ] {
        let result = first.request(method, path, None).await;
        assert!(
            matches!(result, Err(e) if e.code == "invalid_request"),
            "{path}"
        );
    }
    let missing = first.request("GET", "tasks/99", None).await.map_err(fail)?;
    assert_eq!(missing.status, 404);

    // 事件流可续传；编号超前时保留服务端的 409。
    let id = count(&first, 0).await?;
    let (status, mut stream) = first.events(Some("0")).await.map_err(fail)?;
    assert_eq!(status, 200);
    let mut text = String::new();
    while !text.contains("succeeded") {
        let chunk = tokio::time::timeout(Duration::from_secs(20), stream.next()).await?;
        text.push_str(&String::from_utf8(chunk.ok_or("stream ended")?)?);
    }
    assert!(text.contains(&format!("\"task_id\":{id}")));
    drop(stream);
    assert_eq!(first.events(Some("999999")).await.map_err(fail)?.0, 409);
    assert!(first.events(Some("1\r\nX: y")).await.is_err());

    // 有任务运行时须确认，取消后服务不受影响。
    count(&first, 60000).await?;
    assert_eq!(first.active().await.map_err(fail)?, 1);
    assert!(matches!(first.stop(false).await, Err(e) if e.code == "active_tasks"));
    assert!(matches!(first.restart(false).await, Err(e) if e.code == "active_tasks"));
    assert_eq!(lab.pid()?, pid);
    assert!(first.restart(true).await.map_err(fail)?.running);
    assert_ne!(lab.pid()?, pid);

    // 服务换了端口，另一个 App 的旧地址失效后能重新发现。
    let _ = second.request("GET", "plugins", None).await;
    let again = second.request("GET", "plugins", None).await.map_err(fail)?;
    assert_eq!(again.status, 200);

    let status = first.stop(false).await.map_err(fail)?;
    assert!(!status.running && status.version.is_none());
    assert!(!lab.data().join("runtime.json").exists());
    assert!(matches!(first.request("GET", "plugins", None).await, Err(e) if e.code == "offline"));
    // 重复停止无害。
    assert!(!first.stop(false).await.map_err(fail)?.running);
    Ok(())
}

/// 端口被其他程序占用时，不得把令牌发给它。
#[tokio::test(flavor = "multi_thread")]
async fn stale_runtime_file() -> Test {
    let lab = tokio::task::spawn_blocking(Lab::new).await??;
    custos_platform::private_dir(&lab.data())?;
    let token = "a".repeat(64);
    let mut file = custos_platform::private_log(&lab.data().join("token"))?;
    file.write_all(token.as_bytes())?;
    drop(file);
    let stranger = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = stranger.local_addr()?.port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for socket in stranger.incoming().flatten() {
            let mut socket = socket;
            let mut buffer = [0; 4096];
            let n = socket.read(&mut buffer).unwrap_or(0);
            if let Ok(mut all) = record.lock() {
                all.push_str(&String::from_utf8_lossy(&buffer[..n]));
            }
            let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        }
    });
    let stale = json!({"port":port,"pid":0});
    fs::write(lab.data().join("runtime.json"), stale.to_string())?;
    let service = lab.service()?;
    assert!(!service.status().await.running);
    assert!(service.start().await.map_err(fail)?.running);
    let seen = seen.lock().map_err(|_| "poisoned")?.to_lowercase();
    assert!(seen.contains("/api/health"));
    assert!(!seen.contains("authorization") && !seen.contains(&token));
    service.stop(true).await.map_err(fail)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn start_failures() -> Test {
    let root = tempfile::tempdir()?;
    let runtime = root.path().join("runtime");
    let data = root.path().join("data");
    fs::create_dir_all(runtime.join("plugins"))?;
    let service = |limit| {
        Service::new(data.clone(), runtime.clone(), Duration::from_secs(limit)).map_err(fail)
    };
    let Err(e) = service(5)?.start().await else {
        return Err("started without a binary".into());
    };
    assert_eq!(e.code, "start_failed");
    assert!(e.log.is_some_and(|l| l.ends_with("custosd.log")));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let program = runtime.join("custosd");
        let write = |script: &str| -> Test {
            // 每次换新文件，避免覆盖仍在执行的脚本。
            let _ = fs::remove_file(&program);
            fs::write(&program, script)?;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755))?;
            Ok(())
        };
        write("#!/bin/sh\necho broken >&2\nexit 3\n")?;
        let start = Instant::now();
        let result = service(60)?.start().await;
        assert!(matches!(result, Err(e) if e.message.contains("立即退出")));
        assert!(start.elapsed() < Duration::from_secs(30));
        assert_eq!(fs::read_to_string(data.join("custosd.log"))?, "broken\n");
        write("#!/bin/sh\nexec sleep 5\n")?;
        let result = service(1)?.start().await;
        assert!(matches!(result, Err(e) if e.message.contains("超时")));
    }
    Ok(())
}
