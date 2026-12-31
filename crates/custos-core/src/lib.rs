mod load;
mod redact;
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
    view: Option<tokio::sync::OwnedSemaphorePermit>,
    redactor: redact::Redactor,
    id: u64,
    task_id: String,
    message: custos_protocol::Secret<Vec<u8>>,
    connected: bool,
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

fn invalid_number(value: &serde_json::Value) -> Option<String> {
    use serde_json::Value;
    match value {
        Value::Number(n)
            if !n.is_i64() && !n.is_u64() && !n.as_f64().is_some_and(f64::is_finite) =>
        {
            Some(String::new())
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(i, v)| invalid_number(v).map(|path| format!("/{i}{path}"))),
        Value::Object(fields) => fields.iter().find_map(|(k, v)| {
            invalid_number(v)
                .map(|path| format!("/{}{path}", k.replace('~', "~0").replace('/', "~1")))
        }),
        _ => None,
    }
}

const NUMBER_RANGE: &str = "number_out_of_range";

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

    pub fn connection_schema(&self, plugin: &str) -> Option<&serde_json::Value> {
        Some(&self.clients.get(plugin)?.plugin.connection.as_ref()?.raw)
    }

    pub fn input_schema(&self, plugin: &str, action: &str) -> Option<&serde_json::Value> {
        self.clients.get(plugin)?.plugin.inputs.get(action)
    }

    pub fn load_errors(&self) -> &BTreeMap<PathBuf, String> {
        &self.errors
    }

    pub fn stderr(&self, plugin: &str) -> Option<Vec<u8>> {
        let bytes = self.clients.get(plugin)?.stderr.lock().ok()?;
        Some(bytes.iter().copied().collect())
    }

    pub async fn invoke(
        &self,
        plugin: &str,
        params: InvokeParams,
        events: mpsc::Sender<Event>,
    ) -> Result<InvokeResult, Error> {
        if *self.stop.borrow() {
            return Err(Error::Closed);
        }
        if params.workspace.is_some()
            || !params.artifacts.is_empty()
            || params.backup_before.is_some()
        {
            return Err(Error::Unknown);
        }
        if self.clients.get(plugin).is_some_and(|c| {
            c.plugin
                .manifest
                .actions
                .iter()
                .any(|a| a.id == params.action && a.risk == custos_protocol::Risk::Dangerous)
        }) {
            return Err(Error::InvalidInput {
                path: "/confirm".into(),
                rule: "confirmation_required".into(),
            });
        }
        let (result, mut guard) = self.enqueue(plugin, params, events, None).await?;
        let outcome = result.await;
        guard.0 = None;
        outcome.unwrap_or(Err(Error::Closed))
    }

    async fn prepare(
        &self,
        plugin: &str,
        params: &mut InvokeParams,
        id: u64,
    ) -> Result<(&Client, custos_protocol::Secret<Vec<u8>>), Error> {
        if *self.stop.borrow() {
            return Err(Error::Closed);
        }
        let client = self.clients.get(plugin).ok_or(Error::Unknown)?;
        let schema = client
            .plugin
            .schemas
            .get(&params.action)
            .ok_or(Error::Unknown)?;
        if let Some(path) = invalid_number(&params.input)
            .or_else(|| invalid_number(&params.connection["config"]).map(|p| format!("/config{p}")))
        {
            return Err(Error::InvalidInput {
                path,
                rule: NUMBER_RANGE.into(),
            });
        }
        if let Err(e) = schema.validate(&params.input) {
            return Err(Error::InvalidInput {
                path: e.instance_path().to_string(),
                rule: e.kind().keyword().to_owned(),
            });
        }
        let mut obj = serde_json::json!({
            "task_id":params.task_id, "action":params.action, "input":params.input
        });
        if let Some(dir) = params.workspace.take() {
            obj["workspace"] = dir.into();
        }
        if !params.artifacts.is_empty() {
            obj["artifacts"] = serde_json::json!(params.artifacts);
        }
        if let Some(before) = &params.backup_before {
            obj["backup_before"] = serde_json::json!(before);
        }
        obj["connection"] = params.connection.take();
        let mut message = custos_protocol::Message::Request {
            id: custos_protocol::Id::Number(id.into()),
            method: custos_protocol::method::ACTION_INVOKE.into(),
            params: Some(obj),
        };
        let mut bytes = custos_protocol::Secret::new(Vec::new());
        let encoded = custos_protocol::write_message(bytes.expose_mut(), &message).await;
        let sent = message.params_mut().map(|obj| &mut obj["connection"]);
        redact::clear(sent.unwrap_or(&mut serde_json::Value::Null));
        encoded.map_err(|_| Error::InvalidInput {
            path: String::new(),
            rule: "maximum encoded message size: 4 MiB".into(),
        })?;
        Ok((client, bytes))
    }

    async fn enqueue(
        &self,
        plugin: &str,
        params: InvokeParams,
        events: mpsc::Sender<Event>,
        view: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<(oneshot::Receiver<Result<InvokeResult, Error>>, Abandon<'_>), Error> {
        let mut params = params;
        if tasks::needs_connection(self, plugin, &params.action) == params.connection.is_null() {
            return Err(Error::InvalidInput {
                path: "/connection".into(),
                rule: "connection".into(),
            });
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let connected = !params.connection.is_null()
            || params.workspace.is_some()
            || !params.artifacts.is_empty();
        let mut redactor = redact::Redactor::new(&params.connection);
        for path in params
            .workspace
            .iter()
            .chain(params.artifacts.iter().map(|a| &a.path))
        {
            redactor.path(path);
        }
        let (client, message) = self.prepare(plugin, &mut params, id).await?;
        let (reply, result) = oneshot::channel();
        let sent = client.commands.send(Command::Invoke(Call {
            view,
            redactor,
            connected,
            id,
            task_id: params.task_id,
            message,
            events,
            reply,
        }));
        sent.map_err(|_| Error::Closed)?;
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

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
