use super::*;
use serde::Deserialize;
use sqlx::{
    ConnectOptions, Row, SqliteConnection,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::collections::HashSet;
use tokio::{sync::Semaphore, time::Instant};
const PERIOD: i64 = 30_000;
const HOUR: i64 = 3_600_000;
const WEEK: i64 = 168 * HOUR;
const WINDOW: i64 = 300_000;
const LIMIT: usize = 16;

pub(super) async fn open(path: &Path) -> Result<(SqliteConnection, SqlitePool)> {
    let mut filename = path.as_os_str().to_owned();
    filename.push(".metrics");

    if let Ok(pair) = connect(filename.clone()).await {
        return Ok(pair);
    }
    let original = filename.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        use std::fs;
        let mut backup = original.clone();
        backup.push(format!(
            ".backup-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let backup = Path::new(&backup);
        let mut files = Vec::new();
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = original.clone();
            name.push(suffix);
            match fs::symlink_metadata(&name) {
                Ok(m) if m.is_file() => files.push((name, backup.join(format!("metrics{suffix}")))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => return Err(std::io::ErrorKind::InvalidInput.into()),
            }
        }
        if !files.is_empty() {
            fs::create_dir(backup)?;
            for (from, to) in files.into_iter().rev() {
                fs::rename(from, to)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| TaskError::Storage)?
    .map_err(|_| TaskError::Storage)?;
    connect(filename).await
}
async fn connect(filename: std::ffi::OsString) -> Result<(SqliteConnection, SqlitePool)> {
    let options = tokio::task::spawn_blocking(move || {
        custos_platform::prepare_database(Path::new(&filename))?;
        Ok::<_, std::io::Error>(
            SqliteConnectOptions::new()
                .filename(filename)
                .journal_mode(SqliteJournalMode::Wal)
                .disable_statement_logging(),
        )
    })
    .await
    .map_err(|_| TaskError::Storage)?
    .map_err(|_| TaskError::Storage)?;
    let mut db = options.connect().await?;
    if initialize(&mut db).await.is_err() {
        let _ = db.close().await;
        return Err(TaskError::Storage);
    }
    let pool = SqlitePoolOptions::new()
        .max_connections(3)
        .connect_with(options.read_only(true))
        .await?;
    Ok((db, pool))
}
async fn initialize(db: &mut SqliteConnection) -> Result<()> {
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *db)
        .await?;
    let empty: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)")
        .fetch_one(&mut *db)
        .await?;
    if version == 1 {
        let status: String = sqlx::query_scalar("PRAGMA quick_check(1)")
            .fetch_one(&mut *db)
            .await?;
        if status != "ok" {
            return Err(TaskError::Storage);
        }
        sqlx::query("SELECT cid,version,at,failures,auth FROM state LIMIT 0")
            .execute(&mut *db)
            .await?;
        sqlx::query("SELECT cid,at,metric,ord,title,unit,cap,total,n,first,last,broken,coarse FROM samples LIMIT 0").execute(db).await?;
        return Ok(());
    }
    if version != 0 || !empty {
        return Err(TaskError::Storage);
    }
    sqlx::raw_sql(
        "BEGIN;
        CREATE TABLE IF NOT EXISTS state(
          cid INTEGER PRIMARY KEY, version INTEGER, at INTEGER, failures INTEGER, auth INTEGER);
        CREATE TABLE IF NOT EXISTS samples(
          cid INTEGER, at INTEGER, metric TEXT, ord INTEGER, title TEXT, unit TEXT, cap REAL,
          total REAL, n INTEGER, first INTEGER, last INTEGER, broken INTEGER, coarse INTEGER,
          PRIMARY KEY(cid,at,metric)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS by_age ON samples(at);
        CREATE INDEX IF NOT EXISTS raw_age ON samples(at) WHERE coarse=0;
    PRAGMA user_version=1;
    COMMIT;",
    )
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Deserialize)]
struct Metric {
    id: String,
    title: String,
    unit: String,
    value: Option<f64>,
    max: Option<f64>,
}
fn decode(mut output: Value) -> Option<Vec<Metric>> {
    let values = output.get_mut("metrics")?.take();
    if !(1..=LIMIT).contains(&values.as_array()?.len()) {
        return None;
    }
    let metrics: Vec<Metric> = serde_json::from_value(values).ok()?;
    let mut ids = HashSet::new();
    for m in &metrics {
        if m.id.is_empty()
            || !ids.insert(&m.id)
            || m.id.len() > 64
            || m.title.len() > 128
            || m.unit.len() > 32
            || [m.value, m.max]
                .into_iter()
                .flatten()
                .any(|v| !v.is_finite() || v.abs() > 1e100)
        {
            return None;
        }
    }
    Some(metrics)
}

struct Sample {
    id: i64,
    version: i64,
    at: i64,
    failures: i64,
    auth: bool,
    broken: bool,
    values: Vec<Metric>,
}

async fn write(db: &mut SqliteConnection, batch: &[Sample]) -> Result<()> {
    let mut tx = db.begin().await?;
    for s in batch {
        let updated = sqlx::query(
            "INSERT INTO state VALUES(?,?,?,?,?) ON CONFLICT(cid) DO UPDATE SET
            version=excluded.version,at=excluded.at,failures=excluded.failures,auth=excluded.auth
            WHERE excluded.at>state.at",
        )
        .bind(s.id)
        .bind(s.version)
        .bind(s.at)
        .bind(s.failures)
        .bind(s.auth)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            continue;
        }
        let gap = Metric {
            id: String::new(),
            title: String::new(),
            unit: String::new(),
            value: None,
            max: None,
        };
        let values = if s.values.is_empty() {
            std::slice::from_ref(&gap)
        } else {
            &s.values
        };
        let mut query = sqlx::QueryBuilder::new("INSERT INTO samples ");
        query.push_values(values.iter().enumerate(), |mut b, (i, m)| {
            b.push_bind(s.id)
                .push_bind(s.at)
                .push_bind(&m.id)
                .push_bind(i as i64)
                .push_bind(&m.title)
                .push_bind(&m.unit)
                .push_bind(m.max)
                .push_bind(m.value)
                .push_bind(m.value.is_some())
                .push_bind(s.at)
                .push_bind(s.at)
                .push_bind(s.broken || m.value.is_none())
                .push_bind(false);
        });
        query.build().execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn compact(db: &mut SqliteConnection, now: i64) -> Result<bool> {
    let end = (now - HOUR).div_euclid(WINDOW) * WINDOW;
    let Some((id, start)) = sqlx::query_as::<_, (i64, i64)>(
        "SELECT cid,at/300000*300000 FROM samples
        WHERE coarse=0 AND at<? ORDER BY at LIMIT 1",
    )
    .bind(end)
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(false);
    };
    let mut tx = db.begin().await?;
    sqlx::query("CREATE TEMP TABLE IF NOT EXISTS rollup AS SELECT * FROM samples WHERE 0")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM rollup").execute(&mut *tx).await?;
    sqlx::query("INSERT INTO rollup SELECT cid,?2,metric,ord,title,unit,cap,
        SUM(total),SUM(n),MIN(first),MAX(last),MAX(broken) OR MAX(last)-MIN(first)>(COUNT(*)-1)*30000+15000,1
        FROM samples WHERE cid=?1 AND at>=?2 AND at<?3 GROUP BY metric")
        .bind(id).bind(start).bind(start+WINDOW).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM samples WHERE cid=? AND at>=? AND at<?")
        .bind(id)
        .bind(start)
        .bind(start + WINDOW)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO samples SELECT * FROM rollup")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

async fn cleanup(db: &mut SqliteConnection, now: i64, existing: &HashSet<i64>) -> Result<()> {
    sqlx::query(
        "DELETE FROM samples WHERE (cid,at,metric) IN
        (SELECT cid,at,metric FROM samples WHERE at<? ORDER BY at LIMIT 512)",
    )
    .bind(now - WEEK)
    .execute(&mut *db)
    .await?;
    let ids: Vec<i64> = sqlx::query_scalar("SELECT cid FROM state")
        .fetch_all(&mut *db)
        .await?;
    if let Some(id) = ids.into_iter().find(|id| !existing.contains(id)) {
        sqlx::query(
            "DELETE FROM samples WHERE (cid,at,metric) IN
            (SELECT cid,at,metric FROM samples WHERE cid=? LIMIT 512)",
        )
        .bind(id)
        .execute(&mut *db)
        .await?;
        sqlx::query(
            "DELETE FROM state WHERE cid=?1 AND NOT EXISTS(SELECT 1 FROM samples WHERE cid=?1)",
        )
        .bind(id)
        .execute(db)
        .await?;
    }
    Ok(())
}

#[derive(Serialize)]
pub struct History {
    now: i64,
    waiting_unlock: bool,
    auth_failed: bool,
    failed: bool,
    series: Vec<Series>,
}
#[derive(Serialize)]
struct Series {
    id: String,
    title: String,
    unit: String,
    max: Option<f64>,
    points: Vec<(i64, Option<f64>, bool)>,
}

async fn read(pool: &SqlitePool, id: i64, version: i64, hours: u16, now: i64) -> Result<History> {
    let step = match hours {
        1 => PERIOD,
        24 => WINDOW,
        168 => WINDOW * 4,
        _ => {
            return Err(TaskError::InvalidInput {
                path: "/hours".into(),
                rule: "range".into(),
            });
        }
    };
    let (auth_failed, failed) =
        sqlx::query_as("SELECT auth,failures>0 FROM state WHERE cid=? AND version=?")
            .bind(id)
            .bind(version)
            .fetch_optional(pool)
            .await?
            .unwrap_or_default();
    let rows = sqlx::query(
        "SELECT metric,ord,title,unit,cap,SUM(total)/NULLIF(SUM(n),0) value,
        MIN(first) lo, MAX(last) hi,MAX(broken) OR MAX(last)-MIN(first)>(SUM(n)-1)*30000+15000 gap
        FROM samples WHERE cid=? AND at>=? AND at<=? AND metric!=''
        GROUP BY metric,at/? ORDER BY metric,lo",
    )
    .bind(id)
    .bind(now - i64::from(hours) * HOUR)
    .bind(now)
    .bind(step)
    .fetch_all(pool)
    .await?;
    let mut ordered: Vec<(i64, Series)> = vec![];
    let mut previous = None;
    for r in rows {
        let key: &str = r.try_get("metric")?;
        if ordered.last().is_none_or(|(_, s)| s.id != key) {
            if ordered.len() == LIMIT {
                break;
            }
            ordered.push((
                0,
                Series {
                    id: key.into(),
                    title: String::new(),
                    unit: String::new(),
                    max: None,
                    points: vec![],
                },
            ));
            previous = None;
        }
        let (order, s) = ordered.last_mut().ok_or(TaskError::Storage)?;
        *order = r.try_get("ord")?;
        s.title = r.try_get("title")?;
        s.unit = r.try_get("unit")?;
        s.max = r.try_get("cap")?;
        let lo: i64 = r.try_get("lo")?;
        let hi: i64 = r.try_get("hi")?;
        let gap: bool = r.try_get("gap")?;
        let broken = gap || previous.is_none_or(|last| lo - last > 45_000);
        let value = r.try_get("value")?;
        s.points.push((lo + (hi - lo) / 2, value, broken));
        previous = (!gap || (lo == hi && value.is_some())).then_some(hi);
    }
    ordered.sort_by_key(|e| e.0);
    Ok(History {
        waiting_unlock: false,
        now,
        auth_failed,
        failed,
        series: ordered.into_iter().map(|(_, s)| s).collect(),
    })
}
impl TaskEngine {
    pub async fn metrics(&self, id: i64, hours: u16) -> Result<History> {
        let c = self.connection(id).await?;
        let pool = self.history.as_ref().ok_or(TaskError::MetricsUnavailable)?;
        let mut h = read(pool, id, c.version, hours, (self.clock)().0)
            .await
            .map_err(|e| match e {
                TaskError::Storage => TaskError::MetricsUnavailable,
                _ => e,
            })?;
        h.waiting_unlock = !c.secrets.is_empty() && !self.keys.cached().await;
        Ok(h)
    }

    pub(super) async fn pause_collection(
        &self,
        id: i64,
    ) -> Result<tokio::sync::OwnedMutexGuard<Option<watch::Sender<()>>>> {
        let mut guard = self.collection_gates.gate(id)?.lock_owned().await;
        if let Some(cancel) = guard.as_ref() {
            cancel.send_replace(());
            cancel.closed().await;
        }
        *guard = None;
        Ok(guard)
    }
}

pub(super) type Control = tokio::sync::Mutex<Option<watch::Sender<()>>>;
struct Source {
    host: Arc<PluginHost>,
    readers: SqlitePool,
    keys: Arc<crypto::Keys>,
    views: Arc<views::Queries>,
    gates: Arc<views::Gates<Control>>,
}
impl Source {
    fn action(&self, plugin: &str) -> Option<&str> {
        let m = &self.host.clients.get(plugin)?.plugin.manifest;
        let name = m.metrics.as_deref()?;
        m.actions
            .iter()
            .any(|a| a.id == name && a.connection && a.risk == Risk::Safe)
            .then_some(name)
    }

    async fn invoke(
        &self,
        id: i64,
        version: i64,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<Outcome> {
        let control = self.gates.gate(id)?;
        let (cancel, mut stop) = watch::channel(());
        {
            let mut guard = control.try_lock().map_err(|_| TaskError::Pending)?;
            if guard.as_ref().is_some_and(|tx| tx.receiver_count() != 0) {
                return Err(TaskError::Pending);
            }
            *guard = Some(cancel);
        }
        tokio::select! {
            biased;
            _=stop.changed()=>Err(TaskError::Pending),
            result=self.collect(id,version,permit)=>result
        }
    }
    async fn collect(
        &self,
        id: i64,
        version: i64,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<Outcome> {
        let _rotation = self
            .views
            .gates
            .gate(id)?
            .try_read_owned()
            .map_err(|_| TaskError::Pending)?;
        let snapshot = connections::Snapshot::read(&mut *self.readers.acquire().await?, id).await?;
        if (snapshot.requires_key() && !self.keys.cached().await)
            || !snapshot.data.metrics_enabled
            || snapshot.data.version != version
            || snapshot.data.rotation_task.is_some()
        {
            return Err(TaskError::Pending);
        }
        let plugin = snapshot.data.plugin.clone();
        let action = self.action(&plugin).ok_or(TaskError::Unknown)?;
        let (_, mut params) = checked(&self.host, &plugin, action, serde_json::json!({})).await?;
        let credentials = snapshot
            .resolve(&self.host, &plugin, &self.keys, None)
            .await?;
        params.connection = crate::redact::wire(&credentials);
        params.task_id = format!(
            "metric-{}",
            self.host
                .next
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let (events, mut stream) = mpsc::channel(8);
        let (reply, mut guard) = self
            .host
            .enqueue(&plugin, params, events, Some(permit))
            .await
            .map_err(|_| TaskError::Closed)?;
        while stream.recv().await.is_some() {}
        let result = reply.await.unwrap_or(Err(Error::Closed));
        guard.0 = None;
        Ok(result)
    }
}

fn delay(failures: i64) -> i64 {
    (PERIOD << failures.clamp(0, 4)).min(300_000)
}
struct Plan {
    version: i64,
    last: i64,
    failures: i64,
    due: Instant,
    busy: bool,
    auth: bool,
    broken: bool,
}

struct Collector {
    db: SqliteConnection,
    clock: Clock,
    source: Arc<Source>,
    plans: HashMap<i64, Plan>,
    slots: Arc<Semaphore>,
    jobs: tokio::task::JoinSet<Sample>,
    batch: Vec<Sample>,
}

impl Collector {
    async fn refresh(&mut self) -> Result<()> {
        let rows: Vec<(i64, i64, String, bool,bool)> = sqlx::query_as(
            "SELECT id,version,plugin,metrics_enabled AND rotation_task IS NULL, EXISTS(SELECT 1 FROM connection_secrets WHERE connection_id=connections.id)
             FROM connections ORDER BY id",
        )
        .fetch_all(&self.source.readers)
        .await?;
        let existing = rows.iter().map(|r| r.0).collect();
        let now = (self.clock)().0;
        cleanup(&mut self.db, now, &existing).await?;
        let mut active = HashSet::new();
        let unlocked = self.source.keys.cached().await;
        for (id, version, plugin, enabled, protected) in rows {
            if (protected && !unlocked) || !enabled || self.source.action(&plugin).is_none() {
                continue;
            }
            active.insert(id);
            if self
                .plans
                .get(&id)
                .is_some_and(|p| p.version == version && !p.auth)
            {
                continue;
            }
            let state: Option<(i64, i64, i64, bool)> =
                sqlx::query_as("SELECT version,at,failures,auth FROM state WHERE cid=?")
                    .bind(id)
                    .fetch_optional(&mut self.db)
                    .await?;
            let (old, last, mut failures, mut auth) = state.unwrap_or_default();
            if auth && version == old {
                let tested:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE connection_id=? AND connection_version=? AND connection_test AND state='succeeded' AND ended_at>?)")
                    .bind(id).bind(version).bind(last).fetch_one(&self.source.readers).await?;
                if tested {
                    sqlx::query("UPDATE state SET auth=0, failures=0 WHERE cid=?")
                        .bind(id)
                        .execute(&mut self.db)
                        .await?;
                    auth = false;
                    failures = 0;
                }
            }
            if version != old {
                failures = 0;
                auth = false
            }
            let wait = if old == 0 {
                0
            } else {
                (last + delay(failures) - now).clamp(0, 300_000)
            };
            self.plans.insert(
                id,
                Plan {
                    version,
                    last,
                    failures,
                    auth,
                    busy: false,
                    broken: last > now || (old != version && old != 0),
                    due: Instant::now() + Duration::from_millis(wait as u64),
                },
            );
        }
        self.plans.retain(|id, _| active.contains(id));
        Ok(())
    }

    fn dispatch(&mut self) {
        let at = (self.clock)().0;
        let now = Instant::now();
        let Ok(permit) = self.slots.clone().try_acquire_owned() else {
            return;
        };
        let Some((&id, plan)) = self
            .plans
            .iter_mut()
            .filter(|(_, p)| !p.busy && !p.auth && p.due <= now)
            .min_by_key(|(_, p)| p.due)
        else {
            return;
        };
        if at < plan.last + PERIOD && plan.last != 0 {
            plan.broken |= at < plan.last + PERIOD - 2_000;
            let wait = (plan.last + PERIOD - at).min(PERIOD);
            plan.due = now + Duration::from_millis(wait as u64);
            return;
        }
        plan.busy = true;
        plan.due = now + Duration::from_millis(PERIOD as u64);
        let source = self.source.clone();
        let version = plan.version;
        let failures = plan.failures;
        let broken = plan.broken || failures > 0;
        self.jobs.spawn(async move {
            let result =
                tokio::time::timeout(Duration::from_secs(25), source.invoke(id, version, permit))
                    .await;
            let auth =
                matches!(&result, Ok(Ok(Err(Error::Action(e)))) if e.code == code::AUTH_FAILED);
            let values = result
                .ok()
                .and_then(Result::ok)
                .and_then(|r| r.ok())
                .and_then(|r| decode(r.output));
            Sample {
                id,
                version,
                at,
                broken,
                auth,
                failures: if values.is_some() {
                    0
                } else {
                    (failures + 1).min(4)
                },
                values: values.unwrap_or_default(),
            }
        });
    }

    fn drain(&mut self) {
        while let Some(result) = self.jobs.try_join_next() {
            let Ok(item) = result else { continue };
            if let Some(plan) = self.plans.get_mut(&item.id)
                && plan.version == item.version
            {
                plan.failures = item.failures;
                plan.last = item.at;
                plan.auth = item.auth;
                plan.broken = false;
                plan.busy = false;
                plan.due += Duration::from_millis((delay(item.failures) - PERIOD) as u64);
                self.batch.push(item);
            }
        }
    }

    async fn flush(&mut self) -> Result<()> {
        if !self.batch.is_empty() {
            write(&mut self.db, &self.batch).await?;
            self.batch.clear();
        }
        Ok(())
    }

    async fn tick(&mut self, cycle: u8) -> Result<()> {
        self.drain();
        if cycle.is_multiple_of(4) || self.batch.iter().any(|s| s.auth) {
            self.flush().await?;
        }
        if cycle == 0 {
            self.refresh().await?;
            for _ in 0..32 {
                if !compact(&mut self.db, (self.clock)().0).await? {
                    break;
                }
            }
        }
        self.dispatch();
        Ok(())
    }
}

pub(super) fn start(engine: &TaskEngine, db: SqliteConnection) -> tokio::task::JoinHandle<()> {
    let source = Arc::new(Source {
        host: engine.host.clone(),
        readers: engine.readers.clone(),
        keys: engine.keys.clone(),
        views: engine.views.clone(),
        gates: engine.collection_gates.clone(),
    });
    let mut collector = Collector {
        db,
        source,
        clock: engine.clock.clone(),
        plans: HashMap::new(),
        slots: Arc::new(Semaphore::new(4)),
        jobs: Default::default(),
        batch: Vec::new(),
    };
    let mut stop = engine.stop.subscribe();
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(Duration::from_millis(250));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut cycle = 0;
        loop {
            tokio::select! {
                biased;
                _=stop.changed()=>break,
                _=timer.tick()=>{}
            }
            if collector.tick(cycle).await.is_err() {
                timer.reset_after(Duration::from_secs(30));
                cycle = 0;
            } else {
                cycle = (cycle + 1) % 12
            }
        }
        collector.drain();
        let _ = collector.flush().await;
        collector.jobs.shutdown().await;
        let _ = collector.db.close().await;
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    type Test = std::result::Result<(), Box<dyn std::error::Error>>;
    #[tokio::test]
    async fn sqlx_08_sample_is_recovered_from_wal() -> Test {
        for with_wal in [false, true] {
            let dir = crate::tasks::tests::legacy_database("tasks.db.metrics", with_wal).await?;
            let (db, pool) = open(&dir.path().join("tasks.db")).await?;
            let at = 1_700_000_000_000;
            let history = read(&pool, 1, 1, 1, at).await?;
            assert_eq!(history.series.len(), usize::from(with_wal));
            if with_wal {
                assert_eq!(history.series[0].id, "a");
                assert_eq!(history.series[0].points, [(at, Some(42.5), true)]);
            }
            pool.close().await;
            db.close().await?;
        }
        Ok(())
    }
    fn sample(at: i64, value: Option<f64>) -> Sample {
        Sample {
            id: 1,
            version: 1,
            at,
            broken: false,
            failures: 0,
            auth: false,
            values: vec![Metric {
                id: "a".into(),
                title: "指标".into(),
                unit: "次".into(),
                max: None,
                value,
            }],
        }
    }
    #[tokio::test]
    async fn restart_gaps_retention_and_deletion() -> Test {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("db");
        let (mut db, pool) = open(&path).await?;
        let start = WEEK;
        write(
            &mut db,
            &[
                sample(start, Some(1.)),
                sample(start + PERIOD, None),
                sample(start + 2 * PERIOD, Some(5.)),
                sample(start + WINDOW, Some(6.)),
            ],
        )
        .await?;
        assert!(!compact(&mut db, start + HOUR + WINDOW - 1).await?);
        let history = read(&pool, 1, 1, 1, start + WINDOW).await?;
        assert_eq!(history.series[0].points.len(), 4);
        assert!(history.series[0].points[2].2);
        pool.close().await;
        db.close().await?;
        let (mut db, pool) = open(&path).await?;
        write(
            &mut db,
            &[
                sample(start, Some(200.)),
                sample(start + WINDOW + PERIOD, Some(12.)),
            ],
        )
        .await?;
        assert!(compact(&mut db, start + HOUR + WINDOW).await?);
        assert!(!compact(&mut db, start + HOUR + WINDOW).await?);
        let history = read(&pool, 1, 1, 24, start + 2 * HOUR).await?;
        let points = &history.series[0].points;
        assert_eq!(points.len(), 2);
        assert_eq!(points[0].1, Some(3.));
        assert_eq!(points[1].1, Some(9.));
        assert!(points[1].2);
        assert_eq!(
            read(&pool, 1, 1, 168, start + 2 * HOUR).await?.series[0].points[0].1,
            Some(6.)
        );
        cleanup(&mut db, start + WEEK + 1, &HashSet::from([1])).await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM samples")
                .fetch_one(&pool)
                .await?,
            2
        );
        cleanup(&mut db, start + WEEK + 1, &HashSet::new()).await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM samples")
                .fetch_one(&pool)
                .await?,
            0
        );
        Ok(())
    }

    #[test]
    fn network_backoff() {
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(delay),
            [30000, 60000, 120000, 240000, 300000, 300000]
        );
    }

    #[tokio::test]
    #[ignore = "本地容量和耗时测量"]
    async fn measure_week() -> Test {
        let dir = tempfile::tempdir()?;
        let (mut db, pool) = open(&dir.path().join("db")).await?;
        let start = 1_767_225_600_000_i64;
        for hour in 0..168 {
            sqlx::query("WITH RECURSIVE
                c(id) AS (VALUES(1) UNION ALL SELECT id+1 FROM c WHERE id<10),
                t(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM t WHERE i<119),
                m(k,o,title,u,cap) AS (VALUES('connections',0,'连接数','个',500),('queries',1,'每秒查询','次/秒',NULL),
                    ('running',2,'正在执行','个',NULL),('waits',3,'锁等待','个',NULL),('slow',4,'慢查询','次/分',NULL))
                INSERT INTO samples SELECT id,?1+i*30000+id*1000,k,o,title,u,cap,(id+i+o)*1.23,1,
                    ?1+i*30000+id*1000,?1+i*30000+id*1000,0,0 FROM c,t,m")
                .bind(start+hour*HOUR).execute(&mut db).await?;
            while compact(&mut db, start + (hour + 1) * HOUR).await? {}
        }
        sqlx::query("INSERT INTO state SELECT cid,1,MAX(at),0,0 FROM samples GROUP BY cid")
            .execute(&mut db)
            .await?;
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&mut db)
            .await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM samples")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 106200);
        eprintln!(
            "{count} rows {} bytes",
            std::fs::metadata(dir.path().join("db.metrics"))?.len()
        );
        for hours in [1, 24, 168] {
            let mut elapsed = vec![];
            for i in 0..30 {
                let began = Instant::now();
                let history = read(&pool, i % 10 + 1, 1, hours, start + WEEK).await?;
                elapsed.push(began.elapsed());
                assert_eq!(history.series.len(), 5);
                assert!(history.series.iter().all(|s| s.points.len() <= 505));
            }
            elapsed.sort();
            eprintln!("{hours}h median {:?} p95 {:?}", elapsed[15], elapsed[28]);
        }
        Ok(())
    }
}
