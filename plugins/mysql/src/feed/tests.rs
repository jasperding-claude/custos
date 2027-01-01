use super::*;
use std::sync::atomic::AtomicBool;

#[test]
fn diagnostics() {
    for (n, hint) in [
        (1146, "表不存在"),
        (1046, "没有指定"),
        (1049, "库不存在"),
        (1044, "权限"),
        (1449, "DEFINER"),
        (1153, "packet"),
        (1115, "字符集"),
        (1451, "外键"),
        (1021, "空间"),
        (1205, "锁"),
        (2026, "TLS"),
        (2059, "认证"),
    ] {
        let fault = explain(format!("ERROR {n}: private").as_bytes(), "导入");
        assert!(fault.message.contains(hint) && !fault.message.contains("private"));
    }
    assert!(explain(br"ASCII '\0'", "导入").message.contains("文本"));
    assert_eq!(lost().reason, "restore_failed");
}

fn job(file: File) -> Job {
    Job {
        file,
        filter: None,
        database: None,
        action: "导入",
    }
}
#[test]
fn producer() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("t.sql");
    let file = File::create(&path).unwrap();
    let (tx, mut rx) = mpsc::channel(2);
    produce(job(file), Arc::default(), tx);
    assert_eq!(
        rx.blocking_recv().unwrap().unwrap_err().reason,
        "read_failed"
    );
    std::fs::write(&path, vec![1; CHUNK * 3]).unwrap();
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    let read = Arc::new(AtomicU64::default());
    produce(job(open(&path).unwrap()), read.clone(), tx);
    assert!((1..(CHUNK * 3) as u64).contains(&read.load(Ordering::Relaxed)));
    assert_eq!(
        open(tmp.path()).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

#[tokio::test(start_paused = true)]
async fn streaming() {
    let ctx = Context::new(1);
    let touched = AtomicBool::new(false);
    let sender = Sender {
        ctx: &ctx,
        first: "x".into(),
        action: "导入",
        total: 3,
        read: Arc::new(AtomicU64::new(3)),
    };
    let (tx, rx) = mpsc::channel(2);
    let (ok, connected) = oneshot::channel();
    ok.send(()).unwrap();
    let (writer, mut reader) = tokio::io::duplex(1);
    let work = sender.run(writer, connected, rx, &touched);
    let send = async {
        let mut byte = [0];
        reader.read_exact(&mut byte).await.unwrap();
        tx.send(Ok(Some(b"abc".to_vec()))).await.unwrap();
        reader.read_exact(&mut byte).await.unwrap();
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::task::yield_now().await;
        tx.send(Ok(None)).await.unwrap();
        let mut rest = vec![];
        reader.read_to_end(&mut rest).await.unwrap();
        assert_eq!(&rest, b"bc");
    };
    let (done, ()) = tokio::join!(biased;work,send);
    assert!(done.unwrap() && touched.load(Ordering::Relaxed));
    assert!(ctx.messages().contains("99") && ctx.messages().contains("分钟"));
    let (tx, rx) = mpsc::channel(1);
    let (ok, connected) = oneshot::channel();
    ok.send(()).unwrap();
    drop(tx);
    assert_eq!(
        sender
            .run(tokio::io::sink(), connected, rx, &touched)
            .await
            .unwrap_err()
            .reason,
        "internal"
    );
    let (tx, rx) = mpsc::channel(1);
    let (ok, connected) = oneshot::channel();
    ok.send(()).unwrap();
    let (writer, mut reader) = tokio::io::duplex(1);
    tx.send(Ok(Some(vec![1; 4]))).await.unwrap();
    let close = async {
        reader.read_u8().await.unwrap();
        drop(reader)
    };
    let (done, ()) = tokio::join!(sender.run(writer, connected, rx, &touched), close);
    assert!(!done.unwrap());
}

pub(crate) async fn session(port: u16) {
    let mut ctx = Context::new(port);
    ctx.replace("KILL CONNECTION", "SELECT 1");
    ctx.replace("FROM information_schema.processlist", "SELECT 1");
    assert_eq!(
        end_session(&ctx, 42, Duration::ZERO)
            .await
            .unwrap_err()
            .reason,
        "timeout"
    );
    #[cfg(unix)]
    clients(ctx).await;
}

#[cfg(unix)]
async fn clients(mut ctx: Context) {
    use crate::tests::script;
    let db = ctx.db().await;
    tools::clean(&ctx).await;
    let path = ctx.data_dir().join("mysql");
    let tool = Tool {
        path: ctx.data_dir().join("mysqldump"),
        version: (8, 0, 1),
        maria: false,
    };
    let input = ctx.data_dir().join("input.sql");
    tokio::fs::write(&input, "SELECT 1;").await.unwrap();
    tokio::fs::write(&path, "bad").await.unwrap();
    ctx.replace("KILL CONNECTION", crate::tests::signal(1142));
    for (body, reason, touched) in [
        ("", "tool_missing", false),
        ("read -r a; echo bad", "restore_failed", false),
        (
            "read -r a; echo 42; cat >/dev/null; echo 'ERROR 1142: private' >&2; exit 1",
            "permission_denied",
            true,
        ),
    ] {
        if !body.is_empty() {
            script(&path, body).await;
        }
        let failure = run(&ctx, &db, &tool, job(open(&input).unwrap()))
            .await
            .err()
            .unwrap();
        assert_eq!(failure.fault.reason, reason);
        assert_eq!(failure.touched, touched);
        assert!(!failure.fault.message.contains("private"));
        assert!(
            tokio::fs::read_dir(ctx.data_dir().join("options"))
                .await
                .unwrap()
                .next_entry()
                .await
                .unwrap()
                .is_none()
        );
    }
    assert!(
        ctx.messages().contains("无法确认服务端会话 42") && !ctx.messages().contains("private")
    );
    assert!(db.session().is_some());
}
