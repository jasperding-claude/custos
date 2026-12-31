//! 只保留短时计数基线，不持有连接、账号或密码。进程重启后第一点速率为空。
use super::{
    Db, Result,
    client::{QUERY, text},
};
use custos_plugin_sdk::Context;
use mysql_async::Row;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Instant, SystemTime},
};

struct Counters {
    server: String,
    uptime: u64,
    queries: Option<u64>,
    slow: Option<u64>,
    wall: SystemTime,
    mono: Instant,
}
static PREVIOUS: LazyLock<Mutex<HashMap<i64, Counters>>> = LazyLock::new(Mutex::default);

impl Counters {
    fn rates(&self, old: &Self) -> (Option<f64>, Option<f64>) {
        let elapsed = self.mono.saturating_duration_since(old.mono).as_secs_f64();
        let wall = self
            .wall
            .duration_since(old.wall)
            .unwrap_or_default()
            .as_secs_f64();
        if self.server != old.server
            || !(20.0..=45.0).contains(&elapsed)
            || (elapsed - wall).abs() > 2.
            || self
                .uptime
                .checked_sub(old.uptime)
                .is_none_or(|d| (d as f64 - elapsed).abs() > 2.)
        {
            return (None, None);
        }
        let rate =
            |now: Option<u64>, prev: Option<u64>| Some(now?.checked_sub(prev?)? as f64 / elapsed);
        (rate(self.queries, old.queries), rate(self.slow, old.slow))
    }
}
// 权限不足只让相应分项不可用。超时、断线、认证错误仍由核心退避。
fn optional(rows: Result<Vec<Row>>) -> Result<Vec<Row>> {
    match rows {
        Err(e) if e.reason == "permission_denied" => Ok(vec![]),
        result => result,
    }
}

pub async fn sample(ctx: &Context, db: &mut Db) -> Result {
    let rows = optional(
        db.rows(
            "SHOW GLOBAL STATUS WHERE Variable_name IN ('Threads_connected','Threads_running',\
        'Innodb_row_lock_current_waits','Queries','Slow_queries','Uptime')",
            (),
            QUERY,
        )
        .await,
    )?;
    let status: HashMap<_, _> = rows
        .iter()
        .filter_map(|r| {
            Some((
                text(r, 0)?.to_ascii_lowercase(),
                text(r, 1)?.parse::<u64>().ok()?,
            ))
        })
        .collect();
    let get = |k: &str| status.get(k).copied();
    let mono = Instant::now();
    let wall = SystemTime::now();
    let variables = optional(
        db.rows(
            "SELECT @@global.max_connections, @@global.server_uuid",
            (),
            QUERY,
        )
        .await,
    )?;
    let max = variables
        .first()
        .and_then(|r| text(r, 0)?.parse::<u64>().ok());
    let mut rates = (None, None);
    if let (Some(id), Some(server), Some(uptime)) = (
        ctx.connection().and_then(|c| c.id),
        variables.first().and_then(|r| text(r, 1)),
        get("uptime"),
    ) {
        let current = Counters {
            server,
            uptime,
            queries: get("queries"),
            slow: get("slow_queries"),
            wall,
            mono,
        };
        let mut previous = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
        previous.retain(|_, p| mono.saturating_duration_since(p.mono).as_secs() <= 45);
        if let Some(old) = previous.get(&id) {
            rates = current.rates(old);
        }
        previous.insert(id, current);
    }
    Ok(json!({"metrics":[
        {"id":"connections","title":"连接数","unit":"个","value":get("threads_connected"),"max":max},
        {"id":"queries","title":"每秒查询","unit":"次/秒","value":rates.0},
        {"id":"running","title":"正在执行","unit":"个","value":get("threads_running")},
        {"id":"waits","title":"锁等待","unit":"个","value":get("innodb_row_lock_current_waits")},
        {"id":"slow","title":"慢查询","unit":"次/分","value":rates.1.map(|v|v*60.)}
    ]}))
}

#[test]
fn rate_discontinuities() {
    use std::time::Duration;
    let mono = Instant::now();
    let make = |t, u, q| Counters {
        server: "a".into(),
        mono: mono + Duration::from_secs(t),
        wall: SystemTime::UNIX_EPOCH + Duration::from_secs(t),
        uptime: u,
        queries: Some(q),
        slow: Some(t),
    };
    let old = make(0, 60, 10);
    assert_eq!(make(30, 90, 70).rates(&old), (Some(2.), Some(1.)));
    assert_eq!(make(30, 90, 1).rates(&old), (None, Some(1.)));
    for p in [make(30, 5, 70), make(2, 62, 70), make(60, 120, 80)] {
        assert_eq!(p.rates(&old), (None, None));
    }
    let mut p = make(30, 90, 70);
    p.wall = SystemTime::UNIX_EPOCH;
    assert_eq!(p.rates(&old), (None, None));
    let mut p = make(30, 90, 70);
    p.server = "b".into();
    assert_eq!(p.rates(&old), (None, None));
}

#[test]
fn permission_is_local() {
    let denied = super::Fault::new("permission_denied", "权限不足");
    assert!(optional(Err(denied)).is_ok_and(|rows| rows.is_empty()));
    assert!(optional(Err(super::Fault::timeout())).is_err());
}
