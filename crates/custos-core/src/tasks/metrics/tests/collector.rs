use super::*;
use crate::tasks::tests::{Inbox, collecting, input, with_file};
use serde_json::json;

fn metric(id: &str) -> Value {
    json!({"id":id,"title":"t","unit":"u","value":1.0,"max":null})
}

#[test]
fn malformed_samples_are_rejected() {
    let decoded = |metrics: Value| decode(json!({"metrics":metrics})).map(|m| m.len());
    assert_eq!(decoded(json!([metric("a"), metric("b")])), Some(2));
    let many: Vec<_> = (0..=LIMIT).map(|n| metric(&n.to_string())).collect();
    let mut huge = metric("a");
    huge["value"] = json!(1e101);
    let mut title = metric("a");
    title["title"] = json!("x".repeat(129));
    for bad in [
        json!([]),
        json!(many),
        json!("text"),
        json!([{"id":"a"}]),
        json!([metric("a"), metric("a")]),
        json!([metric("")]),
        json!([metric(&"x".repeat(65))]),
        json!([huge]),
        json!([title]),
    ] {
        assert_eq!(decoded(bad.clone()), None, "{bad}");
    }
    assert!(decode(json!({})).is_none());
}

#[tokio::test]
async fn history_is_bounded() -> Test {
    let dir = tempfile::tempdir()?;
    assert!(open(&dir.path().join("absent").join("db")).await.is_err());
    let (mut db, pool) = open(&dir.path().join("db")).await?;
    let mut s = sample(WEEK, Some(1.));
    let extra = (0..20).map(|n| Metric {
        id: format!("m{n}"),
        title: "t".into(),
        unit: "u".into(),
        value: Some(1.),
        max: None,
    });
    s.values.extend(extra);
    write(&mut db, &[s]).await?;
    let history = read(&pool, 1, 1, 1, WEEK).await?;
    assert_eq!(history.series.len(), LIMIT);
    let result = read(&pool, 1, 1, 2, WEEK).await;
    assert!(matches!(result,Err(TaskError::InvalidInput{path,..}) if path=="/hours"));
    pool.close().await;
    db.close().await?;
    Ok(())
}

async fn engine(
    dir: &Path,
) -> std::result::Result<(TaskEngine, Inbox, i64), Box<dyn std::error::Error + Send + Sync>> {
    let (host, inbox) = collecting()?;
    let engine = with_file(&dir.join("db"), host, None).await?;
    let mut off = input("one");
    off.metrics_enabled = Some(false);
    let c = engine.create_connection("test", off).await?;
    Ok((engine, inbox, c.id))
}

fn collector(e: &TaskEngine, db: SqliteConnection) -> Collector {
    Collector {
        db,
        clock: Arc::new(|| (WEEK, 0)),
        source: Arc::new(Source {
            host: e.host.clone(),
            readers: e.readers.clone(),
            keys: e.keys.clone(),
            views: e.views.clone(),
            gates: Arc::default(),
        }),
        plans: HashMap::new(),
        slots: Arc::new(Semaphore::new(1)),
        jobs: Default::default(),
        batch: vec![],
    }
}

fn plan(last: i64) -> Plan {
    Plan {
        version: 1,
        last,
        failures: 0,
        due: Instant::now(),
        busy: false,
        auth: false,
        broken: false,
    }
}

#[tokio::test]
async fn collection_waits_for_its_turn() -> Test {
    let dir = tempfile::tempdir()?;
    let (e, inbox, id) = engine(dir.path()).await?;
    let (db, pool) = open(&dir.path().join("other")).await?;
    let mut c = collector(&e, db);

    let held = c.slots.clone().try_acquire_owned()?;
    c.plans.insert(id, plan(0));
    c.dispatch();
    assert!(!c.plans[&id].busy);
    drop(held);
    for (last, broken) in [(WEEK - 10_000, true), (WEEK - PERIOD + 1_000, false)] {
        c.plans.insert(id, plan(last));
        c.dispatch();
        let p = &c.plans[&id];
        assert!(!p.busy && p.due > Instant::now());
        assert_eq!(p.broken, broken);
    }

    let source = c.source.clone();
    let slots = Arc::new(Semaphore::new(9));
    let attempt = async |version| {
        let permit = slots.clone().try_acquire_owned()?;
        Test::Ok(source.invoke(id, version, permit).await.err())
    };
    assert_eq!(attempt(1).await?, Some(TaskError::Pending));
    assert_eq!(attempt(2).await?, Some(TaskError::Pending));
    let gate = source.gates.gate(id)?;
    let (tx, receiver) = watch::channel(());
    *gate.lock().await = Some(tx);
    assert_eq!(attempt(1).await?, Some(TaskError::Pending));
    drop(receiver);
    let locked = gate.lock().await;
    assert_eq!(attempt(1).await?, Some(TaskError::Pending));
    drop(locked);
    let rotating = source.views.gates.gate(id)?.write_owned().await;
    assert_eq!(attempt(1).await?, Some(TaskError::Pending));
    drop(rotating);

    c.jobs.spawn(async { sample(WEEK, Some(1.)) });
    c.plans.clear();
    while c.batch.is_empty() && !c.jobs.is_empty() {
        c.drain();
        tokio::task::yield_now().await;
    }
    assert!(c.batch.is_empty());

    let old = sample(WEEK - 2 * HOUR, Some(1.));
    write(&mut c.db, &[Sample { id, ..old }]).await?;
    c.tick(0).await?;
    let coarse: i64 = sqlx::query_scalar("SELECT coarse FROM samples")
        .fetch_one(&pool)
        .await?;
    assert_eq!(coarse, 1);
    pool.close().await;
    drop(inbox);
    e.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn storage_failures_do_not_stop_the_collector() -> Test {
    let dir = tempfile::tempdir()?;
    let (e, inbox, id) = engine(dir.path()).await?;
    let (mut db, pool) = open(&dir.path().join("other")).await?;
    pool.close().await;
    sqlx::query("DROP TABLE samples").execute(&mut db).await?;
    let running = start(&e, db);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!running.is_finished());
    let invalid = e.metrics(id, 2).await.err();
    assert!(matches!(invalid, Some(TaskError::InvalidInput { .. })));
    e.history.as_ref().ok_or("history")?.close().await;
    let closed = e.metrics(id, 1).await.err();
    assert_eq!(closed, Some(TaskError::MetricsUnavailable));
    drop(inbox);
    e.shutdown().await?;
    running.await?;
    Ok(())
}
