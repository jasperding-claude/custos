use custos_desktop::streams::Streams;
use std::time::Duration;
use tokio::{sync::oneshot, task::JoinHandle, time::timeout};

/// 转发任务被终止时，其持有的连接随之释放。
fn forward() -> (JoinHandle<()>, oneshot::Receiver<()>) {
    let (connection, released) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _connection = connection;
        std::future::pending::<()>().await;
    });
    (task, released)
}

#[tokio::test]
async fn releases_connections() -> Result<(), Box<dyn std::error::Error>> {
    let streams = Streams::default();
    let page = streams.page();
    let limit = Duration::from_secs(5);
    let (first, closed) = forward();
    let id = streams
        .register(page, first.abort_handle())
        .ok_or("rejected")?;
    let (second, reloaded) = forward();
    assert!(streams.register(page, second.abort_handle()).is_some());
    streams.close(id);
    assert!(timeout(limit, closed).await?.is_err());
    assert!(!second.is_finished());
    // 页面重新加载，剩余的全部断开；旧页面迟到的登记被拒绝。
    streams.reset();
    assert!(timeout(limit, reloaded).await?.is_err());
    let (late, dropped) = forward();
    assert_eq!(streams.register(page, late.abort_handle()), None);
    assert!(timeout(limit, dropped).await?.is_err());
    let (current, _keep) = forward();
    assert!(
        streams
            .register(streams.page(), current.abort_handle())
            .is_some()
    );
    Ok(())
}
