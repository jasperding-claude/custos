use super::*;
use crate::tasks::tests::{Test, connected, submission};

const NOW: i64 = 1_767_225_600_000;

#[test]
fn problems_are_described() {
    for code in Code::ALL {
        let (id, message) = code.describe();
        assert_eq!(Code::message(id), message);
    }
    assert_eq!(Code::message("other"), "该计划需要处理");
    let invalid = TaskError::InvalidInput {
        path: String::new(),
        rule: String::new(),
    };
    let cron = Cron::parse("bad").err().unwrap_or_default();
    for (error, code) in [
        (TaskError::Unknown, Code::PluginMissing),
        (TaskError::NotSchedulable, Code::ActionChanged),
        (invalid, Code::InputInvalid),
        (TaskError::ConnectionMissing, Code::ConnectionMissing),
        (TaskError::BackupNotFound, Code::BackupMissing),
        (TaskError::InvalidSchedule(cron), Code::ZoneInvalid),
    ] {
        assert_eq!(
            Code::of(&error).map(|c| c.describe().0),
            Some(code.describe().0)
        );
    }
    assert!(Code::of(&TaskError::Storage).is_none());
}

async fn insert(db: &mut SqliteConnection, name: &str, zone: &str, next: Option<i64>) -> Test {
    sqlx::query(
        "INSERT INTO schedules(name,plugin,action,input,cron,zone,enabled,catch_up,next_at,created_at,updated_at)
         VALUES(?,'test','run','\"x\"','0 2 * * *',?,1,0,?,1,1)",
    )
    .bind(name)
    .bind(zone)
    .bind(next)
    .execute(db)
    .await?;
    Ok(())
}

#[tokio::test]
async fn unusable_rules_are_marked_instead_of_run() -> Test {
    let dir = tempfile::tempdir()?;
    let (mut store, pool) = Store::open(&dir.path().join("db")).await?;
    store.clock = Arc::new(|| (NOW, 0));
    let later = NOW + 30 * 24 * 60 * MINUTE;
    for (name, zone, next) in [
        ("idle", "UTC", None),
        ("zone", "Mars/Base", Some(later)),
        ("early", "UTC", Some(later)),
        ("blocked", "UTC", Some(NOW)),
        ("near", "UTC", Some(NOW + 1)),
    ] {
        insert(&mut store.db, name, zone, next).await?;
    }
    store.realign(NOW).await?;
    let next =
        |name: &str, all: &[Schedule]| all.iter().find(|s| s.name == name).map(|s| s.next_at);
    let all = store.enabled().await?;
    assert_eq!(next("idle", &all), Some(None));
    assert_eq!(next("zone", &all), Some(Some(later)));
    assert_eq!(next("early", &all), Some(Some(NOW + 120 * MINUTE)));
    assert_eq!(next("near", &all), Some(Some(NOW + 1)));

    let ready = Ok(submission("test"));
    for (id, outcome) in [(1, Ok(false)), (2, Ok(false))] {
        let s = load(&mut store.db, id).await?;
        assert_eq!(store.fire(&s, NOW, &ready).await, outcome);
    }
    let s = load(&mut store.db, 2).await?;
    assert_eq!(s.problem.map(|p| p.code).as_deref(), Some("zone_invalid"));
    assert!(s.last_run.is_none() && s.next_at.is_none());

    let s = load(&mut store.db, 4).await?;
    assert!(!store.fire(&s, NOW, &Err(Code::InputInvalid)).await?);
    let s = load(&mut store.db, 4).await?;
    assert_eq!(s.problem.map(|p| p.code).as_deref(), Some("input_invalid"));
    assert_eq!(s.next_at, None);
    let run = s.last_run.ok_or("run")?;
    assert_eq!((run.outcome.as_str(), run.task_id), ("blocked", None));

    let rule = Rule::new("0 2 * * *", "UTC")?;
    assert_eq!(rule.free(&mut store.db, 1, i64::MAX).await?, None);
    pool.close().await;
    store.db.close().await?;
    Ok(())
}

async fn open(path: &Path, host: Arc<PluginHost>) -> Result<TaskEngine> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let keys = Arc::new(KeyStore::File(dir.into()));
    let clock: Clock = Arc::new(|| (NOW, 0));
    let retry = Duration::from_millis(300);
    TaskEngine::initialize(path, host, None, retry, keys, 365, (clock, None)).await
}

async fn problem(e: &TaskEngine, id: i64) -> Result<Option<String>> {
    for _ in 0..2000 {
        let _ = e.delete_schedule(999, 1).await;
        let s = e.schedule(id).await?;
        if s.problem.is_some() || s.next_at.is_none_or(|t| t > NOW) {
            return Ok(s.problem.map(|p| p.code));
        }
        tokio::task::yield_now().await;
    }
    Err(TaskError::Closed)
}

#[tokio::test]
async fn invalid_rows_and_closed_hosts_are_tolerated() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (mut store, pool) = Store::open(&path).await?;
    insert(&mut store.db, "gone", "UTC", Some(NOW + 1)).await?;
    insert(&mut store.db, "due", "UTC", Some(NOW)).await?;
    sqlx::query(
        "UPDATE schedules SET connection_id=99,action='test_connection',input='{}' WHERE id=1",
    )
    .execute(&mut store.db)
    .await?;
    let (host, inbox) = connected()?;
    host.begin_shutdown();
    let e = open(&path, host).await?;
    for _ in 0..20 {
        assert_eq!(
            e.delete_schedule(999, 1).await,
            Err(TaskError::ScheduleNotFound)
        );
    }
    assert!(e.schedule(2).await?.last_run.is_none());
    drop(inbox);
    e.shutdown().await?;

    sqlx::query("UPDATE schedules SET next_at=? WHERE id=2")
        .bind(NOW + 1)
        .execute(&mut store.db)
        .await?;
    let (host, inbox) = connected()?;
    let e = open(&path, host).await?;
    assert_eq!(problem(&e, 1).await?.as_deref(), Some("connection_missing"));
    assert_eq!(problem(&e, 2).await?, None);
    sqlx::query("UPDATE schedules SET input='1',next_at=? WHERE id=2")
        .bind(NOW)
        .execute(&mut store.db)
        .await?;
    assert_eq!(problem(&e, 2).await?.as_deref(), Some("input_invalid"));
    drop(inbox);
    e.shutdown().await?;
    pool.close().await;
    store.db.close().await?;
    Ok(())
}

#[tokio::test]
async fn free_skips_started_runs_but_keeps_missed_times() -> Test {
    let dir = tempfile::tempdir()?;
    let (mut store, pool) = Store::open(&dir.path().join("db")).await?;
    let first = NOW + 120 * MINUTE;
    let second = first + 24 * 60 * MINUTE;
    insert(&mut store.db, "daily", "UTC", Some(first)).await?;
    let rule = Rule::new("0 2 * * *", "UTC")?;
    assert_eq!(rule.free(&mut store.db, 1, NOW).await?, Some(first));
    sqlx::query(
        "INSERT INTO schedule_runs(schedule_id,kind,outcome,scheduled_at,created_at)
                 VALUES(1,'scheduled','started',?1,?1),(1,'scheduled','missed',?2,?2)",
    )
    .bind(first)
    .bind(second)
    .execute(&mut store.db)
    .await?;
    assert_eq!(rule.free(&mut store.db, 1, NOW).await?, Some(second));
    assert_eq!(rule.free(&mut store.db, 1, first).await?, Some(second));
    pool.close().await;
    store.db.close().await?;
    Ok(())
}
