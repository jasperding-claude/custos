use super::*;

#[tokio::test(start_paused = true)]
async fn bidirectional() {
    let task = Task::recording();
    let input = json!({"host":"127.0.0.1","limit_mbps":100,"streams":2});
    for _ in 0..4 {
        task.output(crate::fixtures::IPERF);
    }
    let v = test(&task, &input).await.unwrap();
    assert_eq!(v["rows"][0]["available"], 8.);
    let v = run(
        &task,
        std::net::Ipv4Addr::LOCALHOST.into(),
        5201,
        Plan::parse(&input).unwrap(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(v["rows"][1]["used"], "未知");
    task.timed_out();
    assert!(
        measure(&task, "::1", 5201, &Plan::parse(&input).unwrap(), false)
            .await
            .err()
            .unwrap()
            .message
            .contains("预期")
    );
    assert_eq!(explain("timed out"), "连接超时");
    assert_eq!(explain("No route"), "网络不可达");
}
