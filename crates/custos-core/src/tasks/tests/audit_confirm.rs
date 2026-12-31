use super::*;
use TaskError::ConfirmationRequired as Missing;

fn danger(name: &str, id: i64) -> Option<Confirmation> {
    Some(Confirmation {
        name: Some(name.into()),
        preview_task: Some(id),
    })
}

fn fixture() -> Test<(Arc<PluginHost>, Inbox)> {
    let (mut host, rx) = connected()?;
    let client = Arc::get_mut(&mut host)
        .ok_or("shared")?
        .clients
        .get_mut("test")
        .ok_or("client")?;
    let plugin = Arc::get_mut(&mut client.plugin).ok_or("shared")?;
    for action in ["crash", "crash_preview", "hang_preview", "hang"] {
        plugin.schemas.insert(
            action.into(),
            jsonschema::validator_for(&json!({"type":"object"}))?,
        );
    }
    for spec in &mut plugin.manifest.actions {
        if spec.id.starts_with("crash") {
            spec.connection = true;
        }
    }
    Ok((host, rx))
}

async fn run_preview(
    e: &TaskEngine,
    rx: &mut Inbox,
    id: i64,
    v: Value,
    outcome: Outcome,
) -> Test<i64> {
    let task = e
        .create_with_connection("test", "crash_preview", v, Some(id))
        .await?;
    let n = task.summary.id;
    call(rx, n)
        .await?
        .reply
        .send(outcome)
        .map_err(|_| "reply")?;
    finished(e, n).await?;
    Ok(n)
}

#[tokio::test]
async fn confirmation_and_atomicity() -> Test {
    timeout(Duration::from_secs(15), confirm_cases()).await?
}

async fn confirm_cases() -> Test {
    use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (mut control, pool) = Store::open(&path).await?;
    let (host, mut rx) = fixture()?;
    let wall = Arc::new(AtomicI64::new(100));
    let elapsed = Arc::new(AtomicI64::new(0));
    let (w, t) = (wall.clone(), elapsed.clone());
    let e = TaskEngine::initialize(
        &path,
        host,
        Some(1),
        Duration::from_millis(300),
        Arc::new(KeyStore::File(dir.path().into())),
        365,
        (Arc::new(move || (w.load(SeqCst), t.load(SeqCst))), None),
    )
    .await?;
    let a = e.create_connection("test", input("prod")).await?.id;
    let b = e.create_connection("test", input("backup")).await?.id;
    let v: Value = serde_json::from_str(r#"{"a":[1,{"n":9007199254740993}],"b":"private-input"}"#)?;
    let same: Value =
        serde_json::from_str(r#"{"b":"private-input","a":[1.0,{"n":9007199254740993.00}]}"#)?;
    let create = |id, input, confirm| e.create_confirmed("test", "crash", input, Some(id), confirm);
    assert_eq!(
        e.create_with_connection("test", "crash", v.clone(), Some(a))
            .await
            .err(),
        Some(Missing("confirm"))
    );
    let failed = run_preview(&e, &mut rx, a, v.clone(), Err(Error::Exited)).await?;
    let p = run_preview(&e, &mut rx, a, v.clone(), success()).await?;
    let apply = || create(a, same.clone(), danger("prod", p));
    reject_invalid_previews(&e, &mut control, (a, b), failed, p, &v, &apply).await?;
    for table in ["audit", "events"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER fail BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT,'full'); END"
        )))
        .execute(&mut control.db)
        .await?;
        assert_eq!(apply().await.err(), Some(TaskError::Storage));
        sqlx::query("DROP TRIGGER fail")
            .execute(&mut control.db)
            .await?;
        assert_eq!(e.list(None, 20).await?.len(), 2);
        assert!(rx.try_recv().is_err());
    }
    wall.store(100 + confirm::TTL, SeqCst);
    elapsed.store(confirm::TTL, SeqCst);
    let (x, y) = tokio::join!(apply(), apply());
    let task = match (x, y) {
        (Ok(task), Err(Missing("preview_used"))) | (Err(Missing("preview_used")), Ok(task)) => task,
        _ => return Err("preview not consumed exactly once".into()),
    };
    let id = task.summary.id;
    check_audit_retry(&e, &mut rx, &mut control, id).await?;
    check_expiry(&e, &mut rx, a, &v, &wall, &elapsed).await?;
    drop(rx);
    e.shutdown().await?;
    pool.close().await;
    control.db.close().await?;
    Ok(())
}

#[test]
fn numeric_equality() -> Test {
    for (a, b, equal) in [
        ("1", "1.0", true),
        ("0", "-0.0", true),
        ("-1.23e3", "-1230.00", true),
        ("18446744073709551616", "18446744073709551617", false),
        ("9007199254740993", "9007199254740992.0", false),
        ("0.1234567890123456789", "0.123456789012345679", false),
        ("[1,2]", "[2,1]", false),
        ("1", "true", false),
    ] {
        assert_eq!(
            confirm::equivalent(&serde_json::from_str(a)?, &serde_json::from_str(b)?),
            equal
        );
    }
    Ok(())
}

#[tokio::test]
async fn retention_is_transactional() -> Test {
    let dir = tempfile::tempdir()?;
    let (mut store, pool) = Store::open(&dir.path().join("db")).await?;
    store.clock = Arc::new(|| (2 * 86400000, 0));
    sqlx::query("INSERT INTO audit(created_at,event,result,detail) VALUES(0,'old','ok',''),(86400000,'keep','ok','')").execute(&mut store.db).await?;
    sqlx::query("CREATE TRIGGER fail BEFORE INSERT ON audit BEGIN SELECT RAISE(ABORT,'full'); END")
        .execute(&mut store.db)
        .await?;
    assert_eq!(store.cleanup(1).await, Err(TaskError::Storage));
    sqlx::query("DROP TRIGGER fail")
        .execute(&mut store.db)
        .await?;
    for expected in [["old", "keep"], ["keep", "audit.cleanup"]] {
        for sql in [
            "UPDATE audit SET detail='changed'",
            "DELETE FROM audit",
            "INSERT OR REPLACE INTO audit SELECT * FROM audit",
        ] {
            assert!(sqlx::query(sql).execute(&mut store.db).await.is_err());
        }
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT event FROM audit ORDER BY id")
                .fetch_all(&mut store.db)
                .await?,
            expected
        );
        store.cleanup(1).await?;
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM audit WHERE event='audit.cleanup'")
            .fetch_one(&mut store.db)
            .await?,
        1
    );
    pool.close().await;
    store.db.close().await?;
    Ok(())
}

#[tokio::test]
async fn daily_cleanup_and_cancellation() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (mut control, pool) = Store::open(&path).await?;
    let (host, mut rx) = fixture()?;
    let e = with_file(&path, host, Some(1)).await?;
    let first = create(&e).await?;
    let c = call(&mut rx, first).await?;
    let second = create(&e).await?;
    e.cancel(second).await?;
    e.cancel(first).await?;
    c.reply.send(cancelled()).map_err(|_| "reply")?;
    drop(c.events);
    assert_eq!(finished(&e, first).await?.summary.state, "cancelled");
    let entries = e.audit(&AuditFilter::default()).await?;
    assert!(!entries.iter().any(|r| r.event == "audit.cleanup"));
    for id in [first, second] {
        assert!(entries.iter().any(|r| r.task_id == Some(id)
            && r.event == "task.cancelled"
            && r.risk.as_deref() == Some("caution")));
    }
    assert!(
        entries
            .iter()
            .any(|r| r.task_id == Some(first) && r.event == "task.cancel_requested")
    );
    sqlx::query("INSERT INTO audit(created_at,event,result,detail) VALUES(0,'old','ok','')")
        .execute(&mut control.db)
        .await?;
    tokio::time::pause();
    tokio::time::advance(audit::DAY).await;
    tokio::time::resume();
    timeout(Duration::from_secs(30), async {
        loop {
            let r = e.audit(&AuditFilter::default()).await?;
            if r.iter().filter(|v| v.event == "audit.cleanup").count() == 1 {
                assert!(!r.iter().any(|v| v.event == "old"));
                return Test::Ok(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await??;
    drop(rx);
    e.shutdown().await?;
    pool.close().await;
    control.db.close().await?;
    Ok(())
}

#[tokio::test]
async fn upgrade_without_risk_cannot_authorize_dangerous_tasks() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    custos_platform::prepare_database(&path)?;
    let mut db = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&path),
    )
    .await?;
    for script in [
        include_str!("../001.sql"),
        include_str!("../002.sql"),
        include_str!("../003.sql"),
        "INSERT INTO tasks(plugin,plugin_version,action,input,state,created_at) VALUES
        ('test','0.1.0','hang_preview','{}','succeeded',0),
        ('test','0.1.0','hang','{}','queued',0),
        ('test','0.1.0','hang','{}','running',0);
        INSERT INTO connections(name,plugin,config,version) VALUES('legacy','test','{}',8);",
    ] {
        sqlx::raw_sql(script).execute(&mut db).await?;
    }
    db.close().await?;
    let (host, mut rx) = fixture()?;
    let e = with_file(&path, host, None).await?;
    assert_eq!(e.connection(1).await?.version, 8);
    assert_eq!(e.connection(1).await?.environment, "production");
    assert_eq!(
        e.create_confirmed("test", "hang", json!({}), None, danger("挂起", 1))
            .await
            .err(),
        Some(Missing("preview_action"))
    );
    assert_eq!(
        timeout(Duration::from_secs(5), finished(&e, 2))
            .await??
            .summary
            .state,
        "failed"
    );
    assert!(rx.try_recv().is_err());
    assert!(
        e.audit(&AuditFilter::default())
            .await?
            .iter()
            .any(|r| r.task_id == Some(3) && r.result == "interrupted")
    );
    drop(rx);
    e.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn edits_and_queued_danger_are_fail_closed() -> Test {
    timeout(Duration::from_secs(15), async {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let (mut control, pool) = Store::open(&path).await?;
        let (host, mut rx) = fixture()?;
        let e = with_file(&path, host, Some(1)).await?;
        let id = e.create_connection("test", input("prod")).await?.id;
        let preset = e
            .create_bound_preset("saved", "test", "crash", json!({}), Some(id))
            .await?;
        let p = run_preview(&e, &mut rx, id, json!({}), success()).await?;
        let blocker = call(&mut rx, create(&e).await?).await?;
        let task = e
            .create_confirmed("test", "crash", json!({}), Some(id), danger("prod", p))
            .await?;
        sqlx::query(
            "CREATE TRIGGER fail BEFORE INSERT ON audit
            WHEN NEW.event IN ('secret.changed','connection.test','preset.deleted')
            BEGIN SELECT RAISE(ABORT,'full'); END",
        )
        .execute(&mut control.db)
        .await?;
        assert!(matches!(
            e.update_connection(id, 1, input("changed")).await,
            Err(TaskError::Storage)
        ));
        assert_eq!(e.connection(id).await?.version, 1);
        assert_eq!(
            e.delete_preset(preset.summary.id, 1).await,
            Err(TaskError::Storage)
        );
        assert_eq!(
            e.preset(preset.summary.id).await?.summary.connection_id,
            Some(id)
        );
        assert_eq!(e.test_saved(id).await.err(), Some(TaskError::Storage));
        assert_eq!(e.list(None, 10).await?.len(), 3);
        sqlx::query("DROP TRIGGER fail")
            .execute(&mut control.db)
            .await?;
        e.update_connection(id, 1, input("changed")).await?;
        blocker.reply.send(success()).map_err(|_| "reply")?;
        drop(blocker.events);
        let failed = finished(&e, task.summary.id).await?;
        assert_eq!(failed.error_code.as_deref(), Some("connection_conflict"));
        assert!(rx.try_recv().is_err());
        drop(rx);
        e.shutdown().await?;
        pool.close().await;
        control.db.close().await?;
        Test::Ok(())
    })
    .await?
}

async fn check_expiry(
    e: &TaskEngine,
    rx: &mut Inbox,
    a: i64,
    v: &Value,
    wall: &std::sync::atomic::AtomicI64,
    elapsed: &std::sync::atomic::AtomicI64,
) -> Test {
    let p = run_preview(e, rx, a, v.clone(), success()).await?;
    use std::sync::atomic::Ordering::SeqCst;
    let create = |id, input, confirm| e.create_confirmed("test", "crash", input, Some(id), confirm);
    let apply = || create(a, v.clone(), danger("prod", p));
    wall.fetch_sub(1, SeqCst);
    assert_eq!(apply().await.err(), Some(Missing("preview_expired")));
    wall.fetch_add(2, SeqCst);
    elapsed.fetch_add(confirm::TTL + 1, SeqCst);
    assert_eq!(apply().await.err(), Some(Missing("preview_expired")));
    wall.fetch_add(confirm::TTL, SeqCst);
    assert_eq!(apply().await.err(), Some(Missing("preview_expired")));
    for version in 1..=2 {
        let p = run_preview(e, rx, a, v.clone(), success()).await?;
        let mut edit = input("prod");
        edit.config = json!({"host":"changed"});
        if version == 1 {
            edit.secrets.clear();
        } else {
            edit.secrets = input("new").secrets;
        }
        e.update_connection(a, version, edit).await?;
        assert_eq!(
            create(a, v.clone(), danger("prod", p)).await.err(),
            Some(Missing("preview_connection_version"))
        );
    }

    Ok(())
}

async fn check_audit_retry(e: &TaskEngine, rx: &mut Inbox, control: &mut Store, id: i64) -> Test {
    let c = call(rx, id).await?;
    sqlx::query("CREATE TRIGGER fail BEFORE INSERT ON audit BEGIN SELECT RAISE(ABORT,'full'); END")
        .execute(&mut control.db)
        .await?;
    let mut signal = e.signal.clone();
    c.reply
        .send(Err(Error::Action(RpcError {
            code: -32006,
            message: "private-message".into(),
            data: None,
        })))
        .map_err(|_| "reply")?;
    drop(c.events);
    signal.wait_for(|s| *s == Status::Retrying).await?;
    assert_eq!(e.get(id).await?.summary.state, "running");
    sqlx::query("DROP TRIGGER fail")
        .execute(&mut control.db)
        .await?;
    assert_eq!(finished(e, id).await?.summary.state, "failed");
    let entries = e.audit(&AuditFilter::default()).await?;
    assert_eq!(entries[0].detail, "error -32006");
    assert_eq!(entries[1].event, "task.created");
    assert_eq!(entries[1].risk.as_deref(), Some("dangerous"));
    let encoded = serde_json::to_string(&entries)?;
    for private in ["private-message", "private-input", "secret-prod"] {
        assert!(!encoded.contains(private));
    }

    Ok(())
}

async fn reject_invalid_previews<F: Future<Output = Result<Task>>>(
    e: &TaskEngine,
    control: &mut Store,
    ids: (i64, i64),
    failed: i64,
    p: i64,
    v: &Value,
    apply: &impl Fn() -> F,
) -> Test {
    let (a, b) = ids;
    let create = |id, input, confirm| e.create_confirmed("test", "crash", input, Some(id), confirm);
    for (id, name, preview, reason) in [
        (a, "prod", failed, "preview_state"),
        (a, "prod", 999, "preview_task"),
        (a, "prod ", p, "name"),
        (b, "backup", p, "preview_connection"),
    ] {
        assert_eq!(
            create(id, v.clone(), danger(name, preview)).await.err(),
            Some(Missing(reason))
        );
    }
    let mut changed = v.clone();
    changed["a"][1]["n"] = json!(9007199254740992_u64);
    assert_eq!(
        create(a, changed, danger("prod", p)).await.err(),
        Some(Missing("preview_input"))
    );
    for (field, wrong, correct, reason) in [
        ("plugin", "other", "test", "preview_plugin"),
        ("plugin_version", "2.0.0", "0.1.0", "preview_plugin_version"),
        ("action", "hang_preview", "crash_preview", "preview_action"),
    ] {
        let sql = format!("UPDATE tasks SET {field}=? WHERE id=?");
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(wrong)
            .bind(p)
            .execute(&mut control.db)
            .await?;
        assert_eq!(apply().await.err(), Some(Missing(reason)));
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(correct)
            .bind(p)
            .execute(&mut control.db)
            .await?;
    }

    Ok(())
}
