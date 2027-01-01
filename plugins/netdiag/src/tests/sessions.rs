use super::*;

async fn pair() -> (Control, Control) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (a, b) = tokio::join!(l.accept(), TcpStream::connect(l.local_addr().unwrap()));
    (BufReader::new(a.unwrap().0), BufReader::new(b.unwrap()))
}

#[tokio::test(start_paused = true)]
async fn stalled() {
    let (a, b) = tokio::io::duplex(1);
    let mut stream = BufReader::new(a);
    assert_eq!(
        send(&mut stream, json!({})).await.unwrap_err().message,
        "对端没有响应"
    );
    assert_eq!(
        receive(&mut stream, PATIENCE).await.unwrap_err().message,
        "对端没有响应"
    );
    drop(b);
    assert_eq!(
        receive(&mut stream, PATIENCE).await.unwrap_err().message,
        "对端中途断开连接"
    );
    assert_eq!(
        send(&mut stream, json!({})).await.unwrap_err().message,
        "对端中途断开连接"
    );
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut gate = Gate::new(&l, key(b"test"));
    gate.accepted(Err(std::io::ErrorKind::ConnectionAborted.into()))
        .await;
    assert!(gate.pending.is_empty());
    assert_eq!(
        gate.collect(1, "up").await.err().unwrap().message,
        "对端没有建立测试连接"
    );
}

#[tokio::test]
async fn dropped() {
    let (stream, _peer) = pair().await;
    let err = fill(&mut [0; 32], |_| Err(ring::error::Unspecified)).unwrap_err();
    assert_eq!(err.message, "无法取得安全随机数");
    assert!(matches!(
        welcome(stream, key(b"test"), Err(err)).await,
        Greeting::Ignored
    ));
    let (mut stream, _peer) = pair().await;
    stream.get_mut().shutdown().await.unwrap();
    assert!(matches!(
        greet(stream.into_inner(), key(b"test")).await,
        Greeting::Ignored
    ));
    let (mut stream, _peer) = pair().await;
    stream.get_mut().shutdown().await.unwrap();
    assert!(matches!(
        confirm(stream, &key(b"test"), "server", "client", "up".into()).await,
        Greeting::Ignored
    ));
    let (mut stream, _peer) = pair().await;
    stream.get_mut().shutdown().await.unwrap();
    let link = Link {
        stream,
        detail: "up".into(),
        session: key(b"test"),
    };
    let mut tasks = pump(vec![link], None).unwrap();
    assert!(tasks.join_next().await.unwrap().is_ok());
}

#[tokio::test]
async fn unexpected_peer() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let task = Task::recording();
    let err = bind(addr).await.unwrap_err();
    assert_eq!(err.code, code::EXECUTION_FAILED);
    assert!(err.message.contains(&addr.port().to_string()));
    let e = TcpListener::bind("invalid address").await.unwrap_err();
    assert!(bind_error(0, e).message.contains("无法监听端口"));
    assert!(local_addresses(Err(failed("interfaces"))).is_empty());
    assert_eq!(
        test(&task, &json!({"host":"127.0.0.1","code":"bad"}))
            .await
            .unwrap_err()
            .code,
        code::INVALID_PARAMS
    );
    assert!(
        join(([127, 0, 0, 1], 1).into(), &key(b"test"), "up")
            .await
            .err()
            .unwrap()
            .message
            .contains("无法连接对端")
    );
    for good in [false, true] {
        let server = async {
            let mut stream = BufReader::new(l.accept().await.unwrap().0);
            let hello = if good {
                json!({"custos":VERSION,"nonce":"a".repeat(64)})
            } else {
                json!({})
            };
            send(&mut stream, hello).await.unwrap();
            if good {
                assert_eq!(
                    receive(&mut stream, PATIENCE).await.unwrap()["detail"],
                    "up"
                );
            }
        };
        let secret = key(b"test");
        let (_, result) = tokio::join!(server, join(addr, &secret, "up"));
        assert!(result.err().unwrap().message.contains(if good {
            "配对失败"
        } else {
            "版本不兼容"
        }));
    }
    let (mut a, mut b) = pair().await;
    for _ in 0..2 {
        send(&mut a, json!({"bytes":1})).await.unwrap();
    }
    let meter = Meter {
        task: &task,
        direction: "上行",
        done: 0,
        all: 2,
    };
    assert_eq!(
        upload_samples(&mut b, 1, meter)
            .await
            .err()
            .unwrap()
            .message,
        "对端返回了无效的数据"
    );
}

#[tokio::test(start_paused = true)]
async fn missing_interface() {
    let ip = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
    if let Some(nic) = Nic::towards(ip).await {
        assert_eq!(nic.ip, ip)
    }
    let nic = Nic {
        ip,
        name: "custos-missing".into(),
    };
    assert_eq!(baseline(Some(&nic)).await, [None; 2]);
    assert_eq!(baseline(None).await, [None; 2]);
}
