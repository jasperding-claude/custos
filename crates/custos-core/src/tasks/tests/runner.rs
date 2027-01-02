use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
    pool: sqlx::SqlitePool,
    runner: Runner,
    inbox: Inbox,
    updates: mpsc::Sender<Update>,
    _stream: mpsc::Receiver<Update>,
    _closing: watch::Sender<bool>,
}

async fn fixture() -> Test<Fixture> {
    let dir = tempfile::tempdir()?;
    let (host, inbox) = connected()?;
    let (mut store, pool) = Store::open(&dir.path().join("db")).await?;
    let root = store.init_backups(dir.path().join("b"), false).await?;
    let provider = Arc::new(KeyStore::File(dir.path().into()));
    let keys = Arc::new(crypto::Keys::new(&mut store.db, provider).await?);
    let (closing, closed) = watch::channel(false);
    let (updates, stream) = mpsc::channel(16);
    Ok(Fixture {
        runner: Runner {
            requests: mpsc::channel(1).0,
            root,
            keys,
            transient: HashMap::new(),
            host,
            store,
            active: HashMap::new(),
            retry_limit: Duration::ZERO,
            closing: closed,
        },
        pool,
        inbox,
        updates,
        _stream: stream,
        _dir: dir,
        _closing: closing,
    })
}

fn running(rotating: bool, cancelled: bool) -> Running {
    Running {
        rotating,
        before: None,
        cancel: watch::channel(false).0,
        preparing: None,
        plugin: "test".into(),
        cancelled,
    }
}

impl Fixture {
    async fn dispatched(&mut self) -> Test<Task> {
        self.runner.store.insert(&submission("test")).await?;
        Ok(self.runner.store.dequeue(false).await?.ok_or("empty")?)
    }
    async fn error(&self, id: i64) -> Test<(Option<String>, Option<String>)> {
        let sql = "SELECT error_code,error_message FROM tasks WHERE id=?";
        Ok(sqlx::query_as(sql).bind(id).fetch_one(&self.pool).await?)
    }
}

#[tokio::test]
async fn tasks_that_ended_while_preparing_are_ignored() -> Test {
    let mut f = fixture().await?;
    let row = "INSERT INTO connections(name,plugin,config,version) VALUES('db','test','{\"host\":\"a\"}',1)";
    sqlx::query(row).execute(&mut f.runner.store.db).await?;
    let task = Box::new(f.dispatched().await?);
    let id = task.summary.id;
    let mut ready = VecDeque::new();
    let failed = f.runner.prepared(task, Err(TaskError::Cipher), &mut ready);
    assert_eq!(failed.await, Ok(false));
    let snapshot = connections::Snapshot::read(&mut f.runner.store.db, 1).await?;
    let task = Box::new(f.dispatched().await?);
    f.runner
        .invoke_ready(task, Box::new(snapshot), &f.updates)
        .await?;
    assert!(ready.is_empty() && f.inbox.try_recv().is_err());
    assert_eq!(f.error(id).await?, (None, None));
    Ok(())
}

#[tokio::test]
async fn repeated_and_undeliverable_cancellation() -> Test {
    let mut f = fixture().await?;
    let id = f.dispatched().await?.summary.id;
    f.runner.active.insert(id, running(false, false));
    f.runner.cancel(id).await?;
    f.runner.cancel(id).await?;
    assert!(matches!(f.inbox.try_recv(),Ok(Command::Cancel(t)) if t==id.to_string()));
    assert!(f.inbox.try_recv().is_err());
    let id = f.dispatched().await?.summary.id;
    f.runner.active.insert(id, running(false, false));
    drop(f.inbox);
    assert_eq!(f.runner.cancel(id).await, Err(TaskError::Closed));
    Ok(())
}

#[tokio::test]
async fn tasks_that_cannot_start_are_failed() -> Test {
    let mut f = fixture().await?;
    let mut task = f.dispatched().await?;
    let id = task.summary.id;
    task.summary.action = "test_connection".into();
    f.runner.start(task, f.updates.clone()).await?;
    let code = f.error(id).await?.0;
    assert_eq!(code.as_deref(), Some("invalid_connection"));

    let task = f.dispatched().await?;
    let id = task.summary.id;
    drop(f.inbox);
    f.inbox = mpsc::unbounded_channel().1;
    f.runner.start(task, f.updates.clone()).await?;
    assert_eq!(f.error(id).await?.0.as_deref(), Some("closed"));
    let again = f.runner.finish(id, End::plain("succeeded")).await;
    assert_eq!(again, Err(TaskError::Storage));

    let mut task = f.dispatched().await?;
    task.backup_before = Some(1);
    sqlx::query("DROP TABLE backups")
        .execute(&mut f.runner.store.db)
        .await?;
    let started = f.runner.start(task, f.updates.clone()).await;
    assert_eq!(started, Err(TaskError::Storage));
    Ok(())
}

#[tokio::test]
async fn cancelled_rotation_that_succeeded_needs_a_decision() -> Test {
    let mut f = fixture().await?;
    let id = f.dispatched().await?.summary.id;
    let mut state = running(true, true);
    state.before = Some(Box::new(custos_protocol::BackupBefore {
        id: 41,
        summary: Value::Null,
    }));
    f.runner.active.insert(id, state);
    f.runner.complete(id, success(), false).await?;
    let (code, message) = f.error(id).await?;
    assert_eq!(code.as_deref(), Some("credential_pending"));
    assert!(message.is_some_and(|m| m.ends_with("自动备份编号为 41")));
    Ok(())
}

#[tokio::test]
async fn queued_file_tasks_are_checked_again() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (mut store, pool) = Store::open(&path).await?;
    sqlx::raw_sql(
        "INSERT INTO tasks(plugin,plugin_version,action,input,state,created_at,risk,backup_id)
         VALUES('test','0.1.0','run','\"x\"','queued',1,'caution',NULL),
               ('@core','1','backup.verify','{}','queued',1,'safe',99);",
    )
    .execute(&mut store.db)
    .await?;
    pool.close().await;
    store.db.close().await?;
    let (mut host, inbox) = fake()?;
    let client = Arc::get_mut(&mut host).and_then(|h| h.clients.get_mut("test"));
    let plugin = client.and_then(|c| Arc::get_mut(&mut c.plugin));
    plugin.ok_or("shared")?.manifest.actions[0].implements = Some("backup.restore/v1".into());
    let e = with_file(&path, host, None).await?;
    for (id, code) in [(1, "backup_invalid"), (2, "backup_error")] {
        assert_eq!(finished(&e, id).await?.error_code.as_deref(), Some(code));
    }
    drop(inbox);
    e.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn closed_and_damaged_engines_report_errors() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (host, _) = fake()?;
    let none = with_file(&path, host, Some(0)).await.err();
    assert!(none.is_some_and(|e| e.to_string() == TaskError::InvalidConcurrency.to_string()));
    let (host, mut rx) = fake()?;
    let e = with_file(&path, host, None).await?;
    let id = create(&e).await?;
    let c = call(&mut rx, id).await?;
    let (mut control, pool) = Store::open(&path).await?;
    sqlx::query("UPDATE tasks SET input='{'")
        .execute(&mut control.db)
        .await?;
    assert_eq!(e.get(id).await.err(), Some(TaskError::Storage));
    let _ = c.reply.send(success());
    drop((c.events, rx));
    e.shutdown().await?;
    assert_eq!(e.cancel(id).await, Err(TaskError::Closed));
    let late = e.create("test", "run", json!("x")).await;
    assert_eq!(late.err(), Some(TaskError::Closed));
    let before = e.backup_before("test", id, None).await;
    assert_eq!(before.err(), Some(TaskError::Storage));
    pool.close().await;
    control.db.close().await?;
    Ok(())
}

#[test]
fn every_plugin_error_has_a_code() {
    let invalid = Error::InvalidInput {
        path: "/x".into(),
        rule: "type".into(),
    };
    for (error, code) in [
        (Error::CancelTimeout, "cancel_timeout"),
        (Error::Exited, "exited"),
        (Error::Unknown, "unknown"),
        (invalid, "invalid_input"),
        (Error::Backoff, "backoff"),
        (Error::Startup, "startup"),
        (Error::InitializeTimeout, "initialize_timeout"),
        (Error::Mismatch, "mismatch"),
        (Error::Protocol, "protocol"),
        (Error::Duplicate, "duplicate"),
        (Error::Closed, "closed"),
    ] {
        let end = End::resolve(Err(error), false, false);
        assert_eq!(end.state, "failed");
        assert_eq!(end.error.map(|e| e.0).as_deref(), Some(code));
    }
}

#[tokio::test]
async fn view_failures_keep_their_kind() -> Test {
    let dir = tempfile::tempdir()?;
    let (mut host, mut rx) = connected()?;
    let client = Arc::get_mut(&mut host).and_then(|h| h.clients.get_mut("test"));
    let plugin = client.and_then(|c| Arc::get_mut(&mut c.plugin));
    plugin
        .ok_or("shared")?
        .manifest
        .views
        .push(custos_protocol::View {
            id: "live".into(),
            title: "live".into(),
            action: "test_connection".into(),
            refresh: 5,
        });
    let e = with_file(&dir.path().join("db"), host, None).await?;
    let mut big = input("big");
    big.config = json!({"host":"h".repeat(3 << 20)});
    let c = e.create_connection("test", big).await?;
    let large = json!({"n":"y".repeat(2 << 20)});
    let result = e.query_view("test", "live", c.id, large).await;
    assert!(matches!(result,Err(TaskError::InvalidInput{rule,..}) if rule.contains("4 MiB")));
    let lost = async {
        let received = rx.recv().await;
        matches!(received, Some(Command::Invoke(_)))
    };
    let query = e.query_view("test", "live", c.id, json!({}));
    let (result, received) = tokio::join!(query, lost);
    assert!(received);
    assert_eq!(result.err(), Some(TaskError::Closed));
    drop(rx);
    e.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn closed_host_preserves_due_schedule_at_startup_and_tick() -> Test {
    let mut f = fixture().await?;
    let now = 1_767_225_600_000_i64;
    f.runner.store.clock = Arc::new(move || (now, 0));
    sqlx::query(
        "INSERT INTO schedules(name,plugin,action,input,cron,zone,enabled,catch_up,next_at,created_at,updated_at)
         VALUES('due','test','run','\"x\"','0 0 * * *','UTC',1,0,?1,1,1)",
    )
    .bind(now)
    .execute(&mut f.runner.store.db)
    .await?;
    f.runner.host.begin_shutdown();
    let mut timer = f.runner.begin_schedules().await?;
    let state = "SELECT next_at,problem,(SELECT count(*) FROM tasks),(SELECT count(*) FROM schedule_runs) FROM schedules WHERE id=1";
    let read =
        || sqlx::query_as::<_, (Option<i64>, Option<String>, i64, i64)>(state).fetch_one(&f.pool);
    assert_eq!(read().await?, (Some(now), None, 0, 0));
    assert!(!f.runner.tick(&mut timer).await?);
    assert_eq!(read().await?, (Some(now), None, 0, 0));
    assert!(f.runner.active.is_empty());
    assert!(f.inbox.try_recv().is_err());
    Ok(())
}
