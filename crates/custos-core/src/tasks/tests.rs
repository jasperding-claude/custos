use super::*;
use crate::{Call, Client, Command, Plugin};
use custos_protocol::{LogLevel, LogParams, Manifest, RpcError};
use serde_json::json;
use tokio::time::timeout;

pub(super) type Test<T = ()> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub(super) type Inbox = mpsc::UnboundedReceiver<Command>;

pub(super) fn submission(plugin: &str) -> Submission {
    Submission {
        schedule: None,
        automatic: false,
        before: None,
        skipped: false,
        backup_id: None,
        plugin: plugin.into(),
        version: "0.1.0".into(),
        action: "run".into(),
        input: json!("x"),
        connection_id: None,
        credential: Default::default(),
        risk: Risk::Caution,
        title: "run".into(),
        preview: None,
        test: false,
        confirm: None,
    }
}

pub(super) fn fake() -> Test<(Arc<PluginHost>, Inbox)> {
    let (commands, inbox) = mpsc::unbounded_channel();
    let mut manifest = Manifest::parse(include_str!("../../../../plugins/echo/plugin.toml"))?;
    manifest.actions[0].id = "run".into();
    manifest.actions[0].risk = Risk::Caution;
    manifest.id = "test".into();
    let schema = jsonschema::validator_for(&json!({"type":"string"}))?;
    let plugin = Plugin {
        connection: None,
        inputs: Default::default(),
        manifest,
        entry: Default::default(),
        schemas: [("run".into(), schema)].into(),
    };
    let client = Client {
        plugin: Arc::new(plugin),
        commands,
        stderr: Default::default(),
    };
    Ok((
        Arc::new(PluginHost {
            clients: [("test".into(), client)].into(),
            errors: Default::default(),
            stop: watch::channel(false).0,
            next: 1.into(),
        }),
        inbox,
    ))
}

async fn create(e: &TaskEngine) -> Test<i64> {
    let t = e.create("test", "run", json!("private-input")).await?;
    assert_eq!(t.summary.state, "queued");
    assert!(!format!("{t:?}").contains("private-input"));
    Ok(t.summary.id)
}

async fn call(rx: &mut Inbox, id: i64) -> Test<Call> {
    let Some(Command::Invoke(c)) = rx.recv().await else {
        return Err("expected invoke".into());
    };
    assert_eq!(c.task_id, id.to_string());
    Ok(c)
}

fn success() -> Outcome {
    Ok(InvokeResult { output: json!(42) })
}
fn cancelled() -> Outcome {
    Err(Error::Action(RpcError {
        code: code::CANCELLED,
        message: "已中止".into(),
        data: None,
    }))
}

async fn finished(e: &TaskEngine, id: i64) -> Test<Task> {
    let mut sub = e.subscribe(0);
    loop {
        let ev = sub.next().await?;
        if ev.task_id == id
            && ev.kind == "state"
            && !matches!(ev.payload["state"].as_str(), Some("running" | "queued"))
        {
            let task = e.get(id).await?;
            assert_eq!(ev.payload["state"], task.summary.state);
            assert!(task.summary.ended_at.is_some());
            return Ok(task);
        }
    }
}

#[tokio::test]
async fn queue_and_races() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let (host, mut rx) = fake()?;
        let e = TaskEngine::open(&dir.path().join("db"), host, Some(1)).await?;
        for (p, a, v) in [
            ("bad", "run", json!("x")),
            ("test", "bad", json!("x")),
            ("test", "run", json!(1)),
        ] {
            assert!(e.create(p, a, v).await.is_err());
        }
        assert_eq!(e.max_event_id().await?, 0);
        assert_eq!(e.cancel(123).await, Err(TaskError::NotFound));
        let first = create(&e).await?;
        let second = create(&e).await?;
        let third = create(&e).await?;
        let last = create(&e).await?;
        assert_eq!(
            e.list(None, 2)
                .await?
                .iter()
                .map(|t| t.id)
                .collect::<Vec<_>>(),
            [last, third]
        );
        assert_eq!(e.list(Some(third), 2).await?[0].id, second);
        e.cancel(second).await?;
        assert_eq!(finished(&e, second).await?.summary.started_at, None);
        assert_eq!(e.events(second, 0, 10).await?.len(), 2);
        let c = call(&mut rx, first).await?;
        assert!(rx.try_recv().is_err());
        c.reply.send(success()).map_err(|_| "reply")?;
        drop(c.events);
        call(&mut rx, third)
            .await?
            .reply
            .send(cancelled())
            .map_err(|_| "reply")?;
        assert_eq!(
            finished(&e, third).await?.error_code.as_deref(),
            Some("-32001")
        );
        call(&mut rx, last)
            .await?
            .reply
            .send(success())
            .map_err(|_| "reply")?;
        assert_eq!(finished(&e, last).await?.result, Some(json!(42)));
        for (outcome, state) in [
            (success(), "succeeded"),
            (cancelled(), "cancelled"),
            (Err(Error::CancelTimeout), "failed"),
        ] {
            let id = create(&e).await?;
            e.cancel(id).await?;
            let c = call(&mut rx, id).await?;
            assert!(matches!(rx.recv().await,Some(Command::Cancel(t)) if t==id.to_string()));
            c.reply.send(outcome).map_err(|_| "reply")?;
            drop(c.events);
            let task = finished(&e, id).await?;
            assert_eq!(task.summary.state, state);
            if state == "failed" {
                assert_eq!(task.error_code.as_deref(), Some("cancel_timeout"));
            }
            assert_eq!(e.cancel(id).await, Err(TaskError::Finished));
            assert_eq!(e.events(id, 0, 10).await?.len(), 3);
        }
        let id = create(&e).await?;
        let c = call(&mut rx, id).await?;
        let (cancel, ()) = tokio::join!(e.cancel(id), async {
            drop(c.events);
            let _ = c.reply.send(success());
        });
        assert!(matches!(cancel, Ok(()) | Err(TaskError::Finished)));
        assert_eq!(finished(&e, id).await?.summary.state, "succeeded");
        assert_eq!(e.events(id, 0, 5).await?.len(), 3);
        drop(rx);
        e.shutdown().await?;
        Ok(())
    })
    .await?
}

fn log(id: i64, n: i64) -> Event {
    Event::Log(LogParams {
        task_id: id.to_string(),
        level: LogLevel::Info,
        message: n.to_string(),
    })
}

#[tokio::test]
async fn reconnect_and_slow_reader() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let (host, mut rx) = fake()?;
        let e = TaskEngine::open(&dir.path().join("db"), host, None).await?;
        let mut slow = e.subscribe(0);
        let id = create(&e).await?;
        let c = call(&mut rx, id).await?;
        assert_eq!(slow.next().await?.id, 1);
        const N: i64 = 1024;
        let produce = async {
            for i in 0..N {
                c.events.send(log(id, i)).await.map_err(|_| "event")?;
            }
            c.reply.send(success()).map_err(|_| "reply")?;
            drop(c.events);
            Test::Ok(())
        };
        let consume = async {
            let mut cursor = 0;
            while cursor < N + 3 {
                let mut sub = e.subscribe(cursor);
                for _ in 0..(cursor * 13 % 37 + 1).min(N + 3 - cursor) {
                    let ev = sub.next().await?;
                    cursor += 1;
                    assert_eq!(ev.id, cursor);
                    if (3..N + 3).contains(&cursor) {
                        assert_eq!(ev.payload["message"], (cursor - 3).to_string());
                    }
                    if cursor == N + 3 {
                        assert_eq!(ev.payload["state"], "succeeded");
                    }
                }
            }
            Test::Ok(())
        };
        let (a, b) = tokio::join!(produce, consume);
        a?;
        b?;
        assert_eq!(e.max_event_id().await?, N + 3);
        assert_eq!(e.get(id).await?.summary.state, "succeeded");
        assert_eq!(slow.next().await?.id, 2);
        assert_eq!(e.events(id, 50, 2).await?[1].id, 52);
        drop(rx);
        e.shutdown().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn recovery_and_shutdown() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let (mut store, pool) = Store::open(&path).await?;
        for p in ["test", "missing", "test", "test", "test", "test", "test"] {
            store.insert(&submission(p)).await?;
        }
        store.dequeue(false).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["db", "db-wal", "db-shm"] {
                assert_eq!(
                    dir.path().join(name).metadata()?.permissions().mode() & 0o777,
                    0o600
                );
            }
        }
        pool.close().await;
        store.db.close().await?;
        let (host, mut rx) = fake()?;
        let mut stop = host.stop.subscribe();
        let e = TaskEngine::open(&path, host, None).await?;
        assert_eq!(e.get(1).await?.summary.state, "interrupted");
        assert_eq!(e.events(1, 0, 5).await?[2].payload["state"], "interrupted");
        assert_eq!(finished(&e, 2).await?.summary.state, "failed");
        let mut calls = Vec::new();
        for id in 3..=6 {
            calls.push(call(&mut rx, id).await?);
        }
        assert_eq!(e.get(7).await?.summary.state, "queued");
        e.cancel(6).await?;
        let cleanup = async move {
            stop.changed().await?;
            for (c, outcome) in
                calls
                    .into_iter()
                    .zip([success(), cancelled(), Err(Error::Closed), cancelled()])
            {
                c.reply.send(outcome).map_err(|_| "reply")?;
            }
            drop(rx);
            Test::Ok(())
        };
        let (a, b) = tokio::join!(e.shutdown(), cleanup);
        a?;
        b?;
        let (host, mut rx) = fake()?;
        let e = TaskEngine::open(&path, host, Some(1)).await?;
        let c = call(&mut rx, 7).await?;
        for (id, state) in (3..=6).zip(["succeeded", "interrupted", "interrupted", "cancelled"]) {
            assert_eq!(e.get(id).await?.summary.state, state);
            assert_eq!(e.events(id, 0, 10).await?.len(), 3);
        }
        drop(c);
        drop(rx);
        e.shutdown().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn write_failure_releases_producer() -> Test {
    timeout(Duration::from_secs(30),async{
        let dir=tempfile::tempdir()?;
        let path=dir.path().join("db");
        let (mut store,pool)=Store::open(&path).await?;
        sqlx::query("CREATE TRIGGER fail BEFORE INSERT ON events WHEN NEW.kind='log' BEGIN SELECT RAISE(ABORT,'full'); END").execute(&mut store.db).await?;
        pool.close().await;
        store.db.close().await?;
        let (host,mut rx)=fake()?;
        let e=TaskEngine::open_with_retry(&path,host,Some(1),Duration::from_millis(300)).await?;
        let id=create(&e).await?;
        let c=call(&mut rx,id).await?;
        while c.events.send(log(id,1)).await.is_ok(){}
        drop(rx);
        assert_eq!(e.get(id).await?.summary.state,"running");
        assert_eq!(e.max_event_id().await?,2);
        assert!(create(&e).await.is_err());
        assert!(matches!(e.subscribe(2).next().await,Err(TaskError::Storage)));
        assert_eq!(e.wait_stopped().await,Err(TaskError::Storage));
        assert_eq!(e.shutdown().await,Err(TaskError::Storage));
        Ok(())
    }).await?
}

#[tokio::test]
async fn cancel_at_dequeue() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let (host, mut rx) = fake()?;
        let e = TaskEngine::open(&dir.path().join("db"), host, Some(1)).await?;
        for _ in 0..12 {
            let a = create(&e).await?;
            let b = create(&e).await?;
            let c = call(&mut rx, a).await?;
            let ((), result) = tokio::join!(
                async {
                    drop(c.events);
                    let _ = c.reply.send(success());
                },
                e.cancel(b)
            );
            result?;
            if e.get(b).await?.summary.started_at.is_some() {
                let c = call(&mut rx, b).await?;
                assert!(matches!(rx.recv().await,Some(Command::Cancel(id)) if id==b.to_string()));
                let _ = c.reply.send(cancelled());
            } else {
                assert_eq!(e.events(b, 0, 10).await?.len(), 2);
                assert!(rx.try_recv().is_err());
            }
            assert_eq!(finished(&e, b).await?.summary.state, "cancelled");
        }
        drop(rx);
        e.shutdown().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn failed_state_event_rolls_back_task() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let (mut store, pool) = Store::open(&dir.path().join("db")).await?;
        sqlx::query(
            "CREATE TRIGGER fail BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'full'); END",
        )
        .execute(&mut store.db)
        .await?;
        assert!(matches!(
            store.insert(&submission("test")).await,
            Err(TaskError::Storage)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM tasks")
                .fetch_one(&mut store.db)
                .await?,
            0
        );
        pool.close().await;
        store.db.close().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn plugin_failures_are_isolated() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let (mut host, mut rx) = fake()?;
        let (mut other, mut healthy) = fake()?;
        let client = Arc::get_mut(&mut other)
            .ok_or("shared")?
            .clients
            .remove("test")
            .ok_or("client")?;
        Arc::get_mut(&mut host)
            .ok_or("shared")?
            .clients
            .insert("healthy".into(), client);
        let e = TaskEngine::open(&dir.path().join("db"), host, Some(2)).await?;
        let good = e.create("healthy", "run", json!("x")).await?.summary.id;
        let running = call(&mut healthy, good).await?;
        for (error, code) in [(Error::Exited, "exited"), (Error::Backoff, "backoff")] {
            let id = create(&e).await?;
            let _ = call(&mut rx, id).await?.reply.send(Err(error));
            let task = finished(&e, id).await?;
            assert_eq!(task.summary.state, "failed");
            assert_eq!(task.error_code.as_deref(), Some(code));
        }
        let _ = running.reply.send(success());
        drop(running.events);
        assert_eq!(finished(&e, good).await?.summary.state, "succeeded");
        drop((rx, healthy));
        e.shutdown().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn transient_failure_preserves_events_and_result() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir=tempfile::tempdir()?;
        let path=dir.path().join("db");
        let (mut control,pool)=Store::open(&path).await?;
        let (host,mut rx)=fake()?;
        let e=TaskEngine::open(&path,host,None).await?;
        let id=create(&e).await?;
        let c=call(&mut rx,id).await?;
        sqlx::query("CREATE TRIGGER fail BEFORE INSERT ON events WHEN NEW.kind='log' AND json_extract(NEW.payload,'$.message')='10' BEGIN SELECT RAISE(ABORT,'full'); END").execute(&mut control.db).await?;
        for i in 0..64 { c.events.send(log(id,i)).await.map_err(|_|"event")?; }
        let _=c.reply.send(success());
        drop(c.events);
        let mut signal=e.signal.clone();
        signal.wait_for(|s| *s==Status::Retrying).await?;
        assert_eq!(e.max_event_id().await?,2);
        sqlx::query("DROP TRIGGER fail").execute(&mut control.db).await?;
        assert_eq!(finished(&e,id).await?.result,Some(json!(42)));
        let events=e.events(id,0,100).await?;
        assert_eq!(events.len(),67);
        for (i,event) in events[2..66].iter().enumerate(){
            assert_eq!(event.payload["message"],i.to_string());
            assert_eq!(event.id,i as i64+3);
        }
        assert_eq!(events[66].payload["state"],"succeeded");
        drop(rx);
        e.shutdown().await?;
        pool.close().await;
        control.db.close().await?;
        Ok(())
    }).await?
}

#[tokio::test]
async fn caller_write_errors_are_local() -> Test {
    timeout(Duration::from_secs(30),async{
        let dir=tempfile::tempdir()?;
        let path=dir.path().join("db");
        let (mut control,pool)=Store::open(&path).await?;
        let (host,mut rx)=fake()?;
        let e=TaskEngine::open(&path,host,Some(1)).await?;
        let a=create(&e).await?;
        let c=call(&mut rx,a).await?;
        let b=create(&e).await?;
        sqlx::query("CREATE TRIGGER fail BEFORE INSERT ON events WHEN NEW.task_id!=1 BEGIN SELECT RAISE(ABORT,'full'); END").execute(&mut control.db).await?;
        assert_eq!(e.create("test","run",json!("x")).await.err(),Some(TaskError::Storage));
        assert_eq!(e.cancel(b).await,Err(TaskError::Storage));
        assert_eq!(e.get(b).await?.summary.state,"queued");
        assert_eq!(e.list(None,10).await?.len(),2);
        sqlx::query("DROP TRIGGER fail").execute(&mut control.db).await?;
        e.cancel(b).await?;
        let _=c.reply.send(success());
        drop(c.events);
        assert_eq!(finished(&e,a).await?.summary.state,"succeeded");
        drop(rx);
        e.shutdown().await?;
        e.wait_stopped().await?;
        pool.close().await;
        control.db.close().await?;
        Ok(())
    }).await?
}

#[tokio::test]
async fn validation_details_exclude_values() -> Test {
    timeout(Duration::from_secs(30),async{
        let dir=tempfile::tempdir()?;
        let (mut host,rx)=fake()?;
        let client=Arc::get_mut(&mut host).ok_or("shared")?.clients.get_mut("test").ok_or("client")?;
        Arc::get_mut(&mut client.plugin).ok_or("plugin")?.schemas.insert("nested".into(),jsonschema::validator_for(&json!({"properties":{"count":{"type":"integer"}}}))?);
        let e=TaskEngine::open(&dir.path().join("db"),host,None).await?;
        let err=e.create("test","nested",json!({"count":"private-value"})).await.err().ok_or("accepted")?;
        assert_eq!(err,TaskError::InvalidInput{path:"/count".into(),rule:"type".into()});
        assert!(!format!("{err:?} {err}").contains("private-value"));
        assert!(matches!(e.create("test","run",json!("\n".repeat(2*1024*1024))).await,Err(TaskError::InvalidInput{path,rule}) if path.is_empty() && rule.contains("4 MiB")));
        assert_eq!(e.max_event_id().await?,0);
        drop(rx);
        e.shutdown().await?;
        Ok(())
    }).await?
}

#[tokio::test]
async fn retry_state_transitions_and_interrupt_wait() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let (mut control, pool) = Store::open(&path).await?;
        let (host, mut rx) = fake()?;
        let e = TaskEngine::open(&path, host, Some(1)).await?;
        let mut signal = e.signal.clone();
        let fail =
            "CREATE TRIGGER fail BEFORE UPDATE ON tasks BEGIN SELECT RAISE(ABORT,'full'); END";
        sqlx::query(fail).execute(&mut control.db).await?;
        let id = create(&e).await?;
        signal.wait_for(|s| *s == Status::Retrying).await?;
        assert_eq!(e.get(id).await?.summary.state, "queued");
        sqlx::query("DROP TRIGGER fail")
            .execute(&mut control.db)
            .await?;
        let c = call(&mut rx, id).await?;
        sqlx::query(fail).execute(&mut control.db).await?;
        let _ = c.reply.send(success());
        drop(c.events);
        signal.wait_for(|s| *s == Status::Retrying).await?;
        assert_eq!(e.get(id).await?.summary.state, "running");
        sqlx::query("DROP TRIGGER fail")
            .execute(&mut control.db)
            .await?;
        assert_eq!(finished(&e, id).await?.result, Some(json!(42)));
        assert_eq!(e.events(id, 0, 10).await?.len(), 3);
        sqlx::query(fail).execute(&mut control.db).await?;
        create(&e).await?;
        signal.wait_for(|s| *s == Status::Retrying).await?;
        drop(rx);
        assert_eq!(e.shutdown().await, Err(TaskError::Storage));
        pool.close().await;
        control.db.close().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn presets() -> Test {
    timeout(Duration::from_secs(30), async {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        {
            custos_platform::prepare_database(&path)?;
            let mut db=sqlx::SqliteConnection::connect_with(&sqlx::sqlite::SqliteConnectOptions::new().filename(&path)).await?;
            sqlx::raw_sql(include_str!("001.sql")).execute(&mut db).await?;
            sqlx::query("INSERT INTO tasks(plugin,plugin_version,action,input,state,created_at) VALUES('old','1','gone','{}','queued',0)").execute(&mut db).await?;
            db.close().await?;
        }
        let (host, rx) = fake()?;
        let e = TaskEngine::open(&path, host, None).await?;
        assert_eq!(e.get(1).await?.summary.plugin, "old");

        let first = e
            .create_preset(" 机房 ", "test", "run", json!("private-input"))
            .await?;
        assert!(!format!("{first:?}").contains("private-input"));
        let id = first.summary.id;
        assert_eq!(
            (first.summary.name.as_str(), first.summary.version),
            ("机房", 1)
        );
        assert_eq!(e.presets().await?, [first.summary]);
        assert_eq!(e.preset(id).await?.input, json!("private-input"));

        let failed = |r: Result<Preset>| r.err();
        let create = |name: &str, action: &'static str, input| {
            let (name, e) = (name.to_owned(), &e);
            async move { e.create_preset(&name, "test", action, input).await }
        };
        assert_eq!(
            failed(create("机房", "run", json!("x")).await),
            Some(TaskError::PresetExists)
        );
        assert_eq!(
            failed(create("a", "gone", json!("x")).await),
            Some(TaskError::Unknown)
        );
        assert!(matches!(
            failed(create("a", "run", json!(1)).await),
            Some(TaskError::InvalidInput { .. })
        ));
        let long = "长".repeat(101);
        for name in ["", "  ", "a\nb", &long] {
            assert_eq!(
                failed(create(name, "run", json!("x")).await),
                Some(TaskError::PresetName)
            );
        }
        let other = create("备用", "run", json!("y")).await?.summary.id;

        assert_eq!(
            failed(e.update_preset(id, 1, "备用", json!("x")).await),
            Some(TaskError::PresetExists)
        );
        let updated = e.update_preset(id, 1, "机房", json!("new")).await?;
        assert_eq!((updated.summary.version, updated.input), (2, json!("new")));
        assert_eq!(
            failed(e.update_preset(id, 1, "机房", json!("lost")).await),
            Some(TaskError::PresetConflict)
        );
        assert_eq!(e.delete_preset(id, 1).await, Err(TaskError::PresetConflict));
        assert_eq!(e.preset(id).await?.input, json!("new"));

        e.delete_preset(id, 2).await?;
        assert_eq!(e.delete_preset(id, 2).await, Err(TaskError::PresetNotFound));
        assert_eq!(failed(e.preset(id).await), Some(TaskError::PresetNotFound));
        assert_eq!(e.presets().await?.len(), 1);
        drop(rx);
        e.shutdown().await?;

        let (host, rx) = fake()?;
        let e = TaskEngine::open(&path, host, None).await?;
        assert_eq!(e.presets().await?[0].id, other);
        assert_eq!(
            e.create_preset("机房", "test", "run", json!("z"))
                .await?
                .summary
                .id,
            other + 1
        );
        drop(rx);
        e.shutdown().await?;
        Ok(())
    })
    .await?
}

pub(super) async fn with_file(
    path: &Path,
    host: Arc<PluginHost>,
    limit: Option<usize>,
) -> Test<TaskEngine> {
    let dir = path.parent().ok_or("missing parent")?;
    Ok(TaskEngine::open_with_keys(path, host, limit, Arc::new(KeyStore::File(dir.into()))).await?)
}

pub(super) fn connected() -> Test<(Arc<PluginHost>, Inbox)> {
    let (mut host, inbox) = fake()?;
    let client = Arc::get_mut(&mut host)
        .ok_or("shared")?
        .clients
        .get_mut("test")
        .ok_or("missing")?;
    let plugin = Arc::get_mut(&mut client.plugin).ok_or("shared")?;
    plugin.connection = Some(crate::load::ConnectionSchema::compile(
        serde_json::from_str(include_str!(
            "../../../../plugins/echo/schemas/connection.json"
        ))?,
    )?);
    plugin.schemas.insert(
        "test_connection".into(),
        jsonschema::validator_for(&json!({"type":"object"}))?,
    );
    Ok((host, inbox))
}

pub(super) fn input(name: &str) -> ConnectionInput {
    ConnectionInput {
        metrics_enabled: None,
        environment: Some("test".into()),
        name: name.into(),
        config: json!({"host":name}),
        secrets: [(
            "password".into(),
            Some(custos_protocol::Secret::new(format!("secret-{name}"))),
        )]
        .into(),
    }
}

#[tokio::test]
async fn updates_while_queued_and_recovery() -> Test {
    timeout(Duration::from_secs(15), exercise_connections()).await?
}
async fn exercise_connections() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (mut host, mut rx) = connected()?;
    let (mut other, _) = connected()?;
    let client = Arc::get_mut(&mut other)
        .ok_or("shared")?
        .clients
        .remove("test")
        .ok_or("missing")?;
    Arc::get_mut(&mut host)
        .ok_or("shared")?
        .clients
        .insert("other".into(), client);
    let engine = with_file(&path, host, Some(1)).await?;
    let c = engine.create_connection("test", input("before")).await?;
    let blocker = call(&mut rx, create(&engine).await?).await?;
    reject_mismatched_connections(&engine, &c).await?;
    let queued = engine.test_saved(c.id).await?.summary;
    assert_eq!(engine.active_counts().await?, (1, 1));
    assert_eq!(queued.connection_name.as_deref(), Some("before"));
    assert!(
        matches!(engine.delete_connection(c.id,1).await,Err(TaskError::Referenced{tasks,..}) if tasks==[queued.id])
    );
    let (a, b) = tokio::join!(
        engine.update_connection(c.id, 1, input("after")),
        engine.update_connection(c.id, 1, input("after"))
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err(TaskError::ConnectionConflict)) | (Err(TaskError::ConnectionConflict), Ok(_))
    ));
    blocker.reply.send(success()).map_err(|_| "reply")?;
    drop(blocker.events);
    let run = call(&mut rx, queued.id).await?;
    let wire: Value = serde_json::from_slice(run.message.expose())?;
    let p = &wire["params"];
    assert_eq!(p["connection"]["name"], "after");
    assert!(p["connection"]["secrets"]["password"] == "secret-after");
    let lost = engine
        .test_unsaved("test", input("memory"))
        .await?
        .summary
        .id;
    let shutdown = engine.shutdown();
    let finish = async {
        while !*engine.stop.borrow() {
            tokio::task::yield_now().await;
        }
        drop(run);
        drop(rx);
    };
    let (result, ()) = tokio::join!(shutdown, finish);
    result?;
    let (host, mut rx) = connected()?;
    let engine = with_file(&path, host, None).await?;
    let old = engine.get(lost).await?;
    assert_eq!(old.summary.state, "interrupted");
    assert_eq!(old.error_code.as_deref(), Some("unsaved_connection_lost"));
    assert!(rx.try_recv().is_err());
    drop(rx);
    engine.shutdown().await?;
    Test::Ok(())
}

#[tokio::test]
async fn missing_or_replaced_key_does_not_disable_other_tasks() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let file = dir.path().join("master.key");
    let (host, rx) = connected()?;
    let e = with_file(&path, host, None).await?;
    e.create_connection("test", input("host")).await?;
    drop(rx);
    e.shutdown().await?;
    std::fs::rename(&file, dir.path().join("backup"))?;
    let (host, mut rx) = connected()?;
    let e = with_file(&path, host, None).await?;
    for code in ["master_key_missing", "master_key_mismatch"] {
        let id = e.test_saved(1).await?.summary.id;
        let task = finished(&e, id).await?;
        assert_eq!(task.summary.state, "failed");
        assert_eq!(task.error_code.as_deref(), Some(code));
        let normal = create(&e).await?;
        call(&mut rx, normal)
            .await?
            .reply
            .send(success())
            .map_err(|_| "reply")?;
        assert_eq!(finished(&e, normal).await?.summary.state, "succeeded");
        if !file.exists() {
            assert_eq!(code, "master_key_missing");
            KeyStore::File(dir.path().into())
                .create("", &custos_platform::MasterKey::new([17; 32]))?;
        }
    }
    drop(rx);
    e.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn upgrade_two_preserves_tasks_and_presets() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    custos_platform::prepare_database(&path)?;
    let mut db = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&path),
    )
    .await?;
    for script in [
        include_str!("001.sql"),
        include_str!("002.sql"),
        r#"
        INSERT INTO tasks VALUES(7,'old','1','check','{"old":true}','succeeded','42',NULL,NULL,1,2,3);
        INSERT INTO presets VALUES(9,'old','old','check','{"x":1}',4,2,3);
    "#,
    ] {
        sqlx::raw_sql(script).execute(&mut db).await?;
    }
    db.close().await?;
    let (host, rx) = fake()?;
    let e = with_file(&path, host, None).await?;
    let t = e.get(7).await?;
    assert_eq!(t.input, json!({"old":true}));
    assert_eq!(t.result, Some(json!(42)));
    assert_eq!(t.summary.connection_id, None);
    let p = e.preset(9).await?;
    assert_eq!(p.summary.version, 4);
    assert_eq!(p.input, json!({"x":1}));
    assert_eq!(p.summary.connection_id, None);
    drop(rx);
    e.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn damaged_or_missing_connection_fails_without_invoking_plugin() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (host, rx) = connected()?;
    let engine = with_file(&path, host, None).await?;
    engine.create_connection("test", input("first")).await?;
    engine.create_connection("test", input("second")).await?;
    drop(rx);
    engine.shutdown().await?;
    let (mut store, pool) = Store::open(&path).await?;
    sqlx::raw_sql("UPDATE connection_secrets SET (nonce,ciphertext)=
        (SELECT nonce,ciphertext FROM connection_secrets WHERE connection_id=1) WHERE connection_id=2;
        INSERT INTO tasks(plugin,plugin_version,action,input,state,created_at,connection_id)
        VALUES ('test','0.1.0','test_connection','{}','queued',0,999);").execute(&mut store.db).await?;
    store.db.close().await?;
    pool.close().await;
    let (host, mut rx) = connected()?;
    let engine = with_file(&path, host, None).await?;
    let id = engine.test_saved(2).await?.summary.id;
    for (id, code) in [(1, "connection_not_found"), (id, "credential_error")] {
        let t = timeout(Duration::from_secs(10), finished(&engine, id)).await??;
        assert_eq!(t.summary.state, "failed");
        assert_eq!(t.error_code.as_deref(), Some(code));
    }
    assert!(rx.try_recv().is_err());
    drop(rx);
    engine.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn oversized_connection_error_omits_values() -> Test {
    let (host, mut rx) = connected()?;
    let p = InvokeParams {
        workspace: None,
        artifacts: vec![],
        backup_before: None,
        action: "test_connection".into(),
        task_id: "large".into(),
        input: json!({}),
        connection: json!({"secrets":{"password":"private-encoding".repeat(300000)}}),
    };
    let error = host
        .invoke("test", p, mpsc::channel(1).0)
        .await
        .err()
        .ok_or("accepted")?;
    assert!(matches!(error, Error::InvalidInput { .. }));
    assert!(!format!("{error:?} {error}").contains("private-encoding"));
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn plugin_receives_current_and_staged_values() -> Test {
    let (host, mut rx) = connected()?;
    let data: Credentials = serde_json::from_value(json!({
        "id":9,"name":"db","config":{"host":"local"},
        "secrets":{"password":"original-password"},
        "staged":{"password":"future-password"}
    }))?;
    let params = InvokeParams {
        workspace: None,
        artifacts: vec![],
        backup_before: None,
        task_id: "1".into(),
        action: "test_connection".into(),
        input: json!({}),
        connection: crate::redact::wire(&data),
    };
    let (reply, _guard) = host
        .enqueue("test", params, mpsc::channel(1).0, None)
        .await?;
    let invoke = call(&mut rx, 1).await?;
    let wire: Value = serde_json::from_slice(invoke.message.expose())?;
    let received: Credentials = serde_json::from_value(wire["params"]["connection"].clone())?;
    assert!(received.secrets["password"].expose() == "original-password");
    assert!(received.staged.ok_or("missing staged")?["password"].expose() == "future-password");
    invoke.reply.send(success()).map_err(|_| "reply")?;
    reply.await??;
    Ok(())
}

struct BlockedProvider {
    started: tokio::sync::Notify,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}
impl KeyProvider for BlockedProvider {
    fn read(&self, _: &str) -> std::result::Result<Option<custos_platform::MasterKey>, KeyError> {
        self.started.notify_one();
        let _ = self
            .release
            .lock()
            .map_err(|_| KeyError::Unavailable)?
            .recv_timeout(Duration::from_secs(20));
        Err(KeyError::Unavailable)
    }
    fn create(&self, _: &str, _: &custos_platform::MasterKey) -> std::result::Result<(), KeyError> {
        Err(KeyError::Unavailable)
    }
}

#[tokio::test]
async fn blocked_key_does_not_block_work_cancel_or_shutdown() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (host, rx) = connected()?;
    let e = with_file(&path, host, None).await?;
    e.create_connection("test", input("one")).await?;
    drop(rx);
    e.shutdown().await?;
    let (release, gate) = std::sync::mpsc::channel();
    let provider = Arc::new(BlockedProvider {
        started: Default::default(),
        release: std::sync::Mutex::new(gate),
    });
    let (host, mut rx) = connected()?;
    let e = TaskEngine::open_with_keys(&path, host, Some(1), provider.clone()).await?;
    let outcome = timeout(Duration::from_secs(30), async {
        let first = e.test_saved(1).await?.summary.id;
        provider.started.notified().await;
        let second = e.test_saved(1).await?.summary.id;
        let normal = create(&e).await?;
        call(&mut rx, normal)
            .await?
            .reply
            .send(success())
            .map_err(|_| "reply")?;
        assert_eq!(finished(&e, normal).await?.summary.state, "succeeded");
        assert_eq!(e.connections().await?.len(), 1);
        e.cancel(first).await?;
        assert_eq!(e.get(first).await?.summary.state, "cancelled");
        let mut sub = e.subscribe(0);
        loop {
            let event = sub.next().await?;
            if event.task_id == second && event.payload["state"] == "running" {
                break;
            }
        }
        assert!(rx.try_recv().is_err());
        drop(rx);
        e.shutdown().await?;
        Test::Ok(second)
    })
    .await;
    release.send(())?;
    let second = outcome??;
    let (mut store, pool) = Store::open(&path).await?;
    let state: String = sqlx::query_scalar("SELECT state FROM tasks WHERE id=?")
        .bind(second)
        .fetch_one(&mut store.db)
        .await?;
    assert_eq!(state, "interrupted");
    store.db.close().await?;
    pool.close().await;
    Ok(())
}

mod audit_confirm;
mod credentials;
mod runner;

#[tokio::test]
async fn changing_only_environment_is_versioned_and_audited() -> Test {
    let dir = tempfile::tempdir()?;
    let (host, _) = connected()?;
    let engine = with_file(&dir.path().join("db"), host, None).await?;
    let old = engine.create_connection("test", input("demo")).await?;
    let mut changes = input("demo");
    changes.environment = Some("production".into());
    changes.secrets.clear();
    let saved = engine
        .update_connection(old.id, old.version, changes)
        .await?;
    assert_eq!(saved.environment, "production");
    assert_eq!(saved.version, old.version + 1);
    let records = engine
        .audit(&AuditFilter {
            connection_id: Some(old.id),
            event: Some("connection.updated".into()),
            ..Default::default()
        })
        .await?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].detail, "version 2");
    engine.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn live_queries() -> Test {
    timeout(Duration::from_secs(75), exercise_views()).await?
}

async fn exercise_views() -> Test {
    let dir = tempfile::tempdir()?;
    let (mut host, mut rx) = connected()?;
    let client = Arc::get_mut(&mut host)
        .ok_or("shared")?
        .clients
        .get_mut("test")
        .ok_or("missing")?;
    let m = &mut Arc::get_mut(&mut client.plugin).ok_or("shared")?.manifest;
    for name in ["test_connection", "crash", "run", "count"] {
        m.views.push(custos_protocol::View {
            id: format!("v-{name}"),
            title: name.into(),
            action: name.into(),
            refresh: 5,
        });
    }
    let engine = Arc::new(with_file(&dir.path().join("db"), host, Some(1)).await?);
    let c = engine.create_connection("test", input("first")).await?;
    for name in ["test_connection", "crash", "v-crash", "v-run", "v-count"] {
        assert!(matches!(
            engine.query_view("test", name, c.id, json!({})).await,
            Err(TaskError::Unknown)
        ));
    }
    let view = "v-test_connection";
    assert!(matches!(
        engine.query_view("test", view, c.id, json!("bad")).await,
        Err(TaskError::InvalidInput { .. })
    ));
    let run = |n| {
        let e = engine.clone();
        tokio::spawn(async move { e.query_view("test", view, c.id, json!({"n":n})).await })
    };
    shared_view(&engine, &mut rx, &run).await?;
    concurrent_views(&engine, &mut rx, &run, &c).await?;
    let slow = run(6);
    let Some(Command::Invoke(hang)) = rx.recv().await else {
        return Err("invoke".into());
    };
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    assert!(matches!(slow.await?, Err(TaskError::ViewTimeout)));
    assert!(matches!(rx.recv().await,Some(Command::Abandon(id)) if id==hang.id));
    tokio::time::resume();
    let last = run(7);
    let Some(Command::Invoke(_last)) = rx.recv().await else {
        return Err("invoke".into());
    };
    engine.stop.send_replace(true);
    assert!(matches!(last.await?, Err(TaskError::Closed)));
    drop(rx);
    engine.shutdown().await?;
    Ok(())
}

mod schedules;

mod rotation;

pub(super) fn collecting() -> Test<(Arc<PluginHost>, Inbox)> {
    let (mut host, inbox) = connected()?;
    let client = Arc::get_mut(&mut host)
        .ok_or("shared")?
        .clients
        .get_mut("test")
        .ok_or("missing")?;
    Arc::get_mut(&mut client.plugin)
        .ok_or("shared")?
        .manifest
        .metrics = Some("test_connection".into());
    Ok((host, inbox))
}

#[tokio::test]
async fn metrics_outside_queue_and_auth_pause() -> Test {
    timeout(Duration::from_secs(45), async {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let (host, mut rx) = collecting()?;
        let e = with_file(&path, host, Some(1)).await?;
        let task = call(&mut rx, create(&e).await?).await?;
        let mut off = input("off");
        off.metrics_enabled = Some(false);
        let disabled = e.create_connection("test", off).await?;
        assert!(!disabled.metrics_enabled);
        let c = e.create_connection("test", input("on")).await?;
        let before = e.audit(&AuditFilter::default()).await?.len();
        let Some(Command::Invoke(sample)) = rx.recv().await else {
            return Err("missing sample".into());
        };
        assert!(sample.task_id.starts_with("metric-"));
        assert!(sample.view.is_some());
        sample.events.send(log(0, 1)).await?;
        sample
            .reply
            .send(Err(Error::Action(RpcError {
                code: code::AUTH_FAILED,
                message: "denied".into(),
                data: None,
            })))
            .map_err(|_| "reply")?;
        drop(sample.events);
        loop {
            if serde_json::to_value(e.metrics(c.id, 1).await?)?["auth_failed"] == true {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(e.list(None, 10).await?.len(), 1);
        assert_eq!(e.audit(&AuditFilter::default()).await?.len(), before);
        assert_eq!(e.max_event_id().await?, 2);
        task.reply.send(success()).map_err(|_| "reply")?;
        drop(task.events);
        drop(rx);
        e.shutdown().await?;

        let (host, mut rx) = collecting()?;
        let e = with_file(&path, host, None).await?;
        assert_eq!(
            serde_json::to_value(e.metrics(c.id, 1).await?)?["auth_failed"],
            true
        );
        e.delete_connection(c.id, c.version).await?;
        assert!(matches!(
            e.metrics(c.id, 1).await,
            Err(TaskError::ConnectionMissing)
        ));
        let mut changed = input("now-on");
        changed.metrics_enabled = Some(true);
        e.update_connection(disabled.id, disabled.version, changed)
            .await?;
        let Some(Command::Invoke(sample)) = rx.recv().await else {
            return Err("missing sample".into());
        };
        sample
            .reply
            .send(Ok(InvokeResult {
                output: json!({"metrics":[{"id":"a","title":"数量","unit":"个","value":42}]}),
            }))
            .map_err(|_| "reply")?;
        drop(sample.events);
        loop {
            let result = serde_json::to_value(e.metrics(disabled.id, 1).await?)?;
            if result["series"][0]["points"][0][1] == 42.0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM samples WHERE cid=?")
                .bind(c.id)
                .fetch_one(e.history.as_ref().ok_or("history")?)
                .await?,
            0
        );
        drop(rx);
        e.shutdown().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn metrics_startup_filters_and_staggers() -> Test {
    timeout(Duration::from_secs(45), async {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let (host, rx) = connected()?;
        let engine = with_file(&path, host, None).await?;
        for id in 1..=8 {
            engine
                .create_connection("test", input(&format!("target-{id}")))
                .await?;
        }
        drop(rx);
        engine.shutdown().await?;
        let (mut store, pool) = Store::open(&path).await?;
        sqlx::raw_sql(
            "INSERT INTO tasks(plugin,plugin_version,action,input,state,created_at)
                VALUES('test','1','rotate','{}','failed',1);
            UPDATE connections SET rotation_task=last_insert_rowid() WHERE id=1;
            UPDATE connections SET plugin='absent' WHERE id=2;",
        )
        .execute(&mut store.db)
        .await?;
        store.db.close().await?;
        pool.close().await;
        let (mut db, pool) = metrics::open(&path).await?;
        sqlx::query("INSERT INTO state VALUES(3,1,1,1,1)")
            .execute(&mut db)
            .await?;
        db.close().await?;
        pool.close().await;

        let (host, mut rx) = collecting()?;
        let engine = with_file(&path, host, Some(1)).await?;
        engine.keys.get().await?;
        let mut held = Vec::new();
        let mut ids = std::collections::BTreeSet::new();
        for _ in 0..5 {
            let Some(Command::Invoke(call)) = rx.recv().await else {
                return Err("missing metrics call".into());
            };
            let wire: Value = serde_json::from_slice(call.message.expose())?;
            ids.insert(
                wire["params"]["connection"]["id"]
                    .as_i64()
                    .ok_or("connection")?,
            );
            held.push(call);
            if held.len() == 4 {
                assert_eq!(
                    held[0]
                        .view
                        .as_ref()
                        .ok_or("permit")?
                        .semaphore()
                        .available_permits(),
                    0
                );
                let done = held.pop().ok_or("call")?;
                done.reply.send(Err(Error::Exited)).map_err(|_| "reply")?;
            }
        }
        assert_eq!(ids, (4..=8).collect());
        for call in held {
            call.reply.send(Err(Error::Exited)).map_err(|_| "reply")?;
        }
        loop {
            let (count, span): (i64, Option<i64>) =
                sqlx::query_as("SELECT count(*),max(at)-min(at) FROM samples")
                    .fetch_one(engine.history.as_ref().ok_or("history")?)
                    .await?;
            if count >= 5 {
                assert_eq!(count, 5);
                assert!(span.is_some_and(|ms| ms >= 750));
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(engine.max_event_id().await?, 0);
        drop(rx);
        engine.shutdown().await?;
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn metrics_preserves_corrupt_or_newer_database() -> Test {
    for newer in [false, true] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let file = dir.path().join("db.metrics");
        if newer {
            let (mut db, pool) = metrics::open(&path).await?;
            pool.close().await;
            sqlx::query("PRAGMA user_version=99")
                .execute(&mut db)
                .await?;
            db.close().await?;
        } else {
            std::fs::write(&file, b"broken metrics")?;
        }
        let original = std::fs::read(&file)?;
        let (host, rx) = collecting()?;
        let e = with_file(&path, host, None).await?;
        let backup = std::fs::read_dir(dir.path())?
            .filter_map(|v| v.ok())
            .find(|v| {
                v.file_name()
                    .to_string_lossy()
                    .starts_with("db.metrics.backup-")
            })
            .ok_or("missing backup")?;
        assert_eq!(std::fs::read(backup.path().join("metrics"))?, original);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("PRAGMA user_version")
                .fetch_one(e.history.as_ref().ok_or("missing history")?)
                .await?,
            1
        );
        drop(rx);
        e.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn metrics_unwritable_path_keeps_service_running() -> Test {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("db.metrics"))?;
    let (host, mut rx) = collecting()?;
    let e = with_file(&dir.path().join("db"), host, None).await?;
    let c = e.create_connection("test", input("db")).await?;
    assert!(matches!(
        e.metrics(c.id, 1).await,
        Err(TaskError::MetricsUnavailable)
    ));
    let id = create(&e).await?;
    call(&mut rx, id)
        .await?
        .reply
        .send(success())
        .map_err(|_| "reply")?;
    assert_eq!(finished(&e, id).await?.summary.state, "succeeded");
    drop(rx);
    e.shutdown().await?;
    Ok(())
}

async fn pending_sample(rx: &mut Inbox) -> Test<Call> {
    let Some(Command::Invoke(sample)) = timeout(Duration::from_secs(15), rx.recv()).await? else {
        return Err("sample".into());
    };
    assert!(sample.task_id.starts_with("metric-"));
    Ok(sample)
}

#[tokio::test]
async fn metrics_cancel_on_edit_delete_and_rotate() -> Test {
    for operation in ["save", "delete", "rotate"] {
        let dir = tempfile::tempdir()?;
        let (mut host, mut rx) = collecting()?;
        let client = Arc::get_mut(&mut host)
            .ok_or("shared")?
            .clients
            .get_mut("test")
            .ok_or("client")?;
        let plugin = Arc::get_mut(&mut client.plugin).ok_or("shared")?;
        for action in ["rotate_preview", "rotate"] {
            plugin.schemas.insert(
                action.into(),
                jsonschema::validator_for(&json!({"type":"object"}))?,
            );
        }
        let e = with_file(&dir.path().join("db"), host, None).await?;
        let c = e.create_connection("test", input("db")).await?;
        let sample = pending_sample(&mut rx).await?;
        let preview = if operation == "rotate" {
            let id = e
                .create_with_connection("test", "rotate_preview", json!({}), Some(c.id))
                .await?
                .summary
                .id;
            call(&mut rx, id)
                .await?
                .reply
                .send(success())
                .map_err(|_| "reply")?;
            finished(&e, id).await?;
            Some(id)
        } else {
            None
        };
        let rotation = timeout(Duration::from_secs(3), async {
            match operation {
                "save" => {
                    e.update_connection(c.id, c.version, input("fixed")).await?;
                }
                "delete" => e.delete_connection(c.id, c.version).await?,
                _ => {
                    return Ok::<_, TaskError>(Some(
                        e.rotate(
                            c.id,
                            [(
                                "password".into(),
                                custos_protocol::Secret::new("replacement".into()),
                            )]
                            .into(),
                            json!({}),
                            Some(Confirmation {
                                name: Some("db".into()),
                                preview_task: preview,
                            }),
                        )
                        .await?
                        .summary
                        .id,
                    ));
                }
            }
            Ok(None)
        })
        .await??;
        assert!(matches!(rx.recv().await,Some(Command::Abandon(id)) if id==sample.id));
        assert!(sample.reply.is_closed());
        if let Some(id) = rotation {
            call(&mut rx, id)
                .await?
                .reply
                .send(success())
                .map_err(|_| "reply")?;
            finished(&e, id).await?;
        }
        drop(rx);
        e.shutdown().await?;
    }
    Ok(())
}

struct CountingKeys(KeyStore, std::sync::atomic::AtomicUsize);
impl KeyProvider for CountingKeys {
    fn read(
        &self,
        account: &str,
    ) -> std::result::Result<Option<custos_platform::MasterKey>, KeyError> {
        self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.0.read(account)
    }
    fn create(
        &self,
        account: &str,
        key: &custos_platform::MasterKey,
    ) -> std::result::Result<(), KeyError> {
        self.0.create(account, key)
    }
}

#[tokio::test]
async fn metrics_waits_for_unlock_and_test_resumes_auth() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (host, rx) = connected()?;
    let e = with_file(&path, host, None).await?;
    let c = e.create_connection("test", input("db")).await?;
    let protected = e.create_connection("test", input("protected")).await?;
    drop(rx);
    e.shutdown().await?;
    let (mut db, pool) = metrics::open(&path).await?;
    sqlx::query("INSERT INTO state VALUES(1,1,1,1,1)")
        .execute(&mut db)
        .await?;
    pool.close().await;
    db.close().await?;
    let (mut host, mut rx) = collecting()?;
    let client = Arc::get_mut(&mut host)
        .ok_or("shared")?
        .clients
        .get_mut("test")
        .ok_or("client")?;
    let plugin = Arc::get_mut(&mut client.plugin).ok_or("shared")?;
    let mut schema: Value = serde_json::from_str(include_str!(
        "../../../../plugins/echo/schemas/connection.json"
    ))?;
    schema["required"] = json!(["host"]);
    plugin.connection = Some(crate::load::ConnectionSchema::compile(schema)?);
    let keys = Arc::new(CountingKeys(
        KeyStore::File(dir.path().into()),
        Default::default(),
    ));
    let e = TaskEngine::open_with_keys(&path, host, None, keys.clone()).await?;
    let mut plain = input("plain");
    plain.secrets.clear();
    let plain = e.create_connection("test", plain).await?;
    let sample = pending_sample(&mut rx).await?;
    let wire: Value = serde_json::from_slice(sample.message.expose())?;
    assert_eq!(wire["params"]["connection"]["id"], plain.id);
    sample.reply.send(success()).map_err(|_| "reply")?;
    drop(sample.events);
    assert_eq!(
        serde_json::to_value(e.metrics(protected.id, 1).await?)?["waiting_unlock"],
        true
    );
    assert_eq!(keys.1.load(std::sync::atomic::Ordering::SeqCst), 0);
    let id = e.test_saved(c.id).await?.summary.id;
    call(&mut rx, id)
        .await?
        .reply
        .send(success())
        .map_err(|_| "reply")?;
    finished(&e, id).await?;
    let mut ids = Vec::new();
    for _ in 0..2 {
        let sample = pending_sample(&mut rx).await?;
        let wire: Value = serde_json::from_slice(sample.message.expose())?;
        ids.push(wire["params"]["connection"]["id"].as_i64().ok_or("id")?);
        sample.reply.send(success()).map_err(|_| "reply")?;
    }
    ids.sort();
    assert_eq!(ids, [c.id, protected.id]);
    let h = serde_json::to_value(e.metrics(c.id, 1).await?)?;
    assert_eq!(h["auth_failed"], false);
    assert_eq!(h["waiting_unlock"], false);
    assert_eq!(keys.1.load(std::sync::atomic::Ordering::SeqCst), 1);
    drop(rx);
    e.shutdown().await?;
    Ok(())
}

async fn concurrent_views(
    engine: &TaskEngine,
    rx: &mut Inbox,
    run: &impl Fn(i32) -> tokio::task::JoinHandle<Result<views::ViewResult>>,
    c: &connections::SavedConnection,
) -> Test {
    let old = run(2);
    let Some(Command::Invoke(pending)) = rx.recv().await else {
        return Err("invoke".into());
    };
    engine
        .update_connection(c.id, c.version, input("updated"))
        .await?;
    let changed = run(2);
    let other = run(3);
    let fourth = run(4);
    let mut calls = vec![pending];
    for _ in 0..3 {
        let Some(Command::Invoke(call)) = rx.recv().await else {
            return Err("invoke".into());
        };
        calls.push(call);
    }
    assert!(matches!(run(5).await?, Err(TaskError::ViewBusy)));
    assert!(engine.list(None, 10).await?.is_empty());
    assert_eq!(engine.max_event_id().await?, 0);
    let task = call(rx, create(engine).await?).await?;
    old.abort();
    let _ = old.await;
    assert!(matches!(rx.recv().await,Some(Command::Abandon(id)) if id==calls[0].id));
    assert!(!task.reply.is_closed());
    task.reply.send(success()).map_err(|_| "reply")?;
    drop(task.events);
    for call in calls {
        let _ = call.reply.send(Err(Error::Exited));
    }
    for job in [changed, other, fourth] {
        assert!(matches!(job.await?, Err(TaskError::ViewFailed(_))));
    }

    Ok(())
}

async fn shared_view(
    engine: &TaskEngine,
    rx: &mut Inbox,
    run: &impl Fn(i32) -> tokio::task::JoinHandle<Result<views::ViewResult>>,
) -> Test {
    let a = run(1);
    let Some(Command::Invoke(first)) = rx.recv().await else {
        return Err("invoke".into());
    };
    let b = run(1);
    while engine.views.waiters() != 2 {
        tokio::task::yield_now().await;
    }
    a.abort();
    let _ = a.await;
    assert!(!first.reply.is_closed());
    for n in 0..140 {
        first.events.send(log(0, n)).await?;
    }
    first.reply.send(success()).map_err(|_| "reply")?;
    drop(first.events);
    let data = b.await??;
    assert_eq!(data.output, 42);
    assert_eq!(data.events.len(), 128);
    assert!(data.truncated);
    drop(first.view);

    Ok(())
}

async fn reject_mismatched_connections(
    engine: &TaskEngine,
    c: &connections::SavedConnection,
) -> Test {
    assert!(matches!(
        engine
            .create_bound_preset(
                "mismatch",
                "other",
                "test_connection",
                json!({}),
                Some(c.id)
            )
            .await,
        Err(TaskError::ConnectionInvalid)
    ));
    assert!(matches!(
        engine
            .create_with_connection("other", "test_connection", json!({}), Some(c.id))
            .await,
        Err(TaskError::ConnectionInvalid)
    ));
    assert!(matches!(
        engine.test_draft("other", input("edit"), Some(c.id)).await,
        Err(TaskError::ConnectionInvalid)
    ));
    assert!(matches!(
        engine.create_connection("other", input(" before ")).await,
        Err(TaskError::ConnectionExists)
    ));

    Ok(())
}

pub(super) async fn legacy_database(
    name: &'static str,
    with_wal: bool,
) -> std::io::Result<tempfile::TempDir> {
    tokio::task::spawn_blocking(move || {
        let dir = tempfile::tempdir()?;
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sqlx-0.8.6");
        std::fs::copy(source.join(name), dir.path().join(name))?;
        if with_wal {
            let wal = format!("{name}-wal");
            std::fs::copy(source.join(&wal), dir.path().join(&wal))?;
        }
        Ok(dir)
    })
    .await?
}

#[tokio::test]
async fn sqlx_08_task_is_recovered_from_wal() -> Test {
    for with_wal in [false, true] {
        let dir = legacy_database("tasks.db", with_wal).await?;
        let (store, pool) = Store::open(&dir.path().join("tasks.db")).await?;
        let task: Option<(String, String, String, i64)> =
            sqlx::query_as("SELECT plugin,action,state,created_at FROM tasks WHERE id=1")
                .fetch_optional(&pool)
                .await?;
        assert_eq!(
            task,
            with_wal.then(|| (
                "test".into(),
                "run".into(),
                "queued".into(),
                1_700_000_000_000
            ))
        );
        pool.close().await;
        store.db.close().await?;
    }
    Ok(())
}
