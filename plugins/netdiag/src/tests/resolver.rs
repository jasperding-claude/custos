use super::*;

#[tokio::test]
async fn outcomes() {
    let task = Task::recording();
    let err = read_config::<(), _>(|| Err(())).await.unwrap_err();
    assert!(err.message.contains("系统 DNS"));
    let v = lookup(&task, &json!({"domain":"localhost","server":"127.0.0.1"}))
        .await
        .unwrap();
    assert_eq!(v["rows"][0]["value"], "127.0.0.1");
    let empty = ResolverConfig::from_name_servers(vec![]);
    let err = lookup_with(
        &task,
        &json!({"domain":"missing.example"}),
        std::future::ready(Ok(empty)),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, code::EXECUTION_FAILED);
    assert_eq!(task.logs().last().unwrap().0, LogLevel::Warn);
    let no = hickory_resolver::net::NoRecords::new(
        hickory_resolver::proto::op::Query::default(),
        ResponseCode::ServFail,
    );
    assert_eq!(query_error(no.into()).message, "DNS 服务器返回错误");
    assert_eq!(query_error(NetError::Timeout).message, "DNS 服务器无响应");
}
