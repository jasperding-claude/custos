//! 发现、启动和停止 custosd，并转发对其接口的访问。令牌只存在于本模块。
mod download;
use crate::install;
use futures_util::{Stream, StreamExt};
use reqwest::{Client, Method, header::AUTHORIZATION};
use serde::Serialize;
use serde_json::Value;
use std::{
    ffi::OsStr,
    fs, io,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// 面向用户的错误。`log` 为可供查看的日志路径。
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log: Option<String>,
}

fn failure(code: &'static str, message: impl Into<String>) -> Failure {
    Failure {
        code,
        message: message.into(),
        log: None,
    }
}

pub type Result<T> = std::result::Result<T, Failure>;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Status {
    pub running: bool,
    /// 正在运行的服务版本。
    pub version: Option<String>,
    /// 随 App 分发的版本，与上者不同时应提示重启服务。
    pub expected: &'static str,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

#[derive(Clone)]
struct Endpoint {
    port: u16,
    token: String,
    version: String,
}

pub struct Service {
    data: PathBuf,
    /// 随 App 分发的 custosd 和插件所在目录。
    runtime: PathBuf,
    client: Client,
    endpoint: Mutex<Option<Endpoint>>,
    // 启动与停止互斥，避免界面重复点击造成交错。
    lifecycle: tokio::sync::Mutex<()>,
    timeout: Duration,
}

impl Service {
    pub fn new(data: PathBuf, runtime: PathBuf, timeout: Duration) -> Result<Self> {
        let client = Client::builder()
            // 多个面板并发加载后只保留一条空闲连接，另有一条活动的事件流。
            .pool_max_idle_per_host(1)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| failure("internal", "无法初始化本机连接"))?;
        Ok(Self {
            data,
            runtime,
            client,
            endpoint: Mutex::new(None),
            lifecycle: tokio::sync::Mutex::new(()),
            timeout,
        })
    }

    fn cached(&self) -> Option<Endpoint> {
        self.endpoint
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn cache(&self, endpoint: Option<Endpoint>) {
        *self.endpoint.lock().unwrap_or_else(|e| e.into_inner()) = endpoint;
    }

    /// 读取 runtime.json 并确认服务有效。文件可能是异常退出后残留的，
    /// 端口也可能已被其他程序占用，因此必须通过健康检查和鉴权。
    async fn discover(&self) -> Option<Endpoint> {
        let bytes = fs::read(self.data.join("runtime.json")).ok()?;
        let runtime: Value = serde_json::from_slice(&bytes).ok()?;
        let port = u16::try_from(runtime["port"].as_u64()?).ok()?;
        // 先确认对方是 custosd，再出示令牌，避免把令牌交给占用该端口的其他程序。
        let health = self
            .client
            .get(url(port, "health"))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .ok()?;
        let health: Value = serde_json::from_slice(&health.bytes().await.ok()?).ok()?;
        if health != serde_json::json!({"status":"ok"}) {
            return None;
        }
        let token = custos_platform::read_token(&self.data.join("token")).ok()?;
        let token = String::from_utf8(token).ok()?;
        let info = self
            .client
            .get(url(port, "info"))
            .header(AUTHORIZATION, bearer(&token))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .ok()?;
        if !info.status().is_success() {
            return None;
        }
        let info: Value = serde_json::from_slice(&info.bytes().await.ok()?).ok()?;
        Some(Endpoint {
            port,
            token,
            version: info["version"].as_str()?.to_owned(),
        })
    }

    async fn refresh(&self) -> Option<Endpoint> {
        let found = self.discover().await;
        self.cache(found.clone());
        found
    }

    pub async fn status(&self) -> Status {
        let version = self.refresh().await.map(|e| e.version);
        Status {
            running: version.is_some(),
            version,
            expected: VERSION,
        }
    }

    /// 复用正在运行的服务，没有时安装随包插件并启动。
    pub async fn start(&self) -> Result<Status> {
        let _guard = self.lifecycle.lock().await;
        self.launch().await?;
        Ok(self.status().await)
    }

    async fn launch(&self) -> Result<()> {
        if self.refresh().await.is_some() {
            return Ok(());
        }
        let log = self.data.join("custosd.log");
        let fail = |message: String| Failure {
            code: "start_failed",
            message,
            log: Some(log.to_string_lossy().into_owned()),
        };
        // 两个 App 可能同时启动。安装插件、启动服务直到就绪的全过程由文件锁保护，
        // 后来者等前者完成后直接复用。进程退出时系统自动释放锁。
        let data = self.data.clone();
        let _lock = tokio::task::spawn_blocking(move || -> io::Result<_> {
            custos_platform::private_dir(&data)?;
            let lock = fs::File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(data.join("desktop.lock"))?;
            lock.lock()?;
            Ok(lock)
        })
        .await
        .map_err(|_| fail("启动服务时发生内部错误".into()))?
        .map_err(|e| fail(format!("无法使用数据目录：{e}")))?;
        if self.refresh().await.is_some() {
            return Ok(());
        }
        let (data, runtime, path) = (self.data.clone(), self.runtime.clone(), log.clone());
        let child = tokio::task::spawn_blocking(move || -> io::Result<_> {
            install::plugins(&runtime.join("plugins"), &data)?;
            let program = runtime.join(format!("custosd{}", std::env::consts::EXE_SUFFIX));
            let mut args: Vec<&OsStr> = vec![
                "--data-dir".as_ref(),
                data.as_ref(),
                "--port".as_ref(),
                "0".as_ref(),
            ];
            if std::env::var_os("CUSTOS_KEY_STORE").as_deref() == Some(OsStr::new("file")) {
                args.extend([OsStr::new("--key-store"), OsStr::new("file")]);
            }
            custos_platform::spawn_detached(&program, &args, custos_platform::private_log(&path)?)
        })
        .await
        .map_err(|_| fail("启动服务时发生内部错误".into()))?;
        let mut child = child
            .map_err(|e| fail(format!("无法启动服务：{e}。请检查数据目录的权限和磁盘空间")))?;

        let deadline = Instant::now() + self.timeout;
        let mut exited = None;
        loop {
            if self.refresh().await.is_some() {
                break;
            }
            if exited.is_none() && !matches!(child.try_wait(), Ok(None)) {
                // 可能有人从命令行启动了服务，本次因单实例锁退出，稍候再查。
                exited = Some(Instant::now());
            }
            if exited.is_some_and(|at| at.elapsed() > Duration::from_secs(3)) {
                return Err(fail("服务启动后立即退出，请查看日志".into()));
            }
            if Instant::now() >= deadline {
                // 仍可能稍后就绪，保留进程，由用户重试时复用。
                return Err(fail("服务启动超时，请重试或查看日志".into()));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // 回收子进程，避免 App 运行期间留下僵尸进程。App 退出不影响服务。
        std::thread::spawn(move || child.wait());
        Ok(())
    }

    /// 正在运行和排队的任务数，最多统计最近 1000 个任务。
    pub async fn active(&self) -> Result<usize> {
        let mut count = 0;
        let mut path = "tasks?limit=100".to_string();
        for _ in 0..10 {
            let response = self.request("GET", &path, None).await?;
            let page: Value = serde_json::from_str(&response.body)
                .ok()
                .filter(|_| response.status == 200)
                .ok_or_else(|| failure("unavailable", "无法查询正在运行的任务"))?;
            count += page["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| t["state"] == "running" || t["state"] == "queued")
                .count();
            let Some(next) = page["next"].as_i64() else {
                break;
            };
            path = format!("tasks?limit=100&before={next}");
        }
        Ok(count)
    }

    /// 有未完成的任务且未经确认时拒绝，错误码为 `active_tasks`。
    pub async fn stop(&self, confirmed: bool) -> Result<Status> {
        let _guard = self.lifecycle.lock().await;
        self.halt(confirmed).await?;
        Ok(self.status().await)
    }

    pub async fn restart(&self, confirmed: bool) -> Result<Status> {
        let _guard = self.lifecycle.lock().await;
        self.halt(confirmed).await?;
        self.launch().await?;
        Ok(self.status().await)
    }

    async fn halt(&self, confirmed: bool) -> Result<()> {
        let Some(endpoint) = self.refresh().await else {
            return Ok(());
        };
        if !confirmed {
            let count = self.active().await?;
            if count > 0 {
                return Err(failure(
                    "active_tasks",
                    format!(
                        "还有 {count} 个任务未完成。停止服务会中断正在运行的任务，排队的任务会在下次启动后继续"
                    ),
                ));
            }
        }
        self.send(&endpoint, Method::POST, "shutdown", None)
            .await
            .map_err(|_| failure("stop_failed", "无法连接服务，停止失败"))?;
        // 服务清理完成后删除 runtime.json，随后释放单实例锁。
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.data.join("runtime.json").exists() || self.reachable(endpoint.port).await {
            if Instant::now() >= deadline {
                return Err(failure("stop_failed", "服务未能在 20 秒内停止，请稍后再试"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.cache(None);
        Ok(())
    }

    async fn reachable(&self, port: u16) -> bool {
        self.client
            .get(url(port, "health"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .is_ok()
    }

    async fn send(
        &self,
        endpoint: &Endpoint,
        method: Method,
        path: &str,
        body: Option<String>,
    ) -> reqwest::Result<reqwest::Response> {
        let mut request = self
            .client
            .request(method, url(endpoint.port, path))
            .header(AUTHORIZATION, bearer(&endpoint.token));
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        request.send().await
    }

    fn offline() -> Failure {
        failure("offline", "服务未运行或无法连接")
    }

    /// 可用的服务地址。端口在服务重启后会变化，连接失败时需要重新发现。
    async fn endpoint(&self) -> Result<Endpoint> {
        match self.cached() {
            Some(endpoint) => Ok(endpoint),
            None => self.refresh().await.ok_or_else(Self::offline),
        }
    }

    /// 转发一次接口请求。只转发，不会启动服务。
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<String>,
    ) -> Result<Response> {
        let method = match method {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "PUT" => Method::PUT,
            // 目前只有修改备份的备注与锁定使用。
            "PATCH" if path.starts_with("backups/") => Method::PATCH,
            "DELETE" => Method::DELETE,
            _ => return Err(failure("invalid_request", "不支持的请求方法")),
        };
        check(path)?;
        let endpoint = self.endpoint().await?;
        let response = match self.send(&endpoint, method, path, body).await {
            Ok(response) => response,
            // 请求可能已被执行，因此不自动重发，只丢弃失效的地址。
            Err(_) => {
                self.cache(None);
                return Err(Self::offline());
            }
        };
        Ok(Response {
            status: response.status().as_u16(),
            body: response.text().await.map_err(|_| Self::offline())?,
        })
    }

    /// 打开事件流，返回状态码和字节流。丢弃返回值即断开连接。
    pub async fn events(
        &self,
        last: Option<&str>,
    ) -> Result<(u16, impl Stream<Item = Vec<u8>> + Send + Unpin + use<>)> {
        if last.is_some_and(|id| id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit())) {
            return Err(failure("invalid_request", "事件编号无效"));
        }
        let endpoint = self.endpoint().await?;
        let mut request = self
            .client
            .get(url(endpoint.port, "events"))
            .header(AUTHORIZATION, bearer(&endpoint.token));
        if let Some(id) = last {
            request = request.header("Last-Event-ID", id);
        }
        let response = request.send().await.map_err(|_| {
            self.cache(None);
            Self::offline()
        })?;
        let status = response.status().as_u16();
        let stream = response
            .bytes_stream()
            .take_while(|chunk| std::future::ready(chunk.is_ok()))
            .filter_map(|chunk| std::future::ready(chunk.ok().map(|b| b.to_vec())));
        Ok((status, Box::pin(stream)))
    }
}

fn url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}/api/{path}")
}

fn bearer(token: &str) -> reqwest::header::HeaderValue {
    let mut value = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .unwrap_or(reqwest::header::HeaderValue::from_static(""));
    // 避免出现在 Debug 输出中。
    value.set_sensitive(true);
    value
}

/// 只接受由字母、数字和少量符号组成的相对路径，从根本上排除 `..`、编码绕过、
/// 反斜杠、绝对地址和控制字符。停止服务与事件流有专门的入口，不能经此访问。
fn check(path: &str) -> Result<()> {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let plain = |s: &str, extra: &[u8]| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || extra.contains(&b))
    };
    // 通用转发会把响应全部读入内存，备份下载须等专用流式通道。
    if matches!(
        route.split('/').collect::<Vec<_>>().as_slice(),
        ["backups", _, "files", _]
    ) {
        return Err(failure("invalid_request", "不允许的接口路径"));
    }
    let first = route.split('/').next().unwrap_or_default();
    // 插件和视图编号允许内部的点，但绝不允许点路径段。
    let valid = |id: &str| {
        id.starts_with(|c: char| c.is_ascii_lowercase()) && !id.ends_with('.') && plain(id, b".")
    };
    if let ["views", plugin, view] = route.split('/').collect::<Vec<_>>().as_slice()
        && valid(plugin)
        && valid(view)
        && query.is_empty()
    {
        return Ok(());
    }
    if route
        .split('/')
        .all(|part| !part.is_empty() && plain(part, b""))
        && plain(query, b"=&.")
        && !["shutdown", "events"].contains(&first)
    {
        Ok(())
    } else {
        Err(failure("invalid_request", "不允许的接口路径"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        for ok in [
            "plugins",
            "tasks?limit=100&before=3",
            "views/custos.test/list.v1",
            "tasks/12/cancel",
            "connections/42/rotate",
            "connections/42/resolve",
            "connections/42/test?use=current",
            "connections/42/test?use=staged",
            "tasks/1/events?after=0&limit=1",
            "audit?event=task.created&connection_id=1",
        ] {
            assert!(check(ok).is_ok(), "{ok}");
        }
        for bad in [
            "backups/1/files/0",
            "backups/2/files/1?x=1",
            "",
            "/plugins",
            "views/../shutdown",
            "views/a/.",
            "../health",
            "tasks/../shutdown",
            "tasks/%2e%2e/shutdown",
            "tasks\\..\\shutdown",
            "tasks//1",
            "http://evil/",
            "//evil/x",
            "plugins\r\nX: y",
            "plugins#x",
            "plugins@evil",
            "shutdown",
            "shutdown?x=1",
            "shutdown/",
            "events",
            "tasks?a=/../",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn rotation_transport_error_omits_body()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir()?;
        let service = Service::new(
            dir.path().into(),
            dir.path().into(),
            Duration::from_secs(10),
        )
        .map_err(|_| "client")?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        service.cache(Some(Endpoint {
            port: listener.local_addr()?.port(),
            token: "test".into(),
            version: VERSION.into(),
        }));
        let secret = "test-secret-for-rotation";
        let body = serde_json::json!({"secrets":{"password":secret}}).to_string();
        // 读完请求后断开，不返回响应，触发真实转发错误。
        let receive = async {
            let (mut socket, _) = listener.accept().await?;
            let mut bytes = Vec::new();
            while !bytes.ends_with(body.as_bytes()) {
                if socket.read_buf(&mut bytes).await? == 0 {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                }
            }
            Ok::<_, io::Error>(())
        };
        let (result, received) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                service.request("POST", "connections/42/rotate", Some(body.clone())),
                receive
            )
        })
        .await?;
        received?;
        let error = result.err().ok_or("expected failure")?;
        assert_eq!(error, Service::offline());
        assert!(!serde_json::to_string(&error)?.contains(secret));
        assert!(error.log.is_none());
        Ok(())
    }

    #[test]
    fn token_is_not_printed() {
        assert!(!format!("{:?}", bearer("secret-token")).contains("secret-token"));
    }
}
