use super::*;

use std::net::Ipv4Addr;
fn graph() -> Value {
    json!({"nodes":[{"id":"a","kind":"local","address":"192.0.2.9"},{"id":"b","address":"127.0.0.1"},{"id":"c","address":"::1"}],
 "edges":[{"id":"1","source":"a","target":"b","port":1,"bandwidth":{"min_mbps":10}},{"id":"2","source":"a","target":"c","protocol":"route"}]})
}

#[test]
fn bounds() {
    let own = own_addresses(Err(failed("unavailable")));
    assert!(own.is_empty());
    let mut g = graph();
    g["edges"][1]["protocol"] = json!("other");
    assert!(plan(&g, &own).unwrap_err().message.contains("协议无效"));
    g["edges"] = json!(
        (0..11)
            .map(
                |id| json!({"id":id.to_string(),"source":"a","target":"b","port":1,"bandwidth":{}})
            )
            .collect::<Vec<_>>()
    );
    assert!(plan(&g, &own).unwrap_err().message.contains("最多对"));
    let mut g = graph();
    let check = plan(&g, &own).unwrap().remove(0);
    apply(&mut g, &[(0, (check, json!({"status":"other"})))].into());
    assert_eq!(g["edges"][0]["status"], "other");
}

#[tokio::test]
async fn bandwidth_results() {
    let task = Task::recording();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut g = graph();
    g["edges"][0]["port"] = json!(listener.local_addr().unwrap().port());
    let input = json!({"count":1,"topology":g});
    task.output(crate::fixtures::IPERF);
    task.output(crate::fixtures::IPERF);
    let v = topology(&task, &input).await.unwrap();
    assert_eq!(v["edges"][0]["metrics"]["up_mbps"], 8.);
    assert_eq!(v["edges"][0]["status"], "unstable");
    assert!(v["summary"]["notes"].to_string().contains("不符"));
    assert_eq!(v["edges"][1]["status"], "unverified");
    task.output(crate::fixtures::IPERF);
    task.output(crate::fixtures::IPERF);
    let mut fast = input.clone();
    fast["topology"]["edges"][0]["bandwidth"]["min_mbps"] = json!(1);
    assert_eq!(
        topology(&task, &fast).await.unwrap()["edges"][0]["status"],
        "ok"
    );
    task.timed_out();
    let v = topology(&task, &input).await.unwrap();
    assert_eq!(v["edges"][0]["status"], "unverified");
    assert!(v["edges"][0]["message"].to_string().contains("未能测量"));
    let l = Limiter::new(1);
    let mut d = doctor(&task, &l);
    let checks = plan(&g, &HashSet::new()).unwrap();
    let ip = Some(Ipv4Addr::LOCALHOST.into());
    assert_eq!(d.examine(&checks[1], ip).await, "不通");
    assert!(d.examine(&checks[0], ip).await.contains("间歇"));
}

fn doctor<'a>(task: &'a Task, limiter: &'a Limiter) -> Doctor<'a> {
    Doctor {
        task,
        limiter,
        limit: Duration::from_secs(1),
        until: Instant::now() + LIMIT,
        traces: 0,
        known: HashMap::new(),
    }
}

#[tokio::test(start_paused = true)]
async fn echo_outcomes() {
    let task = Task::recording();
    let opt = probe::Options::parse(&json!({"count":2,"interval_ms":0})).unwrap();
    let ip = Ipv4Addr::LOCALHOST;
    let mut limiter = Limiter::new(100);
    limiter.simulate(Some(vec![ip]), |_, _| Reply::Silent);
    assert_eq!(
        echo_result(&task, &limiter, "edge", opt, LIMIT, None, Ok(ip.into())).await["sent"],
        2
    );
    let answer = echo_result(&task, &limiter, "edge", opt, LIMIT, None, Err("dns")).await;
    assert_eq!(answer["status"], "failed");
    for (ips, reason) in [
        (None, "不允许"),
        (Some(vec![]), "无响应"),
        (Some(vec![ip]), ""),
    ] {
        limiter.simulate(ips, |_, _| Reply::Silent);
        let row = echo_result(
            &task,
            &limiter,
            "edge",
            opt,
            LIMIT,
            Some(Instant::now()),
            Ok(ip.into()),
        )
        .await;
        if reason.is_empty() {
            assert_eq!(row["success"], 1);
        } else {
            assert!(row["message"].to_string().contains(reason));
        }
    }
}

#[tokio::test]
async fn diagnosis() {
    let task = Task::recording();
    let ip = Ipv4Addr::LOCALHOST;
    let mut l = Limiter::new(100);
    l.simulate(Some(vec![ip]), |_, _| Reply::Silent);
    let mut d = doctor(&task, &l);
    let known = d.diagnose("a", ip.into(), "连接超时").await;
    assert!(known.contains("ICMP"));
    assert_eq!(d.diagnose("a", ip.into(), "连接超时").await, known);
    l.simulate(None, |_, _| Reply::Refused);
    assert!(doctor(&task, &l).alive(ip).await.unwrap().contains("端口"));
    l.simulate(None, |_, _| Reply::Silent);
    let mut d = doctor(&task, &l);
    d.traces = MAX_TRACES;
    assert!(
        d.locate("a", ip.into(), "连接超时")
            .await
            .contains("无任何响应")
    );
    assert!(neighbor(&[ip], ip).unwrap().contains("邻居表"));
    task.output("1 * * *");
    task.output(
        "default via 127.0.0.1 dev lo\ndefault 127.0.0.1 UG lo\n0.0.0.0 0.0.0.0 127.0.0.1 lo 1",
    );
    task.output("::1 dev lo");
    l.simulate(None, |_, _| Reply::Refused);
    let mut d = doctor(&task, &l);
    assert!(
        d.locate("a", std::net::Ipv6Addr::LOCALHOST.into(), "连接超时")
            .await
            .contains("网关 127.0.0.1 正常")
    );
}
