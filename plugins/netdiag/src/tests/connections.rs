use super::*;
#[cfg(target_os = "linux")]
#[tokio::test]
async fn rejects_self_connection() -> std::io::Result<()> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.bind(([127, 0, 0, 1], 0).into())?;
    let address = socket.local_addr()?;
    let stream = socket.connect(address).await?;
    assert_eq!(
        check_peer(stream).unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn deadlines_and_resolution() {
    use std::future::{pending, ready};
    assert_eq!(
        lookup::<std::iter::Empty<SocketAddr>>(pending())
            .await
            .unwrap_err(),
        "域名解析超时"
    );
    assert_eq!(
        connect_with(pending(), Duration::from_secs(1))
            .await
            .unwrap_err(),
        "连接超时"
    );
    let addr: SocketAddr = ([127, 0, 0, 1], 1).into();
    assert_eq!(
        lookup(ready(Ok([addr, addr].into_iter()))).await.unwrap(),
        [addr.ip()]
    );
    let task = Task::recording();
    let target = Target {
        name: "test",
        port: 1,
        ips: Err("域名解析失败"),
        elapsed: 0.,
    };
    let opt = Options::parse(&json!({"interval_ms":0})).unwrap();
    let row = group(
        |ok, m| task.log(ok, m),
        target,
        opt,
        Duration::ZERO,
        Some(Instant::now()),
    )
    .await;
    assert_eq!(row["sent"], 1);
    assert_eq!(row["message"], "域名解析失败");
    assert_eq!(task.logs()[0].0, LogLevel::Warn);
}

#[tokio::test]
async fn partial_loss() {
    let opt = Options::parse(&json!({"count":2})).unwrap();
    let row = summary(
        opt.metrics(&[1.]),
        "localhost",
        1,
        None,
        0.,
        vec!["timeout".into()],
    );
    assert_eq!(row["message"], "丢失 50%、timeout");
    let task = Task::recording();
    assert_eq!(
        tcp(&task, &json!({"targets":[{"host":"localhost","port":0}]}))
            .await
            .unwrap_err()
            .code,
        code::INVALID_PARAMS
    );
    assert_eq!(
        traffic::usage(&task, &json!({"interface":""}))
            .await
            .unwrap_err()
            .code,
        code::INVALID_PARAMS
    );
}
