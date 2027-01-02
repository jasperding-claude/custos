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
    pub version: Option<String>,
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
    runtime: PathBuf,
    client: Client,
    endpoint: Mutex<Option<Endpoint>>,
    lifecycle: tokio::sync::Mutex<()>,
    timeout: Duration,
}

fn launch_args<'a>(data: &'a std::path::Path, store: Option<&OsStr>) -> Vec<&'a OsStr> {
    let mut args: Vec<&OsStr> = vec![
        "--data-dir".as_ref(),
        data.as_ref(),
        "--port".as_ref(),
        "0".as_ref(),
    ];
    if store == Some(OsStr::new("file")) {
        args.extend([OsStr::new("--key-store"), OsStr::new("file")]);
    }
    args
}

fn start_result<T>(
    result: std::result::Result<T, tokio::task::JoinError>,
    fail: impl FnOnce(String) -> Failure,
) -> Result<T> {
    result.map_err(|_| fail("启动服务时发生内部错误".into()))
}

impl Service {
    pub fn new(data: PathBuf, runtime: PathBuf, timeout: Duration) -> Result<Self> {
        Self::with_client(data, runtime, timeout, Client::builder())
    }

    fn with_client(
        data: PathBuf,
        runtime: PathBuf,
        timeout: Duration,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self> {
        let client = builder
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn cache(&self, endpoint: Option<Endpoint>) {
        *self
            .endpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = endpoint;
    }

    async fn discover(&self) -> Option<Endpoint> {
        let bytes = fs::read(self.data.join("runtime.json")).ok()?;
        let runtime: Value = serde_json::from_slice(&bytes).ok()?;
        let port = u16::try_from(runtime["port"].as_u64()?).ok()?;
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
        let data = self.data.clone();
        let worker = tokio::task::spawn_blocking(move || -> io::Result<_> {
            custos_platform::private_dir(&data)?;
            let lock = fs::File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(data.join("desktop.lock"))?;
            lock.lock()?;
            Ok(lock)
        })
        .await;
        let _lock =
            start_result(worker, fail)?.map_err(|e| fail(format!("无法使用数据目录：{e}")))?;
        if self.refresh().await.is_some() {
            return Ok(());
        }
        let (data, runtime, path) = (self.data.clone(), self.runtime.clone(), log.clone());
        let worker = tokio::task::spawn_blocking(move || -> io::Result<_> {
            install::plugins(&runtime.join("plugins"), &data)?;
            let program = runtime.join(format!("custosd{}", std::env::consts::EXE_SUFFIX));
            let args = launch_args(&data, std::env::var_os("CUSTOS_KEY_STORE").as_deref());
            custos_platform::spawn_detached(&program, &args, custos_platform::private_log(&path)?)
        })
        .await;
        let child = start_result(worker, fail)?;
        let mut child = child
            .map_err(|e| fail(format!("无法启动服务：{e}。请检查数据目录的权限和磁盘空间")))?;

        let deadline = Instant::now() + self.timeout;
        let mut exited = None;
        loop {
            if self.refresh().await.is_some() {
                break;
            }
            if exited.is_none() && !matches!(child.try_wait(), Ok(None)) {
                exited = Some(Instant::now());
            }
            if exited.is_some_and(|at| at.elapsed() > Duration::from_secs(3)) {
                return Err(fail("服务启动后立即退出，请查看日志".into()));
            }
            if Instant::now() >= deadline {
                return Err(fail("服务启动超时，请重试或查看日志".into()));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        std::thread::spawn(move || child.wait());
        Ok(())
    }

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

    pub async fn stop(&self, confirmed: bool) -> Result<Status> {
        let _guard = self.lifecycle.lock().await;
        self.halt(confirmed, Duration::from_secs(20)).await?;
        Ok(self.status().await)
    }

    pub async fn restart(&self, confirmed: bool) -> Result<Status> {
        let _guard = self.lifecycle.lock().await;
        self.halt(confirmed, Duration::from_secs(20)).await?;
        self.launch().await?;
        Ok(self.status().await)
    }

    async fn halt(&self, confirmed: bool, timeout: Duration) -> Result<()> {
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
        let deadline = Instant::now() + timeout;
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

    async fn endpoint(&self) -> Result<Endpoint> {
        match self.cached() {
            Some(endpoint) => Ok(endpoint),
            None => self.refresh().await.ok_or_else(Self::offline),
        }
    }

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
            "PATCH" if path.starts_with("backups/") => Method::PATCH,
            "DELETE" => Method::DELETE,
            _ => return Err(failure("invalid_request", "不支持的请求方法")),
        };
        check(path)?;
        let endpoint = self.endpoint().await?;
        let response = match self.send(&endpoint, method, path, body).await {
            Ok(response) => response,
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
    value.set_sensitive(true);
    value
}

fn check(path: &str) -> Result<()> {
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let plain = |s: &str, extra: &[u8]| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || extra.contains(&b))
    };
    if matches!(
        route.split('/').collect::<Vec<_>>().as_slice(),
        ["backups", _, "files", _]
    ) {
        return Err(failure("invalid_request", "不允许的接口路径"));
    }
    let first = route.split('/').next().unwrap_or_default();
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
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        service.cache(Some(Endpoint {
            port: listener.local_addr()?.port(),
            token: "test".into(),
            version: VERSION.into(),
        }));
        let secret = "test-secret-for-rotation";
        let body = serde_json::json!({"secrets":{"password":secret}}).to_string();
        let receive = async {
            let (mut socket, _) = listener.accept().await?;
            let mut bytes = Vec::new();
            while !bytes.ends_with(body.as_bytes()) {
                bytes.push(socket.read_u8().await?);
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

    use crate::tests::{LIMIT, Server, TOKEN, discovery, reply};

    #[tokio::test]
    async fn initialization_errors() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let bad = Client::builder().user_agent("bad\nheader");
        assert!(
            matches!(Service::with_client(path.into(), path.into(), LIMIT, bad), Err(e) if e.code=="internal")
        );
        let file = path.join("file");
        fs::write(&file, "").unwrap();
        let service = Service::new(file, path.into(), LIMIT).unwrap();
        let err = service.start().await.unwrap_err();
        assert_eq!(err.code, "start_failed");
        assert!(err.message.contains("数据目录"));
        let task = tokio::spawn(std::future::pending::<()>());
        task.abort();
        let err = start_result(task.await, |msg| failure("start_failed", msg)).unwrap_err();
        assert_eq!(err.message, "启动服务时发生内部错误");
        assert_eq!(
            &launch_args(path, Some(OsStr::new("file")))[4..],
            [OsStr::new("--key-store"), OsStr::new("file")]
        );
        assert_eq!(launch_args(path, None).len(), 4);
    }

    #[tokio::test]
    async fn failed_discovery_and_closed_endpoint() {
        for responses in [
            vec![String::new()],
            vec![discovery()[0].clone(), String::new()],
            vec![discovery()[0].clone(), reply(403, TOKEN)],
        ] {
            let server = Server::new(responses).await;
            let status = server.service.status().await;
            assert!(!status.running);
            assert!(!serde_json::to_string(&status).unwrap().contains(TOKEN));
        }
        let server = Server::new([]).await;
        let service = &server.service;
        service.cache(Some(Endpoint {
            port: 1,
            token: TOKEN.into(),
            version: VERSION.into(),
        }));
        let err = service.events(None).await.err().unwrap();
        assert_eq!(err, Service::offline());
        assert!(service.cached().is_none());
        assert!(!format!("{err:?}").contains(TOKEN));
    }

    #[tokio::test]
    async fn paginated_tasks_and_http_failures() {
        let mut server = Server::new(discovery().into_iter().chain([
            reply(200, r#"{"items":[{"state":"queued"}],"next":4}"#),
            reply(200, r#"{"items":[{"state":"running"},{"state":"done"}]}"#),
            reply(503, TOKEN),
            reply(204, ""),
            reply(204, ""),
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nshort".into(),
        ]))
        .await;
        let service = &server.service;
        assert_eq!(service.active().await, Ok(2));
        let err = service.active().await.unwrap_err();
        assert_eq!(err.code, "unavailable");
        assert!(!format!("{err:?}").contains(TOKEN));
        for method in ["PUT", "DELETE"] {
            assert_eq!(
                service
                    .request(method, "tasks/1", None)
                    .await
                    .unwrap()
                    .status,
                204
            );
        }
        assert_eq!(
            service.request("GET", "plugins", None).await,
            Err(Service::offline())
        );
        for route in [
            "GET /api/health",
            "GET /api/info",
            "GET /api/tasks?limit=100 ",
            "GET /api/tasks?limit=100&before=4 ",
            "GET /api/tasks",
            "PUT /api/tasks/1",
            "DELETE /api/tasks/1",
        ] {
            assert!(server.requests.try_recv().unwrap().starts_with(route));
        }
    }

    #[tokio::test]
    async fn shutdown_failures() {
        for (response, message) in [(String::new(), "无法连接服务"), (reply(200, ""), "20 秒")]
        {
            let server = Server::new(discovery().into_iter().chain([response])).await;
            let err = server.service.halt(true, Duration::ZERO).await.unwrap_err();
            assert_eq!(err.code, "stop_failed");
            assert!(err.message.contains(message));
            assert!(!format!("{err:?}").contains(TOKEN));
        }
    }
}
