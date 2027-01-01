use super::*;

#[tokio::test(start_paused = true)]
async fn missing() {
    let task = Task::recording();
    let job = tokio::spawn(std::future::pending());
    job.abort();
    let interfaces = read_networks(job).await;
    assert_eq!(interfaces.as_ref().err().unwrap().message, "读取网卡失败");
    let v = describe(
        &task,
        Instant::now(),
        interfaces,
        std::future::ready(Err(failed("routes"))),
        std::future::ready(Err(failed("dns"))),
    )
    .await
    .unwrap();
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v["value"] == "未知")
    );
    assert_eq!(task.summary.success.get(), 1);
    assert_eq!(
        usage(&task, &json!({"interface":"custos-missing"}))
            .await
            .unwrap_err()
            .message,
        "找不到活动网卡"
    );
}

#[test]
fn addresses() {
    let ips = [
        sysinfo::IpNetwork {
            addr: "192.0.2.1".parse().unwrap(),
            prefix: 24,
        },
        sysinfo::IpNetwork {
            addr: "2001:db8::1".parse().unwrap(),
            prefix: 64,
        },
    ];
    let mac = sysinfo::MacAddr([0; 6]);
    let items = interface_items([("a", mac, ips.as_slice()), ("b", mac, &[])].into_iter());
    assert!(items[0].to_string().contains("192.0.2.0/24"));
    assert!(items[0].to_string().contains("2001:db8::/64"));
    assert_eq!(items[1]["value"], "b");
}

struct Source(std::cell::Cell<u8>);
impl Counters for Source {
    async fn snapshot(&self) -> Result<Counts> {
        let n = self.0.get();
        self.0.set(n + 1);
        let counters = match n {
            0 => [100, 200],
            1 => [200, 300],
            2 => [0, 0],
            _ => return Ok(Counts::new()),
        };
        Ok([("fake".into(), counters)].into())
    }
}

#[tokio::test(start_paused = true)]
async fn sampling() {
    let task = Task::recording();
    for seconds in [1, 3] {
        let v = sample(
            &task,
            Source(Default::default()),
            seconds,
            None,
            [Some(10.), None],
        )
        .await
        .unwrap();
        assert_eq!(v["rows"][0]["total"], 10.);
        assert_eq!(v["rows"][1]["direction"], "上行");
    }
    assert!(task.logs().iter().any(|(_, s)| s.contains("重新建立基线")));
    assert!(task.logs().last().unwrap().1.contains("断开"));
    assert_eq!(
        Rate::default().row("a", "b", Some(1.), None)["source"],
        "网卡协商"
    );
}
