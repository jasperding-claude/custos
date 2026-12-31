use super::*;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// 2026-01-01 00:00 UTC，即上海 08:00。
const START: i64 = 1_767_225_600_000;
/// 当天之后的首个上海 02:00。
const FIRST: i64 = START + 18 * HOUR;

/// 墙钟与单调钟分开推进，以模拟系统时间被调整。
#[derive(Clone)]
struct Times(Arc<AtomicI64>, Arc<AtomicI64>);
impl Times {
    fn new() -> Self {
        Self(Arc::new(START.into()), Arc::new(0.into()))
    }
    fn clock(&self) -> Clock {
        let t = self.clone();
        Arc::new(move || (t.0.load(SeqCst), t.1.load(SeqCst)))
    }
    fn pass(&self, to: i64) {
        let from = self.0.swap(to, SeqCst);
        self.1.fetch_add(to - from, SeqCst);
    }
    fn adjust(&self, to: i64) {
        self.0.store(to, SeqCst);
    }
}

async fn open(path: &Path, host: Arc<PluginHost>, times: &Times) -> Result<TaskEngine> {
    let dir = path.parent().unwrap_or(Path::new("."));
    TaskEngine::initialize(
        path,
        host,
        Some(2),
        Duration::from_millis(300),
        Arc::new(KeyStore::File(dir.into())),
        365,
        (times.clock(), None),
    )
    .await
}

fn plan(name: &str, cron: &str) -> ScheduleInput {
    ScheduleInput {
        name: name.into(),
        connection_id: None,
        input: json!("x"),
        cron: cron.into(),
        zone: Some("Asia/Shanghai".into()),
        enabled: true,
        catch_up: false,
        keep_count: None,
        keep_days: None,
    }
}

/// 促使引擎立即检查时钟，并等到没有到期的计划。
async fn settle(e: &TaskEngine, times: &Times) -> Test {
    for _ in 0..200 {
        assert_eq!(
            e.delete_schedule(999, 1).await,
            Err(TaskError::ScheduleNotFound)
        );
        let now = times.0.load(SeqCst);
        let all = e.schedules().await?;
        if all.iter().all(|s| s.next_at.is_none_or(|t| t > now)) {
            return Ok(());
        }
        tokio::task::yield_now().await;
    }
    Err("schedules still due".into())
}

async fn runs(e: &TaskEngine, id: i64) -> Test<Vec<(String, String, i64)>> {
    let all = e.schedule_runs(id, None, 100).await?;
    let items = all.into_iter().rev();
    Ok(items.map(|r| (r.kind, r.outcome, r.scheduled_at)).collect())
}

/// 模拟的插件须先释放命令通道，引擎才能停止。
async fn stop(e: TaskEngine, rx: Inbox) -> Test {
    drop(rx);
    Ok(e.shutdown().await?)
}

/// 应答并释放日志通道，任务才会结束。
fn reply(c: Call, outcome: Outcome) -> Test {
    c.reply.send(outcome).map_err(|_| "reply".into())
}

/// 完成最近一次执行。
async fn answer(e: &TaskEngine, rx: &mut Inbox, id: i64, outcome: Outcome) -> Test<i64> {
    let run = e.schedule(id).await?.last_run.ok_or("no run")?;
    let task = run.task_id.ok_or("no task")?;
    let c = call(rx, task).await?;
    reply(c, outcome)?;
    finished(e, task).await?;
    Ok(task)
}

fn entry(kind: &str, outcome: &str, at: i64) -> (String, String, i64) {
    (kind.into(), outcome.into(), at)
}

#[tokio::test]
async fn on_time_and_overlap() -> Test {
    let dir = tempfile::tempdir()?;
    let (host, mut rx) = fake()?;
    let times = Times::new();
    let e = open(&dir.path().join("db"), host, &times).await?;
    let s = e
        .create_schedule("test", "run", plan("夜间", " 0  2 * * * "))
        .await?;
    assert_eq!((s.next_at, s.version), (Some(FIRST), 1));
    assert_eq!(
        (s.cron.as_str(), s.description.as_str()),
        ("0 2 * * *", "每天 02:00")
    );
    settle(&e, &times).await?;
    assert!(runs(&e, s.id).await?.is_empty());
    // 每 20 秒检查一次，稍晚触发仍算准时。
    times.pass(FIRST + 20_000);
    settle(&e, &times).await?;
    let task = answer(&e, &mut rx, s.id, success()).await?;
    let source: Vec<(String, String)> =
        sqlx::query_as("SELECT source,event FROM audit WHERE task_id=? ORDER BY id")
            .bind(task)
            .fetch_all(&e.readers)
            .await?;
    let expect = |event: &str| ("schedule".to_owned(), event.to_owned());
    assert_eq!(source, [expect("task.created"), expect("task.finished")]);
    assert_eq!(e.list(None, 1).await?[0].schedule_id, Some(s.id));
    // 连续失败累计，用户取消不计，成功清零。
    let mut at = FIRST;
    for (outcome, failures) in [
        (Err(Error::Exited), 1),
        (Err(Error::Exited), 2),
        (success(), 0),
        (Err(Error::Exited), 1),
    ] {
        at += DAY;
        times.pass(at);
        settle(&e, &times).await?;
        answer(&e, &mut rx, s.id, outcome).await?;
        assert_eq!(e.schedule(s.id).await?.failures, failures);
    }
    // 上一次未结束时跳过，也不能手工执行；结束后可以，且不影响下次时间。
    at += DAY;
    times.pass(at);
    settle(&e, &times).await?;
    let running = e
        .schedule(s.id)
        .await?
        .last_run
        .and_then(|r| r.task_id)
        .ok_or("task")?;
    let c = call(&mut rx, running).await?;
    at += DAY;
    times.pass(at);
    settle(&e, &times).await?;
    let last = e.schedule(s.id).await?.last_run.ok_or("run")?;
    assert_eq!((last.outcome.as_str(), last.task_id), ("skipped", None));
    assert!(
        last.detail
            .is_some_and(|d| d.contains(&format!("#{running}")))
    );
    assert_eq!(
        e.run_schedule(s.id).await.err(),
        Some(TaskError::ScheduleBusy)
    );
    e.cancel(running).await?;
    let Some(Command::Cancel(..)) = rx.recv().await else {
        return Err("cancel".into());
    };
    reply(c, cancelled())?;
    finished(&e, running).await?;
    assert_eq!(e.schedule(s.id).await?.failures, 1);
    let manual = e.run_schedule(s.id).await?;
    let now = e.schedule(s.id).await?;
    assert_eq!(now.next_at, Some(at + DAY));
    assert_eq!(now.last_run.map(|r| r.kind).as_deref(), Some("manual"));
    let source: String = sqlx::query_scalar("SELECT source FROM tasks WHERE id=?")
        .bind(manual.summary.id)
        .fetch_one(&e.readers)
        .await?;
    assert_eq!(source, "local");
    // 手工执行尚未结束，定时触发跳过。
    times.pass(at + DAY);
    settle(&e, &times).await?;
    let last = e.schedule(s.id).await?.last_run.ok_or("run")?;
    assert_eq!(last.outcome, "skipped");
    stop(e, rx).await?;
    Ok(())
}

#[tokio::test]
async fn missed_and_adjusted() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let (host, rx) = fake()?;
    let times = Times::new();
    let e = open(&path, host, &times).await?;
    let strict = e
        .create_schedule("test", "run", plan("strict", "0 2 * * *"))
        .await?
        .id;
    let mut lenient = plan("lenient", "0 2 * * *");
    lenient.catch_up = true;
    let lenient = e.create_schedule("test", "run", lenient).await?.id;
    let mut weekly = plan("weekly", "0 2 * * 6");
    weekly.catch_up = true;
    let weekly = e.create_schedule("test", "run", weekly).await?.id;
    let saturday = FIRST + DAY;
    stop(e, rx).await?;
    // 停机约三天，周六的一次已超过 24 小时。
    times.pass(FIRST + 2 * DAY + 5 * HOUR);
    let (host, mut rx) = fake()?;
    let e = open(&path, host, &times).await?;
    settle(&e, &times).await?;
    assert_eq!(
        runs(&e, strict).await?,
        [entry("scheduled", "missed", FIRST)]
    );
    let run = &e.schedule_runs(strict, None, 9).await?[0];
    assert_eq!(run.until_at, Some(FIRST + 2 * DAY));
    // 多次错过只补一次。
    assert_eq!(
        runs(&e, lenient).await?,
        [entry("catch_up", "started", FIRST + 2 * DAY)]
    );
    assert_eq!(
        runs(&e, weekly).await?,
        [entry("scheduled", "missed", saturday)]
    );
    answer(&e, &mut rx, lenient, success()).await?;
    // 时间向前跳过一次、恰好落在下一次：准时的照常执行，跳过的另记。
    times.adjust(FIRST + 4 * DAY);
    settle(&e, &times).await?;
    assert_eq!(
        runs(&e, strict).await?[1..],
        [
            entry("scheduled", "missed", FIRST + 3 * DAY),
            entry("scheduled", "started", FIRST + 4 * DAY)
        ]
    );
    for id in [strict, lenient] {
        let task = e
            .schedule(id)
            .await?
            .last_run
            .and_then(|r| r.task_id)
            .ok_or("task")?;
        let c = call(&mut rx, task).await?;
        reply(c, success())?;
        finished(&e, task).await?;
    }
    // 回拨一小时后再次经过 02:00，不重复执行。
    times.adjust(FIRST + 4 * DAY - HOUR);
    settle(&e, &times).await?;
    settle(&e, &times).await?;
    let count = runs(&e, strict).await?.len();
    times.pass(FIRST + 4 * DAY + 10_000);
    settle(&e, &times).await?;
    assert_eq!(runs(&e, strict).await?.len(), count);
    assert_eq!(e.schedule(strict).await?.next_at, Some(FIRST + 5 * DAY));
    // 时间误调到多年之后再改回，不能停摆。
    times.adjust(START + 1500 * DAY);
    settle(&e, &times).await?;
    assert!(e.schedule(strict).await?.next_at > Some(START + 1500 * DAY));
    times.adjust(FIRST + 4 * DAY + HOUR);
    let late = |s: &Schedule| s.next_at > Some(START + 1500 * DAY);
    while e.schedules().await?.iter().any(late) {
        settle(&e, &times).await?;
    }
    assert_eq!(e.schedule(strict).await?.next_at, Some(FIRST + 5 * DAY));
    // 没有到期时不写库。
    let version = async || -> Test<i64> {
        Ok(sqlx::query_scalar("SELECT max(id) FROM events")
            .fetch_one(&e.readers)
            .await?)
    };
    let mut other = e.readers.acquire().await?;
    let data = "PRAGMA data_version";
    let before: i64 = sqlx::query_scalar(data).fetch_one(&mut *other).await?;
    let events = version().await?;
    for n in 1..50 {
        times.pass(FIRST + 4 * DAY + HOUR + n * 20_000);
        settle(&e, &times).await?;
    }
    let after: i64 = sqlx::query_scalar(data).fetch_one(&mut *other).await?;
    assert_eq!((before, events), (after, version().await?));
    drop(other);
    stop(e, rx).await?;
    Ok(())
}

/// 触发过程中任何一步写入失败都不留下痕迹，之后恰好执行一次。
#[tokio::test]
async fn interrupted_steps() -> Test {
    for table in ["tasks", "audit", "events", "schedule_runs", "schedules"] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let times = Times::new();
        let (host, rx) = fake()?;
        let e = open(&path, host, &times).await?;
        let id = e
            .create_schedule("test", "run", plan("p", "0 2 * * *"))
            .await?
            .id;
        let (mut control, pool) = Store::open(&path).await?;
        let event = if table == "schedules" {
            "UPDATE"
        } else {
            "INSERT"
        };
        sqlx::query(&format!(
            "CREATE TRIGGER fail BEFORE {event} ON {table} BEGIN SELECT RAISE(ABORT,'full'); END"
        ))
        .execute(&mut control.db)
        .await?;
        times.pass(FIRST);
        // 重试超时后引擎停止，如同磁盘写满或崩溃。
        let _ = e.delete_schedule(999, 1).await;
        drop(rx);
        assert_eq!(e.wait_stopped().await, Err(TaskError::Storage), "{table}");
        drop(e);
        let left: (i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM tasks),(SELECT count(*) FROM schedule_runs),(SELECT next_at FROM schedules)",
        )
        .fetch_one(&mut control.db)
        .await?;
        assert_eq!(left, (0, 0, FIRST), "{table}");
        sqlx::query("DROP TRIGGER fail")
            .execute(&mut control.db)
            .await?;
        pool.close().await;
        control.db.close().await?;
        for _ in 0..2 {
            let (host, rx) = fake()?;
            let e = open(&path, host, &times).await?;
            settle(&e, &times).await?;
            assert_eq!(
                runs(&e, id).await?,
                [entry("scheduled", "started", FIRST)],
                "{table}"
            );
            assert_eq!(e.list(None, 9).await?.len(), 1);
            stop(e, rx).await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn problems_and_edits() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let times = Times::new();
    let (host, rx) = fake()?;
    let e = open(&path, host, &times).await?;
    let s = e
        .create_schedule("test", "run", plan("p", "0 2 * * *"))
        .await?;
    let create = |v| e.create_schedule("test", "run", v);
    assert_eq!(
        create(plan("p", "0 2 * * *")).await.err(),
        Some(TaskError::ScheduleExists)
    );
    assert_eq!(
        create(plan(" ", "0 2 * * *")).await.err(),
        Some(TaskError::PresetName)
    );
    for cron in ["bad", "0 0 31 2 *"] {
        assert!(matches!(
            create(plan("q", cron)).await,
            Err(TaskError::InvalidSchedule(_))
        ));
    }
    let mut v = plan("q", "0 2 * * *");
    v.zone = Some("Mars/Base".into());
    assert!(matches!(
        create(v).await,
        Err(TaskError::InvalidSchedule(_))
    ));
    let mut v = plan("q", "0 2 * * *");
    v.input = json!(1);
    assert!(matches!(
        create(v).await,
        Err(TaskError::InvalidInput { .. })
    ));
    // 只有备份才有保留规则。
    let mut v = plan("q", "0 2 * * *");
    v.keep_count = Some(3);
    assert!(
        matches!(create(v).await, Err(TaskError::InvalidInput { path, .. }) if path == "/keep_count")
    );
    assert_eq!(
        e.create_schedule("test", "crash", plan("q", "0 2 * * *"))
            .await
            .err(),
        Some(TaskError::NotSchedulable)
    );
    // 修改须带正确版本；停用后不触发。
    assert_eq!(
        e.update_schedule(s.id, 9, plan("p", "0 3 * * *"))
            .await
            .err(),
        Some(TaskError::ScheduleConflict)
    );
    let mut v = plan("p2", "0 3 * * *");
    v.enabled = false;
    let s = e.update_schedule(s.id, s.version, v).await?;
    assert_eq!((s.next_at, s.name.as_str()), (None, "p2"));
    times.pass(FIRST + 5 * HOUR);
    settle(&e, &times).await?;
    assert!(runs(&e, s.id).await?.is_empty());
    // 重新启用从当前时间算起，不补停用期间的。
    let s = e
        .update_schedule(s.id, s.version, plan("p", "0 2 * * *"))
        .await?;
    assert_eq!(s.next_at, Some(FIRST + DAY));
    stop(e, rx).await?;
    // 插件缺失、参数失效时标记并停止，恢复后自动继续。
    let (host, rx) = fake()?;
    let mut missing = Arc::try_unwrap(host).map_err(|_| "host")?;
    missing.clients.clear();
    let (host, spare) = fake()?;
    let mut changed = Arc::try_unwrap(host).map_err(|_| "host")?;
    let client = changed.clients.get_mut("test").ok_or("client")?;
    let plugin = Arc::get_mut(&mut client.plugin).ok_or("plugin")?;
    plugin.schemas = [(
        "run".into(),
        jsonschema::validator_for(&json!({"type":"integer"}))?,
    )]
    .into();
    for (host, code, rx) in [
        (missing, "plugin_missing", rx),
        (changed, "input_invalid", spare),
    ] {
        let e = open(&path, Arc::new(host), &times).await?;
        settle(&e, &times).await?;
        let now = e.schedule(s.id).await?;
        assert_eq!(now.problem.map(|p| p.code).as_deref(), Some(code));
        assert_eq!(now.next_at, None);
        assert!(e.run_schedule(s.id).await.is_err());
        stop(e, rx).await?;
    }
    let (host, rx) = fake()?;
    let e = open(&path, host, &times).await?;
    settle(&e, &times).await?;
    let now = e.schedule(s.id).await?;
    assert!(now.problem.is_none() && now.next_at == Some(FIRST + DAY));
    // 删除后历史仍在。
    times.pass(FIRST + DAY);
    settle(&e, &times).await?;
    e.delete_schedule(s.id, now.version).await?;
    assert_eq!(
        e.schedule(s.id).await.err(),
        Some(TaskError::ScheduleNotFound)
    );
    assert_eq!(runs(&e, s.id).await?.len(), 1);
    assert_eq!(
        e.schedule_runs(77, None, 1).await.err(),
        Some(TaskError::ScheduleNotFound)
    );
    let events: Vec<String> =
        sqlx::query_scalar("SELECT event FROM audit WHERE event LIKE 'schedule.%' ORDER BY id")
            .fetch_all(&e.readers)
            .await?;
    assert_eq!(
        events,
        [
            "schedule.created",
            "schedule.updated",
            "schedule.updated",
            "schedule.deleted"
        ]
    );
    let p = e.preview_schedule("0 2 * * *", Some("Asia/Shanghai".into()), Some(START))?;
    assert_eq!(p.next, [0, 1, 2, 3, 4].map(|n| FIRST + n * DAY));
    stop(e, rx).await?;
    Ok(())
}

/// 只清理同一计划中过期、未锁定且有效的备份，最近一份始终保留。
#[tokio::test]
async fn retention() -> Test {
    let dir = tempfile::tempdir()?;
    let (mut store, pool) = Store::open(&dir.path().join("db")).await?;
    let times = Times::new();
    store.clock = times.clock();
    sqlx::query("INSERT INTO backup_roots VALUES('/x','m')")
        .execute(&mut store.db)
        .await?;
    for id in 1..=2 {
        sqlx::query("INSERT INTO schedules(id,name,plugin,action,input,cron,zone,enabled,catch_up,created_at,updated_at) VALUES(?1,?1,'p','a','{}','0 2 * * *','UTC',1,0,0,0)")
            .bind(id)
            .execute(&mut store.db)
            .await?;
    }
    // 编号、计划、几天前、锁定、有效、删除中。
    for (id, schedule, age, locked, verified, deleting) in [
        (1, Some(1), 40, false, true, false),
        (2, Some(1), 30, true, true, false),
        (3, None, 30, false, true, false),
        (4, Some(2), 30, false, true, false),
        (5, Some(1), 20, false, false, false),
        (6, Some(1), 9, false, true, true),
        (7, Some(1), 8, false, true, false),
        (8, Some(1), 6, false, true, false),
        (9, Some(1), 5, false, true, false),
        (10, Some(1), 0, false, true, false),
    ] {
        sqlx::query("INSERT INTO tasks(id,plugin,plugin_version,action,input,state,created_at,risk,schedule_id) VALUES(?,'p','1','a','{}','succeeded',1,'caution',?)")
            .bind(id).bind(schedule).execute(&mut store.db).await?;
        sqlx::query("INSERT INTO backups(id,root,slug,connection_name,plugin,action,created_at,size,files,summary,verified_at,verified,deleting,locked) VALUES(?1,'/x',?1,'c','p','a',?2,1,'[]','{}',0,?3,?4,?5)")
            .bind(id).bind(START - age * DAY).bind(verified).bind(deleting).bind(locked)
            .execute(&mut store.db).await?;
    }
    for (count, days, expected) in [
        (None, None, vec![]),
        // 满足任一规则即保留；上次删除中断的继续。
        (Some(2), None, vec![8, 7, 6, 1]),
        (None, Some(7), vec![7, 6, 1]),
        (Some(4), Some(7), vec![6, 1]),
        (Some(1), Some(1), vec![9, 8, 7, 6, 1]),
    ] {
        sqlx::query("UPDATE schedules SET keep_count=?,keep_days=? WHERE id=1")
            .bind(count)
            .bind(days)
            .execute(&mut store.db)
            .await?;
        let found: Vec<_> = store.expired(10).await?.iter().map(|b| b.id).collect();
        assert_eq!(found, expected, "{count:?} {days:?}");
    }
    // 全部过期时仍保留最近一份。
    times.adjust(START + 999 * DAY);
    let found = store.expired(10).await?;
    assert!(found.iter().all(|b| b.id != 10));
    let b = Backup::get(&mut store.db, 9).await?;
    assert_eq!(
        (b.source, b.schedule_name.as_deref()),
        ("schedule", Some("1"))
    );
    assert_eq!(b.retain_until, Some(START - 4 * DAY));
    assert_eq!(Backup::get(&mut store.db, 3).await?.source, "manual");
    // 手工备份与已删除计划的备份不清理。
    assert!(store.expired(3).await?.is_empty());
    sqlx::query("DELETE FROM schedules")
        .execute(&mut store.db)
        .await?;
    assert!(store.expired(10).await?.is_empty());
    pool.close().await;
    Ok(())
}

#[tokio::test]
async fn resume_after_rotation() -> Test {
    for manual in [true, false] {
        let dir = tempfile::tempdir()?;
        let times = Times::new();
        let (mut host, mut rx) = connected()?;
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
        let e = open(&dir.path().join("db"), host, &times).await?;
        let id = e.create_connection("test", input("db")).await?.id;
        let bound = |name, catch_up| ScheduleInput {
            connection_id: Some(id),
            input: json!({}),
            catch_up,
            ..plan(name, "0 2 * * *")
        };
        let strict = e
            .create_schedule("test", "test_connection", bound("strict", false))
            .await?
            .id;
        let lenient = e
            .create_schedule("test", "test_connection", bound("lenient", true))
            .await?
            .id;
        let preview = e
            .create_with_connection("test", "rotate_preview", json!({}), Some(id))
            .await?
            .summary
            .id;
        reply(call(&mut rx, preview).await?, success())?;
        finished(&e, preview).await?;
        let rotation = e
            .rotate(
                id,
                [(
                    "password".into(),
                    custos_protocol::Secret::new("replacement".into()),
                )]
                .into(),
                json!({}),
                Some(Confirmation {
                    name: Some("db".into()),
                    preview_task: Some(preview),
                }),
            )
            .await?
            .summary
            .id;
        let c = call(&mut rx, rotation).await?;
        times.pass(FIRST + HOUR);
        settle(&e, &times).await?;
        for s in [strict, lenient] {
            assert!(runs(&e, s).await?.is_empty());
            assert!(e.schedule(s).await?.next_at.is_none());
        }
        reply(
            c,
            if manual {
                Err(Error::Exited)
            } else {
                success()
            },
        )?;
        finished(&e, rotation).await?;
        if manual {
            let probe = e.probe(id, false).await?.summary.id;
            reply(call(&mut rx, probe).await?, success())?;
            finished(&e, probe).await?;
            e.resolve_rotation(id, false, None).await?;
        }
        // 不再发送唤醒调度的请求，在周期检查前就应收到补跑。
        let Some(Command::Invoke(c)) = timeout(Duration::from_secs(8), rx.recv()).await? else {
            return Err("missing catch-up".into());
        };
        reply(c, success())?;
        assert_eq!(
            runs(&e, strict).await?,
            [entry("scheduled", "missed", FIRST)]
        );
        assert_eq!(
            runs(&e, lenient).await?,
            [entry("catch_up", "started", FIRST)]
        );
        assert_eq!(e.schedule(lenient).await?.next_at, Some(FIRST + DAY));
        stop(e, rx).await?;
    }
    Ok(())
}
