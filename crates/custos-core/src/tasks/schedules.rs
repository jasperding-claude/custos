//! 定时任务。触发记录、任务与下次执行时间在同一事务中写入，中断后不重复也不遗漏。
use super::*;
use cron::Cron;
use jiff::{Timestamp, tz::TimeZone};
use sqlx::{Connection as _, Row, SqliteConnection, sqlite::SqliteRow};

const MINUTE: i64 = 60_000;
/// 晚于计划时刻不超过此值，视为准时。
const GRACE: i64 = 2 * MINUTE;
/// 只补最近一天内错过的执行。
const CATCH_UP: i64 = 24 * 60 * MINUTE;
/// 墙钟与单调钟的差值变化超过此值，视为系统时间被调整或刚从睡眠恢复。
const DRIFT: i64 = 30_000;
/// 最长检查间隔。没有到期的计划时只读取时钟。
const CHECK: Duration = Duration::from_secs(20);

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleInput {
    pub name: String,
    pub connection_id: Option<i64>,
    pub input: Value,
    pub cron: String,
    /// 缺省为本机时区。
    pub zone: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub catch_up: bool,
    pub keep_count: Option<i64>,
    pub keep_days: Option<i64>,
}

#[derive(Serialize, Clone)]
pub struct Problem {
    pub code: String,
    pub message: &'static str,
}

#[derive(Serialize)]
pub struct Schedule {
    pub id: i64,
    pub name: String,
    pub plugin: String,
    pub action: String,
    pub connection_id: Option<i64>,
    pub connection_name: Option<String>,
    pub input: Value,
    pub cron: String,
    pub zone: String,
    pub description: String,
    pub enabled: bool,
    pub catch_up: bool,
    pub keep_count: Option<i64>,
    pub keep_days: Option<i64>,
    pub next_at: Option<i64>,
    /// 需要用户处理，处理前不再执行。
    pub problem: Option<Problem>,
    /// 连续失败的次数。
    pub failures: i64,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_run: Option<ScheduleRun>,
}

#[derive(Serialize)]
pub struct ScheduleRun {
    pub id: i64,
    pub kind: String,
    pub outcome: String,
    pub scheduled_at: i64,
    pub until_at: Option<i64>,
    pub created_at: i64,
    pub task_id: Option<i64>,
    /// 任务的状态。
    pub state: Option<String>,
    pub detail: Option<String>,
}

#[derive(Serialize)]
pub struct SchedulePreview {
    pub description: String,
    pub zone: String,
    pub next: Vec<i64>,
}

pub(super) enum Change {
    Create(Box<Values>, String, String),
    Update(i64, i64, Box<Values>),
    Delete(i64, i64),
}
pub(super) struct Values {
    name: String,
    connection_id: Option<i64>,
    input: String,
    cron: String,
    zone: String,
    enabled: bool,
    catch_up: bool,
    keep_count: Option<i64>,
    keep_days: Option<i64>,
}

/// 可由用户修正的问题。以枚举表示，存储与接口使用其标识。
#[derive(Clone, Copy, PartialEq, Debug)]
enum Code {
    PluginMissing,
    ActionChanged,
    InputInvalid,
    ConnectionMissing,
    BackupMissing,
    ZoneInvalid,
}

impl Code {
    const ALL: [Self; 6] = [
        Self::PluginMissing,
        Self::ActionChanged,
        Self::InputInvalid,
        Self::ConnectionMissing,
        Self::BackupMissing,
        Self::ZoneInvalid,
    ];
    fn describe(self) -> (&'static str, &'static str) {
        match self {
            Self::PluginMissing => ("plugin_missing", "插件没有加载，或不再提供该动作"),
            Self::ActionChanged => ("action_changed", "插件升级后，该动作不能再用于定时执行"),
            Self::InputInvalid => (
                "input_invalid",
                "插件升级后，保存的参数不再有效，请重新填写",
            ),
            Self::ConnectionMissing => ("connection_missing", "连接已被删除或不再适用，请重新选择"),
            Self::BackupMissing => ("backup_missing", "所用的备份已被删除或不可用"),
            Self::ZoneInvalid => ("zone_invalid", "时间规则或时区无法识别，请重新选择"),
        }
    }
    fn message(id: &str) -> &'static str {
        let found = Self::ALL.iter().map(|c| c.describe()).find(|d| d.0 == id);
        found.map_or("该计划需要处理", |d| d.1)
    }
    /// 其余错误与计划本身无关。
    fn of(e: &TaskError) -> Option<Self> {
        Some(match e {
            TaskError::Unknown => Self::PluginMissing,
            TaskError::NotSchedulable => Self::ActionChanged,
            TaskError::InvalidInput { .. } => Self::InputInvalid,
            TaskError::ConnectionMissing | TaskError::ConnectionInvalid => Self::ConnectionMissing,
            TaskError::BackupNotFound
            | TaskError::BackupUnavailable
            | TaskError::BackupMissing
            | TaskError::BackupInvalid => Self::BackupMissing,
            TaskError::InvalidSchedule(_) => Self::ZoneInvalid,
            _ => return None,
        })
    }
}

const SELECT: &str = "SELECT s.*,c.rotation_task IS NOT NULL AS frozen,COALESCE(c.name,s.connection_name) AS current_name,
    r.id AS run_id,r.kind,r.outcome,r.scheduled_at,r.until_at,r.created_at AS run_at,r.task_id,r.detail,t.state
    FROM schedules s LEFT JOIN connections c ON c.id=s.connection_id
    LEFT JOIN schedule_runs r ON r.id=(SELECT max(id) FROM schedule_runs WHERE schedule_id=s.id)
    LEFT JOIN tasks t ON t.id=r.task_id";

fn run(r: &SqliteRow) -> Result<ScheduleRun> {
    Ok(ScheduleRun {
        id: r.try_get("run_id")?,
        kind: r.try_get("kind")?,
        outcome: r.try_get("outcome")?,
        scheduled_at: r.try_get("scheduled_at")?,
        until_at: r.try_get("until_at")?,
        created_at: r.try_get("run_at")?,
        task_id: r.try_get("task_id")?,
        state: r.try_get("state")?,
        detail: r.try_get("detail")?,
    })
}

fn read(r: &SqliteRow) -> Result<Schedule> {
    let cron: String = r.try_get("cron")?;
    Ok(Schedule {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        plugin: r.try_get("plugin")?,
        action: r.try_get("action")?,
        connection_id: r.try_get("connection_id")?,
        connection_name: r.try_get("current_name")?,
        input: serde_json::from_str(r.try_get("input")?)?,
        description: Cron::parse(&cron).map(|c| c.describe()).unwrap_or_default(),
        cron,
        zone: r.try_get("zone")?,
        enabled: r.try_get("enabled")?,
        catch_up: r.try_get("catch_up")?,
        keep_count: r.try_get("keep_count")?,
        keep_days: r.try_get("keep_days")?,
        next_at: if r.try_get("frozen")? {
            None
        } else {
            r.try_get("next_at")?
        },
        problem: if r.try_get("frozen")? {
            Some(Problem {
                code: "credential_pending".into(),
                message: "密码修改中或待确认，已暂停执行",
            })
        } else {
            r.try_get::<Option<String>, _>("problem")?
                .map(|code| Problem {
                    message: Code::message(&code),
                    code,
                })
        },
        failures: r.try_get("failures")?,
        version: r.try_get("version")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
        last_run: r
            .try_get::<Option<i64>, _>("run_id")?
            .map(|_| run(r))
            .transpose()?,
    })
}

async fn load(db: &mut SqliteConnection, id: i64) -> Result<Schedule> {
    let row = sqlx::query(&format!("{SELECT} WHERE s.id=?"))
        .bind(id)
        .fetch_optional(db)
        .await?;
    read(&row.ok_or(TaskError::ScheduleNotFound)?)
}

/// 时间规则与时区。
struct Rule(Cron, TimeZone);
impl Rule {
    fn new(cron: &str, zone: &str) -> Result<Self> {
        Ok(Self(
            Cron::parse(cron).map_err(TaskError::InvalidSchedule)?,
            cron::zone(zone).map_err(TaskError::InvalidSchedule)?,
        ))
    }

    fn after(&self, from: i64) -> Option<i64> {
        let from = Timestamp::from_millisecond(from).ok()?;
        self.0.after(from, &self.1).map(|t| t.as_millisecond())
    }

    /// 晚于 `from` 且尚无记录的首个时刻。
    async fn free(&self, db: &mut SqliteConnection, id: i64, from: i64) -> Result<Option<i64>> {
        let mut from = from;
        while let Some(at) = self.after(from) {
            let done: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM schedule_runs WHERE schedule_id=? AND scheduled_at=? AND kind<>'manual' AND outcome<>'missed')",
            )
            .bind(id)
            .bind(at)
            .fetch_one(&mut *db)
            .await?;
            if !done {
                return Ok(Some(at));
            }
            from = at;
        }
        Ok(None)
    }

    /// 从已到期的时刻 `first` 起，不晚于 `now` 的最后一次及其前一次。
    fn latest(&self, first: i64, now: i64) -> (i64, Option<i64>) {
        let (mut last, mut previous) = (first, None);
        // 更早的不会补跑，跳过以免逐个计算。
        let mut from = first.max(now - CATCH_UP - 60 * MINUTE);
        while let Some(at) = self.after(from).filter(|t| *t <= now) {
            previous = Some(last);
            last = at;
            from = at;
        }
        (last, previous)
    }
}

struct Entry<'a> {
    kind: &'a str,
    outcome: &'a str,
    at: i64,
    until: Option<i64>,
    task: Option<i64>,
    detail: Option<String>,
}
impl Entry<'_> {
    async fn write(self, db: &mut SqliteConnection, id: i64, now: i64) -> Result<()> {
        sqlx::query(
            "INSERT INTO schedule_runs(schedule_id,kind,outcome,scheduled_at,until_at,created_at,task_id,detail)
             VALUES(?,?,?,?,?,?,?,?)",
        )
        .bind(id)
        .bind(self.kind)
        .bind(self.outcome)
        .bind(self.at)
        .bind(self.until)
        .bind(now)
        .bind(self.task)
        .bind(self.detail)
        .execute(db)
        .await?;
        Ok(())
    }
}

async fn active(db: &mut SqliteConnection, id: i64) -> Result<Option<i64>> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM tasks WHERE schedule_id=? AND state IN ('queued','running') LIMIT 1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

impl Store {
    pub(super) async fn schedule_change(&mut self, change: Change) -> Result<Schedule> {
        let now = (self.clock)().0;
        let mut tx = self.db.begin().await?;
        let (existing, event) = match &change {
            Change::Create(..) => (None, "schedule.created"),
            Change::Update(id, version, _) | Change::Delete(id, version) => {
                let s = load(&mut tx, *id).await?;
                if s.version != *version {
                    return Err(TaskError::ScheduleConflict);
                }
                let deleting = matches!(change, Change::Delete(..));
                let event = if deleting {
                    "schedule.deleted"
                } else {
                    "schedule.updated"
                };
                (Some(s), event)
            }
        };
        let (values, plugin, action) = match (change, &existing) {
            (Change::Create(v, plugin, action), _) => (Some(v), plugin, action),
            (Change::Update(_, _, v), Some(s)) => (Some(v), s.plugin.clone(), s.action.clone()),
            (Change::Delete(..), Some(s)) => (None, s.plugin.clone(), s.action.clone()),
            _ => return Err(TaskError::Storage),
        };
        let id = existing.as_ref().map(|s| s.id);
        let result = if let Some(v) = values {
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM schedules WHERE name=? AND id IS NOT ?)",
            )
            .bind(&v.name)
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
            if taken {
                return Err(TaskError::ScheduleExists);
            }
            let connection = connections::reference(&mut tx, &plugin, v.connection_id).await?;
            let id = match id {
                Some(id) => id,
                None => {
                    sqlx::query(
                        "INSERT INTO schedules(name,plugin,action,input,cron,zone,enabled,catch_up,version,created_at,updated_at)
                         VALUES(?1,?2,?3,'null','','',0,0,0,?4,?4)",
                    )
                    .bind(&v.name)
                    .bind(&plugin)
                    .bind(&action)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?
                    .last_insert_rowid()
                }
            };
            let next = if v.enabled {
                Rule::new(&v.cron, &v.zone)?.free(&mut tx, id, now).await?
            } else {
                None
            };
            sqlx::query(
                "UPDATE schedules SET name=?,connection_id=?,connection_name=?,input=?,cron=?,zone=?,enabled=?,catch_up=?,
                 keep_count=?,keep_days=?,next_at=?,problem=NULL,version=version+1,updated_at=? WHERE id=?",
            )
            .bind(v.name)
            .bind(v.connection_id)
            .bind(connection.map(|c| c.0))
            .bind(v.input)
            .bind(v.cron)
            .bind(v.zone)
            .bind(v.enabled)
            .bind(v.catch_up)
            .bind(v.keep_count)
            .bind(v.keep_days)
            .bind(next)
            .bind(now)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            load(&mut tx, id).await?
        } else {
            sqlx::query("DELETE FROM schedules WHERE id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            existing.ok_or(TaskError::Storage)?
        };
        audit::Record {
            plugin: Some(&plugin),
            action: Some(&action),
            connection_id: result.connection_id,
            connection_name: result.connection_name.as_deref(),
            ..Default::default()
        }
        .write(
            &mut tx,
            event,
            &format!("schedule {} version {}", result.id, result.version),
        )
        .await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn enabled(&mut self) -> Result<Vec<Schedule>> {
        let rows = sqlx::query(&format!(
            "{SELECT} WHERE s.enabled AND c.rotation_task IS NULL ORDER BY s.id"
        ))
        .fetch_all(&mut self.db)
        .await?;
        rows.iter().map(read).collect()
    }

    async fn due(&mut self, now: i64) -> Result<Vec<Schedule>> {
        let sql = format!(
            "{SELECT} WHERE c.rotation_task IS NULL AND s.next_at<=? ORDER BY s.next_at,s.id"
        );
        let rows = sqlx::query(&sql).bind(now).fetch_all(&mut self.db).await?;
        rows.iter().map(read).collect()
    }

    async fn next_due(&mut self) -> Result<Option<i64>> {
        Ok(sqlx::query_scalar("SELECT min(next_at) FROM schedules s LEFT JOIN connections c ON s.connection_id=c.id WHERE c.rotation_task IS NULL")
            .fetch_one(&mut self.db)
            .await?)
    }

    /// 更新问题标记。没有变化时不写入。
    async fn mark(&mut self, s: &Schedule, code: Option<Code>, now: i64) -> Result<()> {
        if s.problem.as_ref().map(|p| p.code.as_str()) == code.map(|c| c.describe().0)
            && (code.is_some() || s.next_at.is_some())
        {
            return Ok(());
        }
        let mut tx = self.db.begin().await?;
        let next = match code {
            Some(_) => None,
            None => {
                Rule::new(&s.cron, &s.zone)?
                    .free(&mut tx, s.id, now)
                    .await?
            }
        };
        sqlx::query("UPDATE schedules SET problem=?,next_at=? WHERE id=?")
            .bind(code.map(|c| c.describe().0))
            .bind(next)
            .bind(s.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// 系统时间回拨后，原来的下次执行时间可能过晚，重新计算。
    async fn realign(&mut self, now: i64) -> Result<()> {
        for s in self.enabled().await? {
            let Some(next) = s.next_at.filter(|t| *t > now) else {
                continue;
            };
            let Ok(rule) = Rule::new(&s.cron, &s.zone) else {
                continue;
            };
            let Some(at) = rule.free(&mut self.db, s.id, now).await? else {
                continue;
            };
            if at < next {
                sqlx::query("UPDATE schedules SET next_at=? WHERE id=?")
                    .bind(at)
                    .bind(s.id)
                    .execute(&mut self.db)
                    .await?;
            }
        }
        Ok(())
    }

    /// 处理一个到期的计划，返回是否新建了任务。
    async fn fire(
        &mut self,
        s: &Schedule,
        now: i64,
        ready: &std::result::Result<Submission, Code>,
    ) -> Result<bool> {
        let Some(first) = s.next_at else {
            return Ok(false);
        };
        let clock = self.clock.clone();
        let mut tx = self.db.begin().await?;
        let rule = match Rule::new(&s.cron, &s.zone) {
            Ok(r) => r,
            Err(_) => {
                drop(tx);
                self.mark(s, Some(Code::ZoneInvalid), now).await?;
                return Ok(false);
            }
        };
        let (at, previous) = rule.latest(first, now);
        let late = now - at;
        let kind = if late <= GRACE {
            "scheduled"
        } else {
            "catch_up"
        };
        let runs = late <= GRACE || (s.catch_up && late <= CATCH_UP);
        // 错过的合并为一条记录。补跑时一并说明，不另记。
        let missed = |until: i64| Entry {
            kind: "scheduled",
            outcome: "missed",
            at: first,
            until: (until > first).then_some(until),
            task: None,
            detail: None,
        };
        let mut problem = None;
        let mut started = false;
        if runs {
            if let Some(until) = previous.filter(|_| !s.catch_up) {
                missed(until).write(&mut tx, s.id, now).await?;
            }
            let mut entry = Entry {
                kind,
                outcome: "started",
                at,
                until: None,
                task: None,
                detail: previous
                    .filter(|_| s.catch_up)
                    .map(|_| "合并了此前错过的执行".into()),
            };
            if let Some(task) = active(&mut tx, s.id).await? {
                entry.outcome = "skipped";
                entry.detail = Some(format!("上一次执行（任务 #{task}）尚未结束"));
            } else {
                let placed = match ready {
                    Ok(submission) => {
                        // 嵌套事务，核对失败时只撤销任务。
                        let mut inner = tx.begin().await?;
                        match Self::place(&mut inner, clock, submission, None).await {
                            Ok(task) => {
                                inner.commit().await?;
                                Ok(task.summary.id)
                            }
                            Err(e) => {
                                inner.rollback().await?;
                                Err(Code::of(&e).ok_or(e)?)
                            }
                        }
                    }
                    Err(code) => Err(*code),
                };
                match placed {
                    Ok(task) => {
                        entry.task = Some(task);
                        started = true;
                    }
                    Err(code) => {
                        entry.outcome = "blocked";
                        entry.detail = Some(code.describe().1.into());
                        problem = Some(code);
                    }
                }
            }
            entry.write(&mut tx, s.id, now).await?;
        } else {
            missed(at).write(&mut tx, s.id, now).await?;
        }
        let next = match problem {
            Some(_) => None,
            None => rule.free(&mut tx, s.id, now).await?,
        };
        sqlx::query("UPDATE schedules SET next_at=?,problem=? WHERE id=?")
            .bind(next)
            .bind(problem.map(|c: Code| c.describe().0))
            .bind(s.id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        if started {
            self.signal.send_replace(Status::Active);
        }
        Ok(started)
    }

    /// 由用户立即执行一次，不影响下次执行时间。
    async fn fire_now(&mut self, id: i64, submission: &Submission) -> Result<Task> {
        let clock = self.clock.clone();
        let now = clock().0;
        let mut tx = self.db.begin().await?;
        if active(&mut tx, id).await?.is_some() {
            return Err(TaskError::ScheduleBusy);
        }
        let task = Self::place(&mut tx, clock, submission, None).await?;
        Entry {
            kind: "manual",
            outcome: "started",
            at: now,
            until: None,
            task: Some(task.summary.id),
            detail: None,
        }
        .write(&mut tx, id, now)
        .await?;
        tx.commit().await?;
        self.signal.send_replace(Status::Active);
        Ok(task)
    }

    /// 任务结束时更新连续失败的次数。用户取消的不计入。
    pub(super) async fn tally(db: &mut SqliteConnection, task: i64, state: &str) -> Result<()> {
        if state == "cancelled" {
            return Ok(());
        }
        sqlx::query(
            "UPDATE schedules SET failures=CASE WHEN ? THEN 0 ELSE failures+1 END
             WHERE id=(SELECT schedule_id FROM tasks WHERE id=?)",
        )
        .bind(state == "succeeded")
        .bind(task)
        .execute(db)
        .await?;
        Ok(())
    }

    /// 该任务所属计划中已过期的备份。最近一次有效的备份始终保留。
    pub(super) async fn expired(&mut self, task: i64) -> Result<Vec<Backup>> {
        let now = (self.clock)().0;
        let rule: Option<(i64, Option<i64>, Option<i64>)> = sqlx::query_as(
            "SELECT s.id,s.keep_count,s.keep_days FROM schedules s JOIN tasks t ON t.schedule_id=s.id WHERE t.id=?",
        )
        .bind(task)
        .fetch_optional(&mut self.db)
        .await?;
        let Some((schedule, count, days)) = rule.filter(|r| r.1.is_some() || r.2.is_some()) else {
            return Ok(vec![]);
        };
        // 校验失败的不计入份数，也不自动删除，留待用户处理。
        let rows: Vec<(i64, i64, bool, bool)> = sqlx::query_as(
            "SELECT b.id,b.created_at,b.locked,b.deleting FROM backups b JOIN tasks t ON t.id=b.id
             WHERE t.schedule_id=? AND b.verified ORDER BY b.id DESC",
        )
        .bind(schedule)
        .fetch_all(&mut self.db)
        .await?;
        let mut kept = 0;
        let mut result = vec![];
        for (id, created, locked, deleting) in rows {
            if !deleting {
                let recent = kept < count.unwrap_or(0).max(1);
                let young = days.is_some_and(|d| now - created < d * 24 * 60 * MINUTE);
                kept += 1;
                if recent || young || locked {
                    continue;
                }
            }
            // 上次删除中断的继续完成。
            result.push(Backup::get(&mut self.db, id).await?);
        }
        Ok(result)
    }
}

/// 按清单与输入定义生成任务，不涉及数据库。
async fn prepare(host: &PluginHost, s: &Schedule) -> Result<Submission> {
    let action = permitted(host, &s.plugin, &s.action, s.connection_id)?;
    let (version, params) = checked(host, &s.plugin, &s.action, s.input.clone()).await?;
    Ok(Submission {
        before: None,
        skipped: false,
        schedule: Some(s.id),
        automatic: true,
        backup_id: backups::reference(host, &s.plugin, &s.action, &params.input)?,
        plugin: s.plugin.clone(),
        version,
        action: params.action,
        input: params.input,
        connection_id: s.connection_id,
        credential: Default::default(),
        risk: action.risk,
        title: action.title.clone(),
        preview: None,
        test: false,
        confirm: None,
    })
}

/// 危险动作须由人预览并确认，不能定时执行。
fn permitted<'a>(
    host: &'a PluginHost,
    plugin: &str,
    action: &str,
    connection: Option<i64>,
) -> Result<&'a custos_protocol::Action> {
    let client = host.clients.get(plugin).ok_or(TaskError::Unknown)?;
    let actions = &client.plugin.manifest.actions;
    let found = actions.iter().find(|a| a.id == action);
    let found = found.ok_or(TaskError::Unknown)?;
    if found.risk == Risk::Dangerous {
        return Err(TaskError::NotSchedulable);
    }
    if found.connection != connection.is_some() {
        return Err(TaskError::ConnectionInvalid);
    }
    Ok(found)
}

/// 调度的进度，仅由写入者使用。
pub(super) struct Timer {
    last: (i64, i64),
    pub at: tokio::time::Instant,
}

type Step<'a, T> = std::pin::Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// 装箱以固定生命周期，否则编译器无法推断整个写入循环为 Send。
impl Runner {
    pub(super) fn begin_schedules(&mut self) -> Step<'_, Timer> {
        Box::pin(self.begin_schedules_inner())
    }
    pub(super) fn tick<'a>(&'a mut self, timer: &'a mut Timer) -> Step<'a, bool> {
        Box::pin(self.tick_inner(timer))
    }
    pub(super) fn run_schedule(&mut self, id: i64) -> Step<'_, Task> {
        Box::pin(self.run_schedule_inner(id))
    }
    pub(super) fn expire(&mut self, task: i64) -> Step<'_, ()> {
        Box::pin(self.expire_inner(task))
    }
}

impl Runner {
    async fn begin_schedules_inner(&mut self) -> Result<Timer> {
        let (now, mono) = (self.store.clock)();
        // 插件可能在停机期间升级、移除或恢复。
        for s in self.persist(async move |db| db.enabled().await).await? {
            let code = match prepare(&self.host, &s).await {
                Ok(sub) => {
                    match connections::reference(&mut self.store.db, &sub.plugin, sub.connection_id)
                        .await
                    {
                        Ok(_) => None,
                        Err(e) => Some(Code::of(&e).ok_or(e)?),
                    }
                }
                Err(TaskError::Closed) => break,
                Err(e) => Some(Code::of(&e).ok_or(e)?),
            };
            let code = code.or(Rule::new(&s.cron, &s.zone).err().map(|_| Code::ZoneInvalid));
            self.persist(async move |db| db.mark(&s, code, now).await)
                .await?;
        }
        self.persist(async move |db| db.realign(now).await).await?;
        Ok(Timer {
            last: (now, mono),
            at: tokio::time::Instant::now(),
        })
    }

    /// 执行到期的计划，返回是否新建了任务。
    async fn tick_inner(&mut self, timer: &mut Timer) -> Result<bool> {
        let (now, mono) = (self.store.clock)();
        let shift = (now - timer.last.0) - (mono - timer.last.1);
        timer.last = (now, mono);
        if shift.abs() > DRIFT {
            self.persist(async move |db| db.realign(now).await).await?;
        }
        let mut started = false;
        for s in self.persist(async move |db| db.due(now).await).await? {
            let submission = match prepare(&self.host, &s).await {
                Ok(sub) => Ok(sub),
                Err(TaskError::Closed) => return Ok(started),
                Err(e) => Err(Code::of(&e).ok_or(e)?),
            };
            started |= self
                .persist(async move |db| db.fire(&s, now, &submission).await)
                .await?;
        }
        self.reset(timer).await?;
        Ok(started)
    }

    /// 确定下次检查的时间。
    async fn reset(&mut self, timer: &mut Timer) -> Result<()> {
        let next = self.persist(async move |db| db.next_due().await).await?;
        let now = (self.store.clock)().0;
        let wait = next.map_or(CHECK, |t| {
            Duration::from_millis(t.saturating_sub(now).max(0) as u64).min(CHECK)
        });
        timer.at = tokio::time::Instant::now() + wait;
        Ok(())
    }

    async fn run_schedule_inner(&mut self, id: i64) -> Result<Task> {
        let s = load(&mut self.store.db, id).await?;
        let submission = Submission {
            automatic: false,
            ..prepare(&self.host, &s).await?
        };
        self.store.fire_now(id, &submission).await
    }

    /// 新备份成功后清理同一计划的旧备份。失败时留待下次，不影响备份的结果。
    async fn expire_inner(&mut self, task: i64) -> Result<()> {
        let old = self.persist(async move |db| db.expired(task).await).await?;
        if !old.is_empty() {
            let requests = self.requests.clone();
            tokio::spawn(async move {
                for b in old {
                    let _ = b.remove(&requests, backups::Edit::Expire).await;
                }
            });
        }
        Ok(())
    }
}

impl TaskEngine {
    pub async fn schedules(&self) -> Result<Vec<Schedule>> {
        let rows = sqlx::query(&format!("{SELECT} ORDER BY s.name"))
            .fetch_all(&self.readers)
            .await?;
        rows.iter().map(read).collect()
    }

    pub async fn schedule(&self, id: i64) -> Result<Schedule> {
        load(&mut *self.readers.acquire().await?, id).await
    }

    async fn values(&self, plugin: &str, action: &str, v: ScheduleInput) -> Result<Box<Values>> {
        let spec = permitted(&self.host, plugin, action, v.connection_id)?;
        let backup = spec.implements.as_deref() == Some("backup.create/v1");
        for (path, value, high) in [
            ("/keep_count", v.keep_count, 1000),
            ("/keep_days", v.keep_days, 3650),
        ] {
            if value.is_some_and(|n| !backup || !(1..=high).contains(&n)) {
                return Err(TaskError::InvalidInput {
                    path: path.into(),
                    rule: format!("backup.create/v1, 1..={high}"),
                });
            }
        }
        let (_, params) = self.validate(plugin, action, v.input).await?;
        let zone = v.zone.unwrap_or_else(cron::local_zone);
        Rule::new(&v.cron, &zone)?;
        Ok(Box::new(Values {
            name: presets::clean_name(&v.name)?,
            connection_id: v.connection_id,
            input: params.input.to_string(),
            cron: v.cron.split_whitespace().collect::<Vec<_>>().join(" "),
            zone,
            enabled: v.enabled,
            catch_up: v.catch_up,
            keep_count: v.keep_count,
            keep_days: v.keep_days,
        }))
    }

    /// 输入以明文持久化，请勿传入敏感值。
    pub async fn create_schedule(
        &self,
        plugin: &str,
        action: &str,
        v: ScheduleInput,
    ) -> Result<Schedule> {
        let values = self.values(plugin, action, v).await?;
        self.schedule_change(Change::Create(values, plugin.into(), action.into()))
            .await
    }

    /// 插件与动作不可更改，以免清理规则作用于不同性质的备份。
    pub async fn update_schedule(
        &self,
        id: i64,
        version: i64,
        v: ScheduleInput,
    ) -> Result<Schedule> {
        let s = self.schedule(id).await?;
        let values = self.values(&s.plugin, &s.action, v).await?;
        self.schedule_change(Change::Update(id, version, values))
            .await
    }

    pub async fn delete_schedule(&self, id: i64, version: i64) -> Result<()> {
        self.schedule_change(Change::Delete(id, version))
            .await
            .map(drop)
    }

    async fn schedule_change(&self, change: Change) -> Result<Schedule> {
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Schedule(change, tx), rx).await?
    }

    pub async fn run_schedule(&self, id: i64) -> Result<Task> {
        let (tx, rx) = oneshot::channel();
        self.submit(Request::RunSchedule(id, tx), rx).await?
    }

    /// 按编号倒序。计划删除后仍可查看。
    pub async fn schedule_runs(
        &self,
        id: i64,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<ScheduleRun>> {
        let rows = sqlx::query(
            "SELECT r.id AS run_id,r.kind,r.outcome,r.scheduled_at,r.until_at,r.created_at AS run_at,r.task_id,r.detail,t.state
             FROM schedule_runs r LEFT JOIN tasks t ON t.id=r.task_id
             WHERE r.schedule_id=? AND r.id<? ORDER BY r.id DESC LIMIT ?",
        )
        .bind(id)
        .bind(before.unwrap_or(i64::MAX))
        .bind(limit)
        .fetch_all(&self.readers)
        .await?;
        if rows.is_empty() && before.is_none() {
            // 区分没有执行过与不存在。
            self.schedule(id).await?;
        }
        rows.iter().map(run).collect()
    }

    pub fn preview_schedule(
        &self,
        cron: &str,
        zone: Option<String>,
        from: Option<i64>,
    ) -> Result<SchedulePreview> {
        let zone = zone.unwrap_or_else(cron::local_zone);
        let rule = Rule::new(cron, &zone)?;
        let from = from.unwrap_or_else(|| system_clock()().0);
        let next = std::iter::successors(rule.after(from), |t| rule.after(*t));
        Ok(SchedulePreview {
            description: rule.0.describe(),
            zone,
            next: next.take(5).collect(),
        })
    }
}
