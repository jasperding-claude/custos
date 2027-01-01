use super::*;

fn options(ips: Vec<Ipv4Addr>) -> Options {
    let mut opt = Options::parse(&json!({})).unwrap();
    opt.limiter.simulate(Some(ips), |_, port| match port {
        21 => Reply::Failed,
        80 => Reply::Open(1.),
        _ => Reply::Unreachable,
    });
    opt
}

fn env() -> Env {
    let ip = Ipv4Addr::new(10, 1, 0, 1);
    Env {
        local: vec![(ip, Net::new(ip, 16))],
        routes: vec!["10.2.0.0/16".parse().unwrap()],
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn evidence() {
    let task = Task::recording();
    let v = json!({"networks":["10.1.0.1","10.2.0.1"]});
    let ip = Ipv4Addr::new(10, 2, 0, 1);
    let rows = find(&task, &v, env(), options(vec![ip])).await.unwrap();
    assert_eq!(rows["rows"][0]["path"], "本机直连");
    assert_eq!(rows["rows"][1]["path"], "路由表指定");
    let mut hosts = Hosts::new();
    add_neighbors(
        &task,
        &mut hosts,
        &[ip].into(),
        vec![ip, Ipv4Addr::LOCALHOST],
    )
    .await;
    assert_eq!(hosts, [(ip, "邻居表".into())].into());
    let empty = json!({});
    let missing = Env::from_interfaces(Err(failed("interfaces")));
    assert!(missing.local.is_empty());
    let mut opt = options(vec![]);
    opt.limiter.simulate(Some(vec![]), |_, _| Reply::Silent);
    let routes = Env {
        routes: vec!["10.0.0.0/30".parse().unwrap()],
        ..Default::default()
    };
    assert_eq!(
        find(&task, &empty, routes, opt).await.unwrap()["rows"],
        json!([])
    );
    assert_eq!(
        discover(&task, &json!({"trace":1})).await.unwrap_err().code,
        code::INVALID_PARAMS
    );
    assert!(
        find(&task, &empty, Env::default(), options(vec![]))
            .await
            .unwrap_err()
            .message
            .contains("私有网段")
    );
    let many =
        json!({"networks":["10.0.0.0/16","10.1.0.0/16","10.2.0.0/16","10.3.0.0/16","10.4.0.0/16"]});
    assert!(
        find(&task, &many, env(), options(vec![]))
            .await
            .unwrap_err()
            .message
            .contains("1024")
    );
}

#[tokio::test(start_paused = true)]
async fn budgets() {
    let task = Task::recording();
    let empty = json!({});
    let quality = probe::Options::parse(&json!({"count":1})).unwrap();
    let run = |v, e, ips, start| {
        survey(
            &task,
            v,
            e,
            options(ips),
            quality,
            start,
            (vec![21, 80], false),
        )
    };
    let start = Instant::now();
    assert!(
        run(&empty, Env::default(), vec![], start)
            .await
            .unwrap_err()
            .message
            .contains("没有找到")
    );
    let near = Ipv4Addr::new(10, 1, 0, 2);
    let far = Ipv4Addr::new(10, 2, 0, 1);
    let reduced = run(&empty, env(), vec![near], start).await.unwrap();
    assert!(reduced["summary"]["notes"].to_string().contains("只探测"));
    assert!(
        reduced["summary"]["notes"]
            .to_string()
            .contains("本机资源不足")
    );
    assert!(task.logs().iter().any(|(_, m)| m.contains("80(HTTP)")));
    let v = json!({"networks":[far]});
    assert!(
        run(&v, env(), vec![far], start)
            .await
            .unwrap()
            .to_string()
            .contains("未追踪链路")
    );
    assert!(
        run(&v, env(), vec![], start)
            .await
            .unwrap()
            .to_string()
            .contains("未发现存活")
    );
    tokio::time::advance(LIMIT).await;
    assert!(
        run(&v, env(), vec![far], start)
            .await
            .unwrap()
            .to_string()
            .contains("时间上限")
    );
    let mut open: Open = [(far, [(1, json!({}))].into())].into();
    let mut notes = vec![];
    for at in [Instant::now(), start] {
        measure(
            &task,
            &options(vec![]),
            quality,
            at,
            &mut open,
            &mut notes,
            &Progress::new(&task),
        )
        .await;
    }
    assert_eq!(open[&far][&1]["message"], "扫描时开放，复测全部失败");
    assert!(notes[0].contains("时间不足"));
}

#[tokio::test]
async fn paths() {
    let task = Task::recording();
    let net: Net = "10.2.0.0/30".parse().unwrap();
    let found = Found {
        nets: vec![net],
        hosts: net.hosts().map(|ip| (ip, "ICMP".into())).collect(),
        open: Open::new(),
    };
    task.output("1 10.0.0.1 1 ms");
    task.output("odd");
    task.commands
        .1
        .lock()
        .unwrap()
        .push_back((String::new(), Err(error(code::TOOL_MISSING, "missing"))));
    task.timed_out();
    for i in 0..5 {
        let mut graph = Graph::new(None);
        let mut notes = vec![];
        let until = Instant::now() + if i == 4 { Duration::ZERO } else { LIMIT };
        links(&task, &mut graph, &env(), &found, until, &mut notes).await;
        let text = graph.finish().to_string();
        assert!(text.contains(if i == 0 { "推测" } else { "未能追踪" }));
        assert_eq!(!notes.is_empty(), i == 2);
    }
}
