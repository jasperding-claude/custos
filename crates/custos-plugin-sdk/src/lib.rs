#![doc = include_str!("../../../docs/plugin-sdk.md")]

use custos_protocol::{
    Error, LogLevel, LogParams, Message, PluginInfo, ProgressParams, RpcError, method,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, watch};

pub use custos_protocol::{Connection, Secret};
mod runtime;

type Output = Result<Value, RpcError>;
type Handler =
    Arc<dyn Fn(Context, Value) -> Pin<Box<dyn Future<Output = Output> + Send>> + Send + Sync>;

pub struct Plugin {
    info: PluginInfo,
    actions: HashMap<String, Handler>,
}

impl Plugin {
    pub fn new(id: &str, version: &str) -> Self {
        Self {
            info: PluginInfo {
                id: id.into(),
                version: version.into(),
            },
            actions: HashMap::new(),
        }
    }

    pub fn action<F, Fut>(mut self, name: &str, handler: F) -> Self
    where
        F: Fn(Context, Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Output> + Send + 'static,
    {
        self.actions.insert(
            name.into(),
            Arc::new(move |ctx, input| Box::pin(handler(ctx, input))),
        );
        self
    }

    pub fn run(self) -> Result<(), Error> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        std::panic::set_hook(Box::new(|info| {
            use std::io::Write;
            if let Some(location) = info.location() {
                let _ = writeln!(
                    std::io::stderr(),
                    "Plugin panic at {}:{}",
                    location.file(),
                    location.line()
                );
            } else {
                let _ = writeln!(std::io::stderr(), "Plugin panic");
            }
        }));
        let result =
            rt.block_on(async { self.serve(tokio::io::stdin(), tokio::io::stdout()).await });
        rt.shutdown_background();
        result
    }
}

#[derive(Clone)]
pub struct Context {
    data_dir: Arc<str>,
    workspace: Option<Arc<str>>,
    artifacts: Arc<[custos_protocol::Artifact]>,
    backup_before: Option<Arc<custos_protocol::BackupBefore>>,
    connection: Option<Arc<Connection>>,
    task_id: Arc<str>,
    cancel: watch::Receiver<bool>,
    events: mpsc::Sender<Message>,
    closed: Arc<Mutex<bool>>,
}

impl Context {
    pub fn data_dir(&self) -> &std::path::Path {
        std::path::Path::new(&*self.data_dir)
    }
    pub fn workspace(&self) -> Option<&std::path::Path> {
        self.workspace.as_deref().map(std::path::Path::new)
    }
    pub fn artifacts(&self) -> &[custos_protocol::Artifact] {
        &self.artifacts
    }
    pub fn backup_before(&self) -> Option<&custos_protocol::BackupBefore> {
        self.backup_before.as_deref()
    }

    pub fn is_view(&self) -> bool {
        self.task_id.starts_with(custos_protocol::VIEW_PREFIX)
    }

    pub fn connection(&self) -> Option<&Connection> {
        self.connection.as_deref()
    }
    pub async fn cancelled(&self) {
        let _ = self.cancel.clone().wait_for(|v| *v).await;
    }

    pub fn cancelled_error(&self) -> RpcError {
        RpcError {
            code: custos_protocol::code::CANCELLED,
            message: "Cancelled".into(),
            data: None,
        }
    }

    pub async fn progress(&self, percent: Option<u8>, message: impl Into<String>) {
        self.notify(
            method::TASK_PROGRESS,
            serde_json::to_value(ProgressParams {
                task_id: self.task_id.to_string(),
                percent: percent.map(|p| p.min(100)),
                message: message.into(),
            }),
        )
        .await;
    }

    pub async fn log(&self, level: LogLevel, message: impl Into<String>) {
        self.notify(
            method::TASK_LOG,
            serde_json::to_value(LogParams {
                task_id: self.task_id.to_string(),
                level,
                message: message.into(),
            }),
        )
        .await;
    }

    async fn notify(&self, method: &str, params: serde_json::Result<Value>) {
        let Ok(params) = params else { return };
        if *self.closed.lock().unwrap_or_else(|e| e.into_inner()) {
            return;
        }
        let slot = tokio::select! {
            biased;
            slot = self.events.reserve() => slot,
            _ = self.cancelled() => return,
        };
        let closed = self.closed.lock().unwrap_or_else(|e| e.into_inner());
        if !*closed && let Ok(slot) = slot {
            slot.send(Message::Notification {
                method: method.into(),
                params: Some(params),
            });
        }
    }
}

#[cfg(test)]
mod tests;
