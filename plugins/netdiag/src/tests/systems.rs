use super::*;

use Format::*;

#[test]
fn variants() {
    let short = Duration::from_secs(1);
    assert_eq!(patience_for(Windows, short), Duration::from_secs(3));
    assert_eq!(patience_for(Mac, short), short);
    for (kind, code, ping6, trace6) in [
        (Mac, 55, "ping6", "traceroute6"),
        (Windows, 10055, "ping", "tracert"),
        (Linux, 105, "ping", "traceroute"),
    ] {
        assert!(exhausted_for(kind, &Error::from_raw_os_error(code)));
        assert_eq!(ping_for(kind, true).0, ping6);
        assert_eq!(trace_for(kind, true).0, trace6);
        assert_eq!(ping_for(kind, false).0, "ping");
        assert!(trace_for(kind, false).1.contains(&"-w"));
    }
    assert_eq!(route_destination("1.2.3.4.5", false), None);
    assert!(routes("unknown", Linux).is_empty());
}

#[tokio::test]
async fn system_tables() {
    let task = Task::recording();
    let c = &task.commands;
    let path = std::env::temp_dir().join(format!(
        "custos-tables-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    tokio::fs::create_dir(&path).await.unwrap();
    task.timed_out();
    assert_eq!(
        routing_for(Linux, c, &path).await.unwrap_err().message,
        "系统命令超时"
    );
    tokio::fs::write(
        path.join("route"),
        "eth0 00000000 0100007F 0 0 0 0 00000000",
    )
    .await
    .unwrap();
    tokio::fs::write(path.join("ipv6_route"), "0 00 0 0 1 dev")
        .await
        .unwrap();
    task.timed_out();
    task.timed_out();
    let rows = routing_for(Linux, c, &path).await.unwrap();
    assert_eq!(rows[1].1.as_deref(), Some("::1"));
    task.output("default via 127.0.0.1 dev lo");
    task.output("::1 dev lo");
    assert_eq!(routing_for(Linux, c, &path).await.unwrap().len(), 2);
    task.output("raw");
    assert_eq!(routing_for(Mac, c, &path).await.unwrap()[0].0, "raw");
    task.timed_out();
    assert_eq!(
        routing_for(Windows, c, &path).await.unwrap_err().code,
        code::EXECUTION_FAILED
    );
    task.output("? (127.0.0.1) at 02:00:00:00:00:01");
    assert_eq!(neighbors_for(Mac, c).await, [std::net::Ipv4Addr::LOCALHOST]);
    task.output("127.0.0.1 02-00-00-00-00-01");
    assert_eq!(
        neighbors_for(Windows, c).await,
        [std::net::Ipv4Addr::LOCALHOST]
    );
    task.output("media: auto (10Gbase-T)");
    assert_eq!(speed_for(Mac, c, "en0", &path).await, Some(10000.));
    assert_eq!(speed_for(Windows, c, "en0", &path).await, None);
    tokio::fs::write(path.join("speed"), "1000").await.unwrap();
    assert_eq!(speed_for(Linux, c, "", &path).await, Some(1000.));
    tokio::fs::write(path.join("speed"), "-1").await.unwrap();
    assert_eq!(speed_for(Linux, c, "", &path).await, None);
    tokio::fs::remove_file(path.join("ipv6_route"))
        .await
        .unwrap();
    task.output("::1 dev lo");
    task.timed_out();
    assert_eq!(routing_for(Linux, c, &path).await.unwrap().len(), 1);
    let mut file = tokio::fs::File::create(path.join("write-only"))
        .await
        .unwrap();
    let read = tokio::io::AsyncReadExt::read(&mut file, &mut [0]).await;
    assert_eq!(
        read.map_err(command_error).unwrap_err().message,
        "系统命令读取失败"
    );
    drop(file);
    tokio::fs::remove_dir_all(path).await.unwrap();
}

#[test]
fn large_output() {
    if std::env::var_os("CUSTOS_LARGE_OUTPUT").is_some() {
        use std::io::Write;
        assert!(
            std::io::stdout()
                .write_all(&vec![b'a'; (4 << 20) + 1])
                .is_ok()
        );
    }
}

#[tokio::test]
async fn failures() {
    let commands = Commands::default();
    for (program, why) in [
        ("custos-no-such-tool", "缺少系统工具"),
        ("bad\0command", "系统命令启动失败"),
    ] {
        assert_eq!(
            commands
                .run(&mut Command::new(program), LIMIT, |_| async {})
                .await
                .unwrap_err()
                .message,
            why
        );
    }
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "platform::systems::large_output", "--nocapture"])
        .env("CUSTOS_LARGE_OUTPUT", "1");
    assert_eq!(
        commands
            .run(&mut cmd, LIMIT, |_| async {})
            .await
            .unwrap_err()
            .message,
        "系统输出过长"
    );
    assert!(commands.0.lock().await.is_none());
    for kind in [Windows, Mac] {
        match executable_for(kind, "iperf3").await {
            Ok(path) => assert!(path.file_stem().unwrap() == "iperf3"),
            Err(e) => assert_eq!(e.code, code::TOOL_MISSING),
        }
    }
}
