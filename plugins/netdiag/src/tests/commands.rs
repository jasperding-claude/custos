use super::*;

#[tokio::test(start_paused = true)]
async fn ping_outcomes() {
    let task = Task::recording();
    assert_eq!(
        resolved(&task, "test", Instant::now(), Err("域名解析失败"))
            .await
            .unwrap_err()
            .message,
        "域名解析失败"
    );
    let input = json!({"host":"127.0.0.1","count":2,"interval_ms":0});
    for (a, b, status, why) in [
        ("time=1ms", "time=2ms", "ok", ""),
        ("header\ntime=1ms", "time=200ms", "unstable", "延迟波动"),
        ("time=1ms", "unreachable", "unstable", "丢失"),
        ("1 1 0 0%", "100% packet loss", "failed", "防火墙"),
        ("unknown", "time=1ms", "unverified", "防火墙"),
    ] {
        task.output(a);
        task.output(b);
        let v = ping(&task, &input).await.unwrap();
        let row = &v["rows"][0];
        assert_eq!(row["status"], status);
        assert!(row["message"].as_str().unwrap().contains(why));
    }
    task.timed_out();
    task.timed_out();
    assert_eq!(
        ping(&task, &input).await.unwrap()["rows"][0]["status"],
        "failed"
    );
    assert!(task.logs().last().unwrap().1.contains("超时"));
    task.commands
        .1
        .lock()
        .unwrap()
        .push_back(("time=1ms".into(), Ok(None)));
    task.output("time=2ms");
    assert_eq!(ping(&task, &input).await.unwrap()["rows"][0]["success"], 2);
    for text in ["", "time=1ms"] {
        task.commands
            .1
            .lock()
            .unwrap()
            .push_back((text.into(), Err(failed("read"))));
        assert_eq!(ping(&task, &input).await.unwrap_err().message, "read");
    }
}

#[tokio::test]
async fn trace_rows() {
    let task = Task::recording();
    let input = json!({"host":"127.0.0.1"});
    task.output(" 1 * * *\n2 127.0.0.1 1 ms\n3 odd");
    let v = trace(&task, &input).await.unwrap();
    assert_eq!(v["rows"][0]["lost"], 3);
    assert_eq!(v["rows"][1]["reached"], "是");
    assert_eq!(v["rows"][2]["message"], "3 odd");
    task.output("odd");
    assert_eq!(
        trace(&task, &input).await.unwrap()["rows"][0]["message"],
        "odd"
    );
    task.timed_out();
    assert_eq!(
        trace(&task, &input).await.unwrap_err().message,
        "路由追踪超时"
    );
}
