use crate::service::Service;
use std::{fs, io::Write, sync::mpsc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const TOKEN: &str = "private-service-token";
pub const LIMIT: Duration = Duration::from_secs(15);

pub struct Server {
    pub root: tempfile::TempDir,
    pub service: Service,
    pub requests: tokio::sync::mpsc::UnboundedReceiver<String>,
}

pub fn reply(status: u16, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} Test\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub fn discovery() -> [String; 2] {
    [
        reply(200, r#"{"status":"ok"}"#),
        reply(200, r#"{"version":"older"}"#),
    ]
}

async fn accept(listener: &tokio::net::TcpListener) -> (tokio::net::TcpStream, String) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(socket.read_u8().await.unwrap());
    }
    (socket, String::from_utf8(request).unwrap())
}

pub struct Pending {
    pub partial: String,
    pub received: mpsc::Sender<String>,
    pub closed: mpsc::Sender<()>,
}

impl Server {
    pub async fn new(responses: impl IntoIterator<Item = String>) -> Self {
        Self::scripted(responses, None).await
    }

    pub async fn scripted(
        responses: impl IntoIterator<Item = String>,
        pending: Option<Pending>,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path();
        custos_platform::private_dir(data).unwrap();
        custos_platform::private_log(&data.join("token"))
            .unwrap()
            .write_all(TOKEN.as_bytes())
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        fs::write(data.join("runtime.json"), format!(r#"{{"port":{port}}}"#)).unwrap();
        let service = Service::new(data.into(), data.into(), LIMIT).unwrap();
        let (sender, requests) = tokio::sync::mpsc::unbounded_channel();
        let responses = Vec::from_iter(responses);
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, request) = accept(&listener).await;
                sender.send(request).unwrap();
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            if let Some(pending) = pending {
                let (mut socket, request) = accept(&listener).await;
                socket.write_all(pending.partial.as_bytes()).await.unwrap();
                pending.received.send(request).unwrap();
                if matches!(socket.read(&mut [0]).await, Ok(0) | Err(_)) {
                    pending.closed.send(()).unwrap();
                }
            }
        });
        Self {
            root,
            service,
            requests,
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn refuses_insecure_token_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let mut server = Server::new(discovery()).await;
    let token = server.root.path().join("token");
    fs::set_permissions(token, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!server.service.status().await.running);
    let request = server.requests.try_recv().unwrap();
    assert!(request.starts_with("GET /api/health "));
    assert!(!request.contains(TOKEN));
    assert!(server.requests.try_recv().is_err());
}
