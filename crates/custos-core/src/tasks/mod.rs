//! 持久化任务队列。时间戳为 Unix 毫秒，游标不包含当前位置。
mod presets;
mod store;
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

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TaskError {
    #[error("找不到插件或动作")]
    Unknown,
    #[error("输入字段 {path} 不符合规则 {rule}")]
    InvalidInput { path: String, rule: String },
    #[error("找不到任务")]
    NotFound,
    #[error("任务已结束")]
    Finished,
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
    #[error("任务引擎正在关闭")]
    Closed,
    #[error("并发数必须大于零")]
    InvalidConcurrency,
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
    host: Arc<PluginHost>,
    readers: SqlitePool,
    signal: watch::Receiver<Status>,
    requests: mpsc::Sender<Request>,
    stop: watch::Sender<bool>,
}

enum Request {
    Create(
        String,
        String,
        Box<InvokeParams>,
        oneshot::Sender<Result<Task>>,
    ),
    Cancel(i64, oneshot::Sender<Result<()>>),
    Preset(Box<Change>, oneshot::Sender<Result<Preset>>),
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
        let limit = concurrency.unwrap_or(4);
        if limit == 0 {
            return Err(TaskError::InvalidConcurrency);
        }
        let (mut store, readers) = Store::open(path).await?;
        store.recover().await?;
        let (requests, inbox) = mpsc::channel(32);
        let (stop, closing) = watch::channel(false);

        let engine = Self {
            host: host.clone(),
            readers,
            signal: store.signal.subscribe(),
            requests,
            stop,
        };
        tokio::spawn(async move {
            let mut runner = Runner {
                host,
                store,
                active: HashMap::new(),
                retry_limit,
                closing: closing.clone(),
            };
            let result = runner.run(inbox, closing, limit).await;
            // 写失败时先释放事件接收端，再等插件退出。遗留 running 由下次启动恢复。
            runner.host.shutdown().await;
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
        let (version, params) = self.validate(plugin, action, input).await?;
        let (tx, rx) = oneshot::channel();
        self.submit(
            Request::Create(plugin.into(), version, Box::new(params), tx),
            rx,
        )
        .await?
    }

    /// 检查插件、动作和输入，返回插件版本和调用参数。
    async fn validate(
        &self,
        plugin: &str,
        action: &str,
        input: Value,
    ) -> Result<(String, InvokeParams)> {
        // 按最大编号预检编码长度，避免入队后才发现超限。
        let params = InvokeParams {
            task_id: i64::MAX.to_string(),
            action: action.into(),
            input,
            connection: Value::Null,
        };
        let (client, _) =
            self.host
                .prepare(plugin, &params, u64::MAX)
                .await
                .map_err(|e| match e {
                    Error::Unknown => TaskError::Unknown,
                    Error::Closed => self.unavailable(),
                    Error::InvalidInput { path, rule } => TaskError::InvalidInput { path, rule },
                    _ => TaskError::Closed,
                })?;
        Ok((client.plugin.manifest.version.to_string(), params))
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

type Outcome = std::result::Result<InvokeResult, Error>;
enum Update {
    Batch(i64, Vec<Event>),
    Done(i64, Outcome),
}

struct Running {
    plugin: String,
    cancelled: bool,
}

struct Runner {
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
    ) -> Result<()> {
        let (updates, mut stream) = mpsc::channel(8);
        let mut closing = false;
        let mut queued = true;
        loop {
            if !closing && (*stop.borrow() || stop.has_changed().is_err()) {
                closing = true;
                inbox.close();
                self.host.begin_shutdown();
            }
            if closing && self.active.is_empty() {
                return Ok(());
            }
            if !closing && queued && self.active.len() < limit {
                if let Some(task) = self.persist(async move |db| db.dequeue().await).await? {
                    self.start(task, updates.clone()).await?;
                    continue;
                }
                queued = false;
            }
            tokio::select! {
                _ = stop.changed(), if !closing => (),
                Some(request) = inbox.recv(), if !closing => match request {
                    Request::Create(plugin, version, params, tx) => {
                        let task = self.store.insert(plugin, version, *params).await;
                        queued |= task.is_ok();
                        let _ = tx.send(task);
                    }
                    Request::Cancel(id, tx) => {
                        let _ = tx.send(self.cancel(id).await);
                    }
                    Request::Preset(change, tx) => {
                        let _ = tx.send(self.store.change(*change).await);
                    }
                },
                Some(update) = stream.recv() => match update {
                    Update::Batch(id, events) => self.persist(async move |db| db.batch(id, &events).await).await?,
                    Update::Done(id, outcome) => self.complete(id, outcome, closing).await?,
                }
            }
        }
    }

    async fn cancel(&mut self, id: i64) -> Result<()> {
        if let Some(task) = self.active.get_mut(&id) {
            if !task.cancelled {
                if self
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
        let TaskSummary {
            id,
            plugin,
            plugin_version,
            action,
            ..
        } = task.summary;
        self.active.insert(
            id,
            Running {
                plugin: plugin.clone(),
                cancelled: false,
            },
        );
        if self
            .host
            .clients
            .get(&plugin)
            .is_none_or(|c| c.plugin.manifest.version.to_string() != plugin_version)
        {
            return self.complete(id, Err(Error::Unknown), false).await;
        }
        let params = InvokeParams {
            task_id: id.to_string(),
            action,
            input: task.input,
            connection: Value::Null,
        };
        let (events, rx) = mpsc::channel(64);
        // 在处理下一个取消前，确保 Invoke 已进入同一插件的命令队列。
        let host = self.host.clone();
        let reply = match host.enqueue(&plugin, params, events).await {
            Ok((reply, mut guard)) => {
                guard.0 = None;
                reply
            }
            Err(e) => return self.complete(id, Err(e), false).await,
        };
        tokio::spawn(relay(id, rx, reply, updates));
        Ok(())
    }

    async fn complete(&mut self, id: i64, outcome: Outcome, closing: bool) -> Result<()> {
        let task = self.active.remove(&id).ok_or(TaskError::Storage)?;
        let end = End::resolve(outcome, task.cancelled, closing);
        if !self
            .persist(async move |db| db.finish(id, "running", &end).await)
            .await?
        {
            return Err(TaskError::Storage);
        }
        Ok(())
    }
}

// 响应和通知走不同通道。先取尽通知，再将结果发到同一 FIFO。
async fn relay(
    id: i64,
    mut rx: mpsc::Receiver<Event>,
    reply: oneshot::Receiver<Outcome>,
    updates: mpsc::Sender<Update>,
) {
    loop {
        let first = tokio::select! {
            e = rx.recv() => e,
            _ = updates.closed() => return,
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
            return;
        }
    }
    let outcome = reply.await.unwrap_or(Err(Error::Closed));
    let _ = updates.send(Update::Done(id, outcome)).await;
}

struct End {
    state: &'static str,
    output: Option<Value>,
    error: Option<(String, String)>,
}
impl End {
    fn plain(state: &'static str) -> Self {
        Self {
            state,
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
