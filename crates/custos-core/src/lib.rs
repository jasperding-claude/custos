//! 插件发现、进程管理与持久化任务引擎。
mod load;
pub mod tasks;
mod worker;

use custos_protocol::{InvokeParams, InvokeResult, LogParams, Manifest, ProgressParams, RpcError};
use load::{Catalog, Plugin};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, oneshot, watch};

#[derive(Clone, Copy)]
pub struct Timeouts {
    pub initialize: Duration,
    pub cancel: Duration,
    pub shutdown: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            initialize: Duration::from_secs(10),
            cancel: Duration::from_secs(10),
            shutdown: Duration::from_secs(5),
        }
    }
}

#[derive(Debug, thiserror::Error, Clone)]
pub enum Error {
    #[error("unknown plugin or action")]
    Unknown,
    #[error("invalid input at {path}: {rule}")]
    InvalidInput { path: String, rule: String },
    #[error("task already running")]
    Duplicate,
    #[error("plugin startup failed")]
    Startup,
    #[error("plugin startup backoff")]
    Backoff,
    #[error("initialize timed out")]
    InitializeTimeout,
    #[error("initialize mismatch")]
    Mismatch,
    #[error("plugin protocol violation")]
    Protocol,
    #[error("plugin exited")]
    Exited,
    #[error("plugin cancellation timed out")]
    CancelTimeout,
    #[error("plugin host closed")]
    Closed,
    #[error("action failed ({})",.0.code)]
    Action(RpcError),
}

#[derive(Debug)]
pub enum Event {
    Progress(ProgressParams),
    Log(LogParams),
}

type Stderr = Arc<Mutex<VecDeque<u8>>>;
type Reply = oneshot::Sender<Result<InvokeResult, Error>>;

struct Call {
    id: u64,
    task_id: String,
    message: custos_protocol::Message,
    events: mpsc::Sender<Event>,
    reply: Reply,
}

enum Command {
    Invoke(Call),
    Cancel(String),
    Abandon(u64),
}

struct Client {
    plugin: Arc<Plugin>,
    commands: mpsc::UnboundedSender<Command>,
    stderr: Stderr,
}

pub struct PluginHost {
    clients: BTreeMap<String, Client>,
    errors: BTreeMap<PathBuf, String>,
    stop: watch::Sender<bool>,
    next: AtomicU64,
}

impl PluginHost {
    pub async fn load(root: &Path, data_dir: &Path, timeouts: Timeouts) -> std::io::Result<Self> {
        let root = root.to_owned();
        let Catalog { plugins, errors } =
            tokio::task::spawn_blocking(move || Catalog::scan(&root)).await??;
        let (stop, _) = watch::channel(false);
        let mut clients = BTreeMap::new();
        for (name, plugin) in plugins {
            let plugin = Arc::new(plugin);
            let stderr = Stderr::default();
            let (commands, rx) = mpsc::unbounded_channel();
            tokio::spawn(worker::run(
                plugin.clone(),
                data_dir.join("plugin-data").join(&name),
                timeouts,
                stderr.clone(),
                rx,
                stop.subscribe(),
            ));
            clients.insert(
                name,
                Client {
                    plugin,
                    commands,
                    stderr,
                },
            );
        }
        Ok(Self {
            clients,
            errors,
            stop,
            next: AtomicU64::new(1),
        })
    }

    pub fn plugins(&self) -> impl Iterator<Item = &Manifest> {
        self.clients.values().map(|c| &c.plugin.manifest)
    }

    pub fn input_schema(&self, plugin: &str, action: &str) -> Option<&serde_json::Value> {
        self.clients.get(plugin)?.plugin.inputs.get(action)
    }

    pub fn load_errors(&self) -> &BTreeMap<PathBuf, String> {
        &self.errors
    }

    /// 最近 64 KiB 原始诊断内容，可能包含敏感信息。
    pub fn stderr(&self, plugin: &str) -> Option<Vec<u8>> {
        let bytes = self.clients.get(plugin)?.stderr.lock().ok()?;
        Some(bytes.iter().copied().collect())
    }

    /// 每次调用使用独立的有界事件通道和唯一任务号。事件按序入队，
    /// 调用方须持续消费，队列满时暂停读取该插件的输出，会拖慢其他调用。
    /// 接收端关闭后直接丢弃事件。
    /// 丢弃 future 会请求取消；保留匹配项直到响应或取消超时，迟到结果丢弃。
    pub async fn invoke(
        &self,
        plugin: &str,
        params: InvokeParams,
        events: mpsc::Sender<Event>,
    ) -> Result<InvokeResult, Error> {
        let (result, mut guard) = self.enqueue(plugin, params, events).await?;
        let outcome = result.await;
        guard.0 = None;
        outcome.unwrap_or(Err(Error::Closed))
    }

    async fn prepare(
        &self,
        plugin: &str,
        params: &InvokeParams,
        id: u64,
    ) -> Result<(&Client, custos_protocol::Message), Error> {
        if *self.stop.borrow() {
            return Err(Error::Closed);
        }
        let client = self.clients.get(plugin).ok_or(Error::Unknown)?;
        let schema = client
            .plugin
            .schemas
            .get(&params.action)
            .ok_or(Error::Unknown)?;
        if let Err(e) = schema.validate(&params.input) {
            return Err(Error::InvalidInput {
                path: e.instance_path().to_string(),
                rule: e.kind().keyword().to_owned(),
            });
        }
        // 使用协议编码器检查包含请求编号和转义字符在内的完整行。
        let message = custos_protocol::Message::Request {
            id: custos_protocol::Id::Number(id.into()),
            method: custos_protocol::method::ACTION_INVOKE.into(),
            params: Some(serde_json::json!(params)),
        };
        custos_protocol::write_message(&mut tokio::io::sink(), &message)
            .await
            .map_err(|_| Error::InvalidInput {
                path: String::new(),
                rule: "maximum encoded message size: 4 MiB".into(),
            })?;
        Ok((client, message))
    }

    async fn enqueue(
        &self,
        plugin: &str,
        params: InvokeParams,
        events: mpsc::Sender<Event>,
    ) -> Result<(oneshot::Receiver<Result<InvokeResult, Error>>, Abandon<'_>), Error> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (client, message) = self.prepare(plugin, &params, id).await?;
        let (reply, result) = oneshot::channel();
        client
            .commands
            .send(Command::Invoke(Call {
                id,
                task_id: params.task_id,
                message,
                events,
                reply,
            }))
            .map_err(|_| Error::Closed)?;
        Ok((result, Abandon(Some((&client.commands, id)))))
    }

    pub async fn cancel(&self, plugin: &str, task_id: &str) -> Result<(), Error> {
        self.clients
            .get(plugin)
            .ok_or(Error::Unknown)?
            .commands
            .send(Command::Cancel(task_id.into()))
            .map_err(|_| Error::Closed)
    }

    fn begin_shutdown(&self) {
        self.stop.send_replace(true);
    }

    pub async fn shutdown(&self) {
        self.begin_shutdown();
        for client in self.clients.values() {
            client.commands.closed().await
        }
    }
}

struct Abandon<'a>(Option<(&'a mpsc::UnboundedSender<Command>, u64)>);
impl Drop for Abandon<'_> {
    fn drop(&mut self) {
        if let Some((sender, id)) = self.0 {
            let _ = sender.send(Command::Abandon(id));
        }
    }
}
