//! 持久化任务队列。时间戳为 Unix 毫秒，游标不包含当前位置。
mod backups;
pub use backups::{Backup, BackupPatch, Download};
mod audit;
pub use audit::{AuditEntry, AuditFilter, DEFAULT_AUDIT_DAYS};
mod confirm;
mod cron;
pub use confirm::Confirmation;
use custos_protocol::Risk;
mod connections;
use connections::Credential;
pub(crate) use connections::needed as needs_connection;
mod crypto;
pub use connections::{ConnectionInput, SavedConnection, SecretPatch};
use custos_platform::{KeyError, KeyProvider, KeyStore};
use custos_protocol::Connection as Credentials;
mod presets;
mod schedules;
pub use schedules::{Problem, Schedule, ScheduleInput, SchedulePreview, ScheduleRun};
mod metrics;
mod store;
pub use metrics::History;
mod views;
use super::{Error, Event, PluginHost};
use custos_protocol::{InvokeParams, InvokeResult, code};
use presets::Change;
pub use presets::{Preset, PresetSummary};
use serde::Serialize;
use serde_json::Value;
use sqlx::{Connection, SqlitePool};
use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::Arc,
    time::Duration,
};
use store::Store;
use tokio::sync::{mpsc, oneshot, watch};
pub use views::ViewResult;

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum TaskError {
    #[error("备份目录必须为空或具有本服务的标识")]
    BackupRoot,
    #[error("备份目录不可用或备份状态不允许此操作")]
    BackupUnavailable,
    #[error("找不到备份或文件编号")]
    BackupNotFound,
    #[error("备份文件缺失")]
    BackupMissing,
    #[error("备份文件路径、类型、大小或 SHA-256 校验失败")]
    BackupInvalid,
    #[error("预览结果中的自动备份无效")]
    BackupBefore,
    #[error("备份已锁定")]
    BackupLocked,
    #[error("备份正在使用或删除中")]
    BackupBusy,
    #[error("备份已被修改，请刷新后重试")]
    BackupConflict,
    #[error("备份空间不足，需要 {required} 字节，实际可用 {available} 字节")]
    Space { required: u64, available: u64 },
    #[error("备份磁盘空间已耗尽")]
    DiskFull,
    #[error("无法安全读写备份，请检查文件和权限")]
    BackupIo,
    #[error("备份操作已中止")]
    BackupStopped,
    #[error("危险动作需要有效确认")]
    ConfirmationRequired(&'static str),
    #[error("实时查询超时")]
    ViewTimeout,
    #[error("实时查询繁忙，请稍后重试")]
    ViewBusy,
    #[error("{0}")]
    ViewFailed(String),
    #[error("找不到插件或动作")]
    Unknown,
    #[error("输入字段 {path} 不符合规则 {rule}")]
    InvalidInput { path: String, rule: String },
    #[error("找不到连接")]
    ConnectionMissing,
    #[error("连接不适用于该插件或动作")]
    ConnectionInvalid,
    #[error("已有同名连接")]
    ConnectionExists,
    #[error("连接已被修改，请刷新后重试")]
    ConnectionConflict,
    #[error("密码修改中或待确认，请在连接详情中处理")]
    Pending,
    #[error("连接有未结束的任务或实时查询，请稍后重试")]
    ConnectionBusy,
    #[error("请先测试选用的密码并确认登录成功")]
    Untested,
    #[error("连接仍被任务或已存配置引用")]
    Referenced { tasks: Vec<i64>, presets: Vec<i64> },
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error("凭据加解密失败")]
    Cipher,
    #[error("找不到任务")]
    NotFound,
    #[error("任务已结束")]
    Finished,
    #[error("找不到计划")]
    ScheduleNotFound,
    #[error("计划已被修改，请刷新后重试")]
    ScheduleConflict,
    #[error("已有同名计划")]
    ScheduleExists,
    #[error("该计划的上一次执行尚未结束")]
    ScheduleBusy,
    #[error("危险动作须由人预览并确认，不能定时执行")]
    NotSchedulable,
    #[error("{0}")]
    InvalidSchedule(String),
    #[error("找不到已存配置")]
    PresetNotFound,
    #[error("配置已被修改，请刷新后重试")]
    PresetConflict,
    #[error("同一动作下已有同名配置")]
    PresetExists,
    #[error("配置名称须为 1 至 100 个字符，且不含换行等控制字符")]
    PresetName,
    #[error("任务存储失败，请检查磁盘空间和数据目录权限")]
    Storage,
    #[error("指标不可用")]
    MetricsUnavailable,
    #[error("任务引擎正在关闭")]
    Closed,
    #[error("并发数必须大于零")]
    InvalidConcurrency,
}

impl TaskError {
    pub fn connection_code(&self) -> &'static str {
        match self {
            Self::Key(KeyError::Unavailable) => "keychain_unavailable",
            Self::Key(KeyError::File) => "key_file_unavailable",
            Self::Key(KeyError::Missing) => "master_key_missing",
            Self::Key(KeyError::Mismatch) => "master_key_mismatch",
            Self::Cipher => "credential_error",
            Self::ConnectionMissing => "connection_not_found",
            Self::ConnectionExists => "connection_exists",
            Self::Pending => "credential_pending",
            Self::ConnectionBusy => "connection_busy",
            Self::Untested => "credential_untested",
            Self::ConnectionConflict => "connection_conflict",
            Self::Referenced { .. } => "connection_referenced",
            Self::Storage => "storage",
            Self::MetricsUnavailable => "metrics_unavailable",
            _ => "invalid_connection",
        }
    }
}

type Result<T> = std::result::Result<T, TaskError>;
impl From<sqlx::Error> for TaskError {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}
impl From<serde_json::Error> for TaskError {
    fn from(_: serde_json::Error) -> Self {
        Self::Storage
    }
}

#[derive(Serialize, Debug)]
pub struct TaskSummary {
    /// 由哪个计划产生。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule_id: Option<i64>,
    pub connection_id: Option<i64>,
    pub connection_name: Option<String>,
    pub id: i64,
    pub plugin: String,
    pub plugin_version: String,
    pub action: String,
    pub state: String,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

#[derive(Serialize)]
pub struct Task {
    /// 执行前自动备份的编号。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_before: Option<i64>,
    #[serde(skip)]
    backup_id: Option<i64>,
    #[serde(skip)]
    risk: Option<String>,
    #[serde(skip)]
    connection_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_test: Option<String>,
    #[serde(flatten)]
    pub summary: TaskSummary,
    pub input: Value,
    pub result: Option<Value>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task")
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
pub struct TaskEvent {
    pub id: i64,
    pub task_id: i64,
    pub kind: String,
    pub payload: Value,
    pub created_at: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Active,
    Retrying,
    Closed,
    Failed,
}

pub struct Subscription {
    readers: SqlitePool,
    signal: watch::Receiver<Status>,
    cursor: i64,
    buffer: VecDeque<TaskEvent>,
}

impl Subscription {
    pub async fn next(&mut self) -> Result<TaskEvent> {
        loop {
            if let Some(event) = self.buffer.pop_front() {
                self.cursor = event.id;
                return Ok(event);
            }
            // 先标记再查询，查询期间提交的事务仍会唤醒下一次等待。
            match *self.signal.borrow_and_update() {
                Status::Active | Status::Retrying => (),
                Status::Failed => return Err(TaskError::Storage),
                Status::Closed => return Err(TaskError::Closed),
            }
            self.buffer = store::page(&self.readers, None, self.cursor, 64)
                .await?
                .into();
            if self.buffer.is_empty() {
                self.signal
                    .changed()
                    .await
                    .map_err(|_| TaskError::Storage)?;
            }
        }
    }
}

pub struct TaskEngine {
    views: Arc<views::Queries>,
    collection_gates: Arc<views::Gates<metrics::Control>>,
    history: Option<SqlitePool>,
    clock: Clock,
    keys: Arc<crypto::Keys>,
    host: Arc<PluginHost>,
    readers: SqlitePool,
    signal: watch::Receiver<Status>,
    requests: mpsc::Sender<Request>,
    stop: watch::Sender<bool>,
}

type Clock = Arc<dyn Fn() -> (i64, i64) + Send + Sync>;

fn system_clock() -> Clock {
    let origin = std::time::Instant::now();
    Arc::new(move || {
        let wall = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        (wall.as_millis() as i64, origin.elapsed().as_millis() as i64)
    })
}

struct Submission {
    schedule: Option<i64>,
    /// 由定时触发，而非用户立即执行。
    automatic: bool,
    /// 先行执行的备份。
    before: Option<Box<Submission>>,
    /// 预览指明了需要备份的内容，但用户选择跳过。
    skipped: bool,
    backup_id: Option<i64>,
    plugin: String,
    version: String,
    action: String,
    input: Value,
    connection_id: Option<i64>,
    credential: Credential,
    risk: Risk,
    title: String,
    preview: Option<String>,
    test: bool,
    confirm: Option<Confirmation>,
}

enum Request {
    Backup(i64, backups::Edit, oneshot::Sender<Result<Backup>>),
    Connection(connections::Edit, oneshot::Sender<Result<SavedConnection>>),
    Create(Box<Submission>, oneshot::Sender<Result<Task>>),
    Cancel(i64, oneshot::Sender<Result<()>>),
    Preset(Box<Change>, oneshot::Sender<Result<Preset>>),
    Schedule(schedules::Change, oneshot::Sender<Result<Schedule>>),
    RunSchedule(i64, oneshot::Sender<Result<Task>>),
}

impl TaskEngine {
    /// 由调用方独占数据库路径，省略并发上限时同时运行四个任务。
    pub async fn open(
        path: &Path,
        host: Arc<PluginHost>,
        concurrency: Option<usize>,
    ) -> Result<Self> {
        Self::open_with_retry(path, host, concurrency, Duration::from_secs(30)).await
    }

    async fn open_with_retry(
        path: &Path,
        host: Arc<PluginHost>,
        concurrency: Option<usize>,
        retry_limit: Duration,
    ) -> Result<Self> {
        let dir = path.parent().unwrap_or(Path::new(".")).to_owned();
        Self::initialize(
            path,
            host,
            concurrency,
            retry_limit,
            Arc::new(KeyStore::default_for(dir)),
            DEFAULT_AUDIT_DAYS,
            (system_clock(), None),
        )
        .await
    }

    pub async fn open_with_keys(
        path: &Path,
        host: Arc<PluginHost>,
        concurrency: Option<usize>,
        provider: Arc<dyn KeyProvider>,
    ) -> Result<Self> {
        Self::open_with_retention(path, host, concurrency, provider, DEFAULT_AUDIT_DAYS).await
    }

    pub async fn open_with_retention(
        path: &Path,
        host: Arc<PluginHost>,
        concurrency: Option<usize>,
        provider: Arc<dyn KeyProvider>,
        days: u32,
    ) -> Result<Self> {
        Self::open_with_backups(path, host, concurrency, provider, days, None).await
    }

    pub async fn open_with_backups(
        path: &Path,
        host: Arc<PluginHost>,
        concurrency: Option<usize>,
        provider: Arc<dyn KeyProvider>,
        days: u32,
        backup_dir: Option<std::path::PathBuf>,
    ) -> Result<Self> {
        Self::initialize(
            path,
            host,
            concurrency,
            Duration::from_secs(30),
            provider,
            days,
            (system_clock(), backup_dir),
        )
        .await
    }

    async fn initialize(
        path: &Path,
        host: Arc<PluginHost>,
        concurrency: Option<usize>,
        retry_limit: Duration,
        provider: Arc<dyn KeyProvider>,
        days: u32,
        (clock, backup_dir): (Clock, Option<std::path::PathBuf>),
    ) -> Result<Self> {
        let limit = concurrency.unwrap_or(4);
        if limit == 0 {
            return Err(TaskError::InvalidConcurrency);
        }
        let (mut store, readers) = Store::open(path).await?;
        store.clock = clock.clone();
        store.cleanup(days).await?;
        store.recover().await?;
        let internal = backup_dir.is_none();
        let backup_dir =
            backup_dir.unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).join("backups"));
        let root = store.init_backups(backup_dir, internal).await?;
        let keys = Arc::new(crypto::Keys::new(&mut store.db, provider).await?);
        let (requests, inbox) = mpsc::channel(32);
        let (stop, closing) = watch::channel(false);

        let (writer, history) = metrics::open(path).await.ok().unzip();
        let engine = Self {
            views: Arc::new(views::Queries::new()),
            clock,
            history,
            collection_gates: Arc::default(),
            keys: keys.clone(),
            host: host.clone(),
            readers,
            signal: store.signal.subscribe(),
            requests: requests.clone(),
            stop,
        };
        let collector = writer.map(|db| metrics::start(&engine, db));
        tokio::spawn(async move {
            let mut runner = Runner {
                requests,
                root,
                keys,
                transient: HashMap::new(),
                host,
                store,
                active: HashMap::new(),
                retry_limit,
                closing: closing.clone(),
            };
            let mut result = runner.run(inbox, closing, limit, days).await;
            // 写失败时先释放事件接收端，再等插件退出。遗留 running 由下次启动恢复。
            if let Some(collector) = collector {
                if result.is_err() {
                    collector.abort();
                }
                let _ = collector.await;
            }
            runner.host.shutdown().await;
            if result.is_ok() {
                result = runner.persist(async |db| db.stopped().await).await;
            }
            let closed = runner.store.db.close().await;
            runner
                .store
                .signal
                .send_replace(if result.is_ok() && closed.is_ok() {
                    Status::Closed
                } else {
                    Status::Failed
                });
        });
        Ok(engine)
    }

    /// 输入持久化，请勿传入敏感值。
    pub async fn create(&self, plugin: &str, action: &str, input: Value) -> Result<Task> {
        self.create_with_connection(plugin, action, input, None)
            .await
    }
    pub async fn create_with_connection(
        &self,
        plugin: &str,
        action: &str,
        input: Value,
        id: Option<i64>,
    ) -> Result<Task> {
        self.create_confirmed(plugin, action, input, id, None).await
    }
    pub async fn create_confirmed(
        &self,
        plugin: &str,
        action: &str,
        input: Value,
        id: Option<i64>,
        confirm: Option<Confirmation>,
    ) -> Result<Task> {
        self.queue(plugin, action, input, id, Credential::Normal, confirm)
            .await
    }
    async fn queue(
        &self,
        plugin: &str,
        action: &str,
        input: Value,
        id: Option<i64>,
        credential: Credential,
        confirm: Option<Confirmation>,
    ) -> Result<Task> {
        let (version, params) = self.validate(plugin, action, input).await?;
        if connections::needed(&self.host, plugin, action)
            != (id.is_some() || matches!(credential, Credential::Draft(..)))
        {
            return Err(TaskError::ConnectionInvalid);
        }
        let manifest = &self
            .host
            .clients
            .get(plugin)
            .ok_or(TaskError::Unknown)?
            .plugin
            .manifest;
        let spec = manifest
            .actions
            .iter()
            .find(|a| a.id == action)
            .ok_or(TaskError::Unknown)?;
        if (spec.implements.as_deref() == Some("credential.rotate/v1"))
            != matches!(credential, Credential::Stage { .. })
        {
            return Err(TaskError::ConnectionInvalid);
        }
        let backup_id = backups::reference(&self.host, plugin, action, &params.input)?;
        let preview = confirm.as_ref().and_then(|c| c.preview_task);
        let (before, skipped) = match preview {
            Some(preview) if spec.risk == Risk::Dangerous => {
                self.backup_before(plugin, preview, id).await?
            }
            _ => (None, false),
        };
        let submission = Submission {
            schedule: None,
            automatic: false,
            before,
            skipped,
            backup_id,
            plugin: plugin.into(),
            version,
            action: params.action,
            input: params.input,
            connection_id: id,
            credential,
            risk: spec.risk,
            title: spec.title.clone(),
            preview: spec.preview.clone(),
            test: manifest
                .connection
                .as_ref()
                .is_some_and(|c| c.test == action),
            confirm,
        };
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Create(Box::new(submission), tx), rx)
            .await?
    }

    /// 检查插件、动作和输入，返回插件版本和调用参数。
    async fn validate(
        &self,
        plugin: &str,
        action: &str,
        input: Value,
    ) -> Result<(String, InvokeParams)> {
        checked(&self.host, plugin, action, input)
            .await
            .map_err(|e| match e {
                TaskError::Closed => self.unavailable(),
                e => e,
            })
    }

    pub async fn cancel(&self, id: i64) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.submit(Request::Cancel(id, tx), rx).await?
    }
    fn unavailable(&self) -> TaskError {
        if *self.stop.borrow() && *self.signal.borrow() != Status::Failed {
            TaskError::Closed
        } else {
            TaskError::Storage
        }
    }

    async fn submit<T>(&self, req: Request, rx: oneshot::Receiver<T>) -> Result<T> {
        if *self.stop.borrow() {
            return Err(self.unavailable());
        }
        self.requests
            .send(req)
            .await
            .map_err(|_| self.unavailable())?;
        rx.await.map_err(|_| self.unavailable())
    }

    pub fn subscribe(&self, after: i64) -> Subscription {
        Subscription {
            readers: self.readers.clone(),
            signal: self.signal.clone(),
            cursor: after,
            buffer: VecDeque::new(),
        }
    }

    pub async fn shutdown(&self) -> Result<()> {
        self.stop.send_replace(true);
        let result = self.wait_stopped().await;
        self.readers.close().await;
        if let Some(pool) = &self.history {
            pool.close().await;
        }
        result
    }

    /// 等待后台写入者退出。正常关闭返回成功，异常退出返回存储错误。
    pub async fn wait_stopped(&self) -> Result<()> {
        let mut done = self.signal.clone();
        let ok = done
            .wait_for(|s| matches!(s, Status::Closed | Status::Failed))
            .await
            .is_ok_and(|v| *v == Status::Closed);
        if ok { Ok(()) } else { Err(TaskError::Storage) }
    }
}

/// 检查插件、动作和输入，返回插件版本和调用参数。
async fn checked(
    host: &PluginHost,
    plugin: &str,
    action: &str,
    input: Value,
) -> Result<(String, InvokeParams)> {
    // 按最大编号预检编码长度，避免入队后才发现超限。
    let mut params = InvokeParams {
        workspace: None,
        artifacts: vec![],
        backup_before: None,
        task_id: i64::MAX.to_string(),
        action: action.into(),
        input,
        connection: Value::Null,
    };
    let (client, _) = host
        .prepare(plugin, &mut params, u64::MAX)
        .await
        .map_err(|e| match e {
            Error::Unknown => TaskError::Unknown,
            Error::Closed => TaskError::Closed,
            Error::InvalidInput { path, rule } => TaskError::InvalidInput { path, rule },
            _ => TaskError::Closed,
        })?;
    Ok((client.plugin.manifest.version.to_string(), params))
}

type Outcome = std::result::Result<InvokeResult, Error>;
enum Update {
    Backup(i64, Box<End>),
    Ready(Box<Task>, Result<Box<connections::Snapshot>>),
    Batch(i64, Vec<Event>),
    Done(i64, Outcome),
}

struct Running {
    rotating: bool,
    before: Option<Box<custos_protocol::BackupBefore>>,
    cancel: watch::Sender<bool>,
    preparing: Option<tokio::task::AbortHandle>,
    plugin: String,
    cancelled: bool,
}

struct Runner {
    requests: mpsc::Sender<Request>,
    root: backups::Root,
    keys: Arc<crypto::Keys>,
    transient: HashMap<i64, Box<Credentials>>,
    host: Arc<PluginHost>,
    store: Store,
    active: HashMap<i64, Running>,
    retry_limit: Duration,
    closing: watch::Receiver<bool>,
}

impl Runner {
    // 在原地重试整笔事务，暂停消费有界队列。关闭只中断等待，不能取消提交中的事务。
    async fn persist<T>(
        &mut self,
        mut write: impl AsyncFnMut(&mut Store) -> Result<T>,
    ) -> Result<T> {
        use tokio::time::{Instant, sleep_until};
        let deadline = Instant::now() + self.retry_limit;
        loop {
            match write(&mut self.store).await {
                Err(TaskError::Storage) => (),
                other => return other,
            }
            let now = Instant::now();
            if now >= deadline || *self.closing.borrow() || self.closing.has_changed().is_err() {
                return Err(TaskError::Storage);
            }
            self.store.signal.send_replace(Status::Retrying);
            tokio::select! {
                _ = self.closing.changed() => return Err(TaskError::Storage),
                _ = sleep_until(deadline.min(now+Duration::from_millis(250))) => (),
            }
        }
    }

    async fn run(
        &mut self,
        mut inbox: mpsc::Receiver<Request>,
        mut stop: watch::Receiver<bool>,
        limit: usize,
        days: u32,
    ) -> Result<()> {
        let mut daily =
            tokio::time::interval_at(tokio::time::Instant::now() + audit::DAY, audit::DAY);
        daily.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (updates, mut stream) = mpsc::channel(8);
        let mut closing = false;
        let mut queued = true;
        let mut timer = self.begin_schedules().await?;
        let mut ready: VecDeque<(Box<Task>, Box<connections::Snapshot>)> = VecDeque::new();
        loop {
            if !closing && (*stop.borrow() || stop.has_changed().is_err()) {
                closing = true;
                inbox.close();
                self.host.begin_shutdown();
                let preparing: Vec<_> = self
                    .active
                    .iter()
                    .filter_map(|(&id, t)| t.preparing.as_ref().map(|_| id))
                    .collect();
                ready.clear();
                for id in preparing {
                    self.finish(id, End::plain("interrupted")).await?;
                }
            }
            if closing && self.active.is_empty() {
                return Ok(());
            }
            // 等待主密钥不占插件执行名额。并行准备也有上限，满时只取无需解密的任务。
            let preparing = self
                .active
                .values()
                .filter(|t| t.preparing.is_some())
                .count();
            if !closing && self.active.len() - preparing < limit {
                if let Some((task, snapshot)) = ready.pop_front() {
                    if let Some(t) = self.active.get_mut(&task.summary.id) {
                        t.preparing = None;
                        self.invoke_saved(*task, *snapshot, updates.clone()).await?;
                    }
                    queued = true;
                    continue;
                }
                if queued {
                    let skip = preparing >= limit;
                    if let Some(task) = self.persist(async move |db| db.dequeue(skip).await).await?
                    {
                        self.start(task, updates.clone()).await?;
                        continue;
                    }
                    queued = false;
                }
            }
            tokio::select! {
                _ = stop.changed(), if !closing => (),
                _ = tokio::time::sleep_until(timer.at), if !closing => {
                    queued |= self.tick(&mut timer).await?;
                }
                _ = daily.tick(), if !closing => self.persist(async move |db|db.cleanup(days).await).await?,
                Some(request) = inbox.recv(), if !closing => match request {
                    Request::Backup(id,change,tx)=>{let _=tx.send(self.store.backup_edit(id,change).await);}
                    Request::Connection(change, tx) => {
                        let resolving = matches!(change, connections::Edit::Resolve {..});
                        let result = self.store.edit(change).await;
                        if resolving && result.is_ok() {
                            timer.at = tokio::time::Instant::now();
                        }
                        let _ = tx.send(result);
                    }
                    Request::Create(submission,tx) => {
                        let task = self.store.insert(&submission).await;
                        if let (Ok(t), Credential::Draft(data,_)) = (&task, submission.credential) {
                            self.transient.insert(t.summary.id, data);
                        }
                        queued |= task.is_ok();
                        let _ = tx.send(task);
                    }
                    Request::Cancel(id, tx) => {
                        let result = self.cancel(id).await;
                        if result.is_ok() {
                            ready.retain(|(t,_)| t.summary.id != id);
                            queued = true;
                        }
                        let _ = tx.send(result);
                    }
                    Request::Preset(change, tx) => {
                        let _ = tx.send(self.store.change(*change).await);
                    }
                    Request::Schedule(change, tx) => {
                        let result = self.store.schedule_change(change).await;
                        // 立即检查一次，随后重新确定下次检查的时间。
                        timer.at = tokio::time::Instant::now();
                        let _ = tx.send(result);
                    }
                    Request::RunSchedule(id, tx) => {
                        let task = self.run_schedule(id).await;
                        queued |= task.is_ok();
                        let _ = tx.send(task);
                    }
                },
                Some(update) = stream.recv() => match update {
                    Update::Backup(id,mut end)=>{
                        // 可能有任务在等待这次备份。
                        queued = true;
                        if end.state=="cancelled" && closing && !self.active.get(&id).is_some_and(|t|t.cancelled){end.state="interrupted";}
                        self.finish(id,*end).await?;
                    }
                    Update::Ready(task, result) => {
                        let id = task.summary.id;
                        // 取消或关闭可能先于已经发出的准备结果到达。
                        if self.active.contains_key(&id) {
                            match result {
                                Ok(snapshot) => ready.push_back((task,snapshot)),
                                Err(e) => self.connection_failed(id,e).await?,
                            }
                            queued = true;
                        }
                    }
                    Update::Batch(id, events) => self.persist(async move |db| db.batch(id, &events).await).await?,
                    Update::Done(id, outcome) => {
                        let rotated = outcome.is_ok() && self.active.get(&id).is_some_and(|t| t.rotating && !t.cancelled);
                        self.complete(id, outcome, closing).await?;
                        if rotated {
                            timer.at = tokio::time::Instant::now();
                        }
                    }
                }
            }
        }
    }

    async fn cancel(&mut self, id: i64) -> Result<()> {
        if let Some(task) = self.active.get_mut(&id) {
            if task.preparing.is_some() {
                return self.finish(id, End::plain("cancelled")).await;
            }
            if !task.cancelled {
                self.store.cancel_requested(id).await?;
                task.cancel.send_replace(true);
                if task.plugin != backups::CORE
                    && self
                        .host
                        .cancel(&task.plugin, &id.to_string())
                        .await
                        .is_err()
                {
                    return Err(TaskError::Closed);
                }
                task.cancelled = true;
            }
            return Ok(());
        }
        if self
            .store
            .finish(id, "queued", &End::plain("cancelled"))
            .await?
        {
            self.transient.remove(&id);
            return Ok(());
        }
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?)")
            .bind(id)
            .fetch_one(&mut self.store.db)
            .await?;
        Err(if exists {
            TaskError::Finished
        } else {
            TaskError::NotFound
        })
    }

    async fn start(&mut self, task: Task, updates: mpsc::Sender<Update>) -> Result<()> {
        let id = task.summary.id;
        let plugin = task.summary.plugin.clone();
        let saved = task.summary.connection_id;
        let data = self.transient.remove(&id);
        let before = match task.backup_before {
            Some(b) => match backups::completed(&mut self.store.db, b).await {
                Ok(v) => Some(v),
                Err(TaskError::Storage) => return Err(TaskError::Storage),
                Err(_) => {
                    let message = format!("执行前的自动备份（任务 #{b}）没有成功，因此没有执行");
                    let end = End {
                        error: Some(("backup_before_failed".into(), message)),
                        ..End::plain("failed")
                    };
                    self.persist(async move |db| db.finish(id, "running", &end).await)
                        .await?;
                    return Ok(());
                }
            },
            None => None,
        };
        self.active.insert(
            id,
            Running {
                rotating: self.host.clients.get(&plugin).is_some_and(|c| {
                    c.plugin.manifest.actions.iter().any(|a| {
                        a.id == task.summary.action
                            && a.implements.as_deref() == Some("credential.rotate/v1")
                    })
                }),
                cancel: watch::channel(false).0,
                before: before.map(Box::new),
                plugin: plugin.clone(),
                cancelled: false,
                preparing: None,
            },
        );
        if plugin == backups::CORE {
            return self.invoke(task, None, updates).await;
        }
        if self
            .host
            .clients
            .get(&plugin)
            .is_none_or(|c| c.plugin.manifest.version.to_string() != task.summary.plugin_version)
        {
            return self.complete(id, Err(Error::Unknown), false).await;
        }
        // 旧队列没有确认记录，且同版本清单也可能被替换。
        if self
            .host
            .clients
            .get(&plugin)
            .and_then(|c| {
                c.plugin
                    .manifest
                    .actions
                    .iter()
                    .find(|a| a.id == task.summary.action)
            })
            .is_some_and(|a| a.risk == Risk::Dangerous && task.risk.as_deref() != Some("dangerous"))
        {
            return self.complete(id, Err(Error::Unknown), false).await;
        }
        if connections::needed(&self.host, &plugin, &task.summary.action)
            != (saved.is_some() || data.is_some())
        {
            return self
                .connection_failed(id, TaskError::ConnectionInvalid)
                .await;
        }
        if let Some(connection_id) = saved {
            // 在下一笔写入前取快照，等钥匙串时继续处理其他任务和取消。
            let snapshot =
                match connections::Snapshot::read(&mut self.store.db, connection_id).await {
                    Ok(s) => s,
                    Err(e) => return self.connection_failed(id, e).await,
                };
            if task.risk.as_deref() == Some("dangerous")
                && task.connection_version != Some(snapshot.data.version)
            {
                return self
                    .connection_failed(id, TaskError::ConnectionConflict)
                    .await;
            }
            let keys = self.keys.clone();
            if !snapshot.requires_key() || keys.cached().await {
                return self.invoke_saved(task, snapshot, updates).await;
            }
            let waiter = tokio::spawn(async move {
                // 只等共享密钥就绪，取得执行名额后才解密快照。
                let result = keys.get().await.map(|_| Box::new(snapshot));
                let _ = updates.send(Update::Ready(Box::new(task), result)).await;
            });
            self.active
                .get_mut(&id)
                .ok_or(TaskError::Storage)?
                .preparing = Some(waiter.abort_handle());
            return Ok(());
        }
        self.invoke(task, data, updates).await
    }

    async fn invoke_saved(
        &mut self,
        task: Task,
        snapshot: connections::Snapshot,
        updates: mpsc::Sender<Update>,
    ) -> Result<()> {
        match snapshot
            .resolve(&self.host, &task.summary.plugin, &self.keys, Some(&task))
            .await
        {
            Ok(data) => self.invoke(task, Some(Box::new(data)), updates).await,
            Err(e) => self.connection_failed(task.summary.id, e).await,
        }
    }

    async fn connection_failed(&mut self, id: i64, e: TaskError) -> Result<()> {
        self.finish(
            id,
            End {
                error: Some((e.connection_code().into(), e.to_string())),
                ..End::plain("failed")
            },
        )
        .await
    }

    async fn invoke(
        &mut self,
        task: Task,
        data: Option<Box<Credentials>>,
        updates: mpsc::Sender<Update>,
    ) -> Result<()> {
        if self.file_task(&task) {
            return self.start_files(task, data, updates).await;
        }
        let TaskSummary {
            id, plugin, action, ..
        } = task.summary;
        let params = InvokeParams {
            workspace: None,
            artifacts: vec![],
            backup_before: self.before(id),
            task_id: id.to_string(),
            action,
            input: task.input,
            connection: data.as_deref().map_or(Value::Null, crate::redact::wire),
        };
        let (events, rx) = mpsc::channel(64);
        // 在处理下一个取消前，确保 Invoke 已进入同一插件的命令队列。
        let host = self.host.clone();
        let reply = match host.enqueue(&plugin, params, events, None).await {
            Ok((reply, mut guard)) => {
                guard.0 = None;
                reply
            }
            Err(e) => return self.complete(id, Err(e), false).await,
        };
        tokio::spawn(async move {
            let outcome = relay(id, rx, reply, &updates).await;
            let _ = updates.send(Update::Done(id, outcome)).await;
        });
        Ok(())
    }

    async fn complete(&mut self, id: i64, outcome: Outcome, closing: bool) -> Result<()> {
        let task = self.active.get(&id).ok_or(TaskError::Storage)?;
        // 取消请求与验证成功同时到达时，不擅自删除任一份密码。
        let end = if task.rotating && task.cancelled && outcome.is_ok() {
            End {
                error: Some((
                    "credential_pending".into(),
                    "取消时插件已报告改密成功，请测试并选定密码".into(),
                )),
                ..End::plain("failed")
            }
        } else {
            End::resolve(outcome, task.cancelled, closing)
        };
        self.finish(id, end).await
    }
    fn before(&self, id: i64) -> Option<custos_protocol::BackupBefore> {
        self.active.get(&id)?.before.as_deref().cloned()
    }
    async fn finish(&mut self, id: i64, mut end: End) -> Result<()> {
        if let Some(b) = self.active.get(&id).and_then(|t| t.before.as_ref())
            && let Some((_, message)) = &mut end.error
        {
            message.push_str(&format!("。执行前的自动备份编号为 {}", b.id));
        }
        let cleans = matches!(end.backup, Some(backups::Commit::Publish { .. }));
        if !self
            .persist(async move |db| db.finish(id, "running", &end).await)
            .await?
        {
            return Err(TaskError::Storage);
        }
        if cleans {
            self.expire(id).await?;
        }
        // 终态和审计提交后才移除，准备期间取消写入失败仍可重试。
        if let Some(waiter) = self.active.remove(&id).and_then(|t| t.preparing) {
            waiter.abort();
        }
        Ok(())
    }
}

// 响应和通知走不同通道。先取尽通知，再将结果发到同一 FIFO。
async fn relay(
    id: i64,
    mut rx: mpsc::Receiver<Event>,
    reply: oneshot::Receiver<Outcome>,
    updates: &mpsc::Sender<Update>,
) -> Outcome {
    loop {
        let first = tokio::select! {
            e = rx.recv() => e,
            _ = updates.closed() => return Err(Error::Closed),
        };
        let Some(first) = first else { break };
        let mut batch = vec![first];
        let until = tokio::time::Instant::now() + Duration::from_millis(20);
        while batch.len() < 64 {
            let remaining = 64 - batch.len();
            match tokio::time::timeout_at(until, rx.recv_many(&mut batch, remaining)).await {
                Ok(1..) => (),
                _ => break,
            }
        }
        if updates.send(Update::Batch(id, batch)).await.is_err() {
            return Err(Error::Closed);
        }
    }
    reply.await.unwrap_or(Err(Error::Closed))
}

struct End {
    backup: Option<backups::Commit>,
    state: &'static str,
    output: Option<Value>,
    error: Option<(String, String)>,
}
impl End {
    fn plain(state: &'static str) -> Self {
        Self {
            state,
            backup: None,
            output: None,
            error: None,
        }
    }
    fn resolve(outcome: Outcome, cancelled: bool, closing: bool) -> Self {
        let err = match outcome {
            Ok(result) => {
                return Self {
                    output: Some(result.output),
                    ..Self::plain("succeeded")
                };
            }
            Err(e) => e,
        };
        let (code, message) = match err {
            Error::Action(e) if e.code == code::CANCELLED && cancelled => {
                return Self::plain("cancelled");
            }
            Error::Action(e) if e.code == code::CANCELLED && closing => {
                return Self::plain("interrupted");
            }
            Error::Closed if closing => return Self::plain("interrupted"),
            Error::Action(e) => {
                return Self {
                    error: Some((e.code.to_string(), e.message)),
                    ..Self::plain("failed")
                };
            }
            Error::CancelTimeout => ("cancel_timeout", "取消超时，插件被强制终止，执行结果未知"),
            Error::Exited => ("exited", "插件意外退出，执行结果未知"),
            Error::Unknown => ("unknown", "找不到原插件版本或动作"),
            Error::InvalidInput { .. } => ("invalid_input", "任务输入不符合动作要求"),
            Error::Backoff => ("backoff", "插件启动失败，请稍后再试"),
            Error::Startup => ("startup", "无法启动插件"),
            Error::InitializeTimeout => ("initialize_timeout", "插件初始化超时"),
            Error::Mismatch => ("mismatch", "插件身份与清单不符"),
            Error::Protocol => ("protocol", "插件返回了无效消息"),
            Error::Duplicate => ("duplicate", "插件正在执行同名任务"),
            Error::Closed => ("closed", "插件服务已关闭，执行结果未知"),
        };
        Self {
            error: Some((code.into(), message.into())),
            ..Self::plain("failed")
        }
    }
}

#[cfg(test)]
mod tests;
