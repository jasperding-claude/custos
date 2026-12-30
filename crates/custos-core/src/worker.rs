use super::{Call, Command, Error, Event, Plugin, Reply, Stderr, Timeouts};
use custos_platform::ProcessTree;
use custos_protocol::{
    Id, InitializeResult, InvokeResult, Message, MessageReader, PROTOCOL_VERSION, RpcError, code,
    method, write_message,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
    time::{Instant, sleep_until},
};

type Inbox = mpsc::UnboundedReceiver<Command>;
enum Outbound {
    Control(Message),
    Invoke(custos_protocol::Secret<Vec<u8>>, bool),
}
struct Writer(mpsc::UnboundedSender<Outbound>);
impl Writer {
    fn send(&self, message: Message) {
        let _ = self.0.send(Outbound::Control(message));
    }
}

pub(super) async fn run(
    plugin: Arc<Plugin>,
    data_dir: PathBuf,
    timeouts: Timeouts,
    stderr: Stderr,
    mut inbox: Inbox,
    mut stop: watch::Receiver<bool>,
) {
    let mut backoff = Backoff::default();
    loop {
        let first = tokio::select! {
            biased;
            _ = stop.changed() => return,
            cmd = inbox.recv() => match cmd {
                Some(Command::Invoke(call)) => call,
                Some(_) => continue,
                None => return
            }
        };
        if first.reply.is_closed() {
            continue;
        }
        if backoff.active() {
            let _ = first.reply.send(Err(Error::Backoff));
            continue;
        }

        // 每轮独占请求表和所有管道。先丢弃旧进程，再唤醒调用方。
        let mut session = Session {
            first: Some(first),
            delivery: None,
            pending: HashMap::new(),
            timeouts,
        };
        let error = session
            .serve(&plugin, &data_dir, &stderr, &mut inbox, &mut stop)
            .await;
        if let Some(call) = session.first {
            backoff.failed(Instant::now());
            let _ = call.reply.send(Err(error.clone()));
        } else {
            backoff.reset();
        }
        for task in session.pending.into_values() {
            let _ = task.reply.send(Err(error.clone()));
        }
        if *stop.borrow() || stop.has_changed().is_err() {
            return;
        }
    }
}

struct Pending {
    view: Option<tokio::sync::OwnedSemaphorePermit>,
    redactor: super::redact::Redactor,
    task_id: String,
    events: mpsc::Sender<Event>,
    reply: Reply,
    deadline: Option<Instant>,
}

struct Session {
    first: Option<Call>,
    delivery: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send>>>,
    pending: HashMap<Id, Pending>,
    timeouts: Timeouts,
}

fn request(id: Id, method: &str, params: Option<Value>) -> Message {
    Message::Request {
        id,
        method: method.into(),
        params,
    }
}

async fn deadline(at: Option<Instant>) {
    match at {
        Some(t) => sleep_until(t).await,
        None => std::future::pending().await,
    }
}

impl Session {
    async fn serve(
        &mut self,
        plugin: &Plugin,
        data_dir: &Path,
        stderr: &Stderr,
        inbox: &mut Inbox,
        stop: &mut watch::Receiver<bool>,
    ) -> Error {
        let program = plugin.entry.clone();
        let Some(data_dir) = data_dir.to_str() else {
            return Error::Startup;
        };
        let dir = PathBuf::from(data_dir);
        let spawn = tokio::task::spawn_blocking(move || {
            // 先检查共享父目录，避免经由符号链接写入其他位置。
            custos_platform::private_dir(
                dir.parent()
                    .ok_or_else(|| std::io::Error::other("missing plugin data parent"))?,
            )?;
            custos_platform::private_dir(&dir)?;
            ProcessTree::spawn(&program)
        });
        let Ok(Ok((mut tree, mut stdin, stdout, mut diagnostics))) = spawn.await else {
            return Error::Startup;
        };
        let mut reader = MessageReader::new(stdout);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let tx = Writer(tx);
        // stderr 是共享字节流，无法可靠划分任务或跨块匹配。发过连接后只排空，不保留。
        use std::sync::atomic::{AtomicBool, Ordering};
        let private = Arc::new(AtomicBool::new(false));
        let flag = private.clone();
        // 与监督循环并发轮询的唯一写者。仅在整个会话销毁时中断写入。
        let mut writer = tokio::task::JoinSet::new();
        writer.spawn(async move {
            while let Some(message) = rx.recv().await {
                match message {
                    Outbound::Control(message) => write_message(&mut stdin, &message).await?,
                    Outbound::Invoke(bytes, connected) => {
                        if connected {
                            flag.store(true, Ordering::Release);
                        }
                        stdin.write_all(bytes.expose()).await?;
                        stdin.flush().await?;
                    }
                }
            }
            Ok::<_, custos_protocol::Error>(())
        });
        let drain = async {
            let mut buf = [0; 8192];
            while let Ok(n @ 1..) = diagnostics.read(&mut buf).await {
                if private.load(Ordering::Acquire) {
                    continue;
                }
                if let Ok(mut tail) = stderr.lock() {
                    let remove = (tail.len() + n).saturating_sub(65536);
                    tail.drain(..remove);
                    tail.extend(&buf[..n]);
                }
            }
        };
        // 写端断开或组长退出时先销毁进程树，保留独立的 stdout 读端。
        let wait = async move {
            tokio::select! {
                _ = tree.wait() => {},
                _ = writer.join_next() => {},
            }
            drop(tree);
        };
        tokio::pin!(drain, wait);
        let init = Id::String("init".into());
        let shutdown = Id::String("shutdown".into());
        tx.send(request(
            init,
            method::INITIALIZE,
            Some(json!({
                "protocol_versions":[PROTOCOL_VERSION],"core_version":env!("CARGO_PKG_VERSION"),
                "data_dir":data_dir,"locale":"zh-CN"
            })),
        ));
        let handshake = Instant::now() + self.timeouts.initialize;
        let mut closing = None;
        let mut eof = false;
        let mut draining = None;
        let mut drained = false;
        loop {
            let ended = if closing.is_some() {
                Error::Closed
            } else {
                Error::Exited
            };
            if eof && draining.is_some() {
                return ended;
            }
            let cancel = self.pending.values().filter_map(|p| p.deadline).min();
            tokio::select! {
                _ = stop.changed(), if closing.is_none() => {
                    if self.first.is_some() {
                        return Error::Closed;
                    }
                    closing = Some(Instant::now() + self.timeouts.shutdown);
                    tx.send(request(shutdown.clone(), method::SHUTDOWN, None));
                }
                _ = deadline(closing) => return Error::Closed,
                _ = sleep_until(handshake), if self.first.is_some() => return Error::InitializeTimeout,
                _ = deadline(cancel) => return Error::CancelTimeout,
                _ = &mut wait, if draining.is_none() => {
                    // 给管道内已写出的事件和结果留出交付时间。
                    draining = Some(Instant::now()+Duration::from_secs(2));
                }
                _ = deadline(draining) => return ended,
                _ = async { if let Some(send)=&mut self.delivery {send.await} }, if self.delivery.is_some() => self.delivery=None,
                _ = &mut drain, if !drained => drained = true,
                command = inbox.recv(), if self.first.is_none() && closing.is_none() && draining.is_none() => {
                    match command {
                        Some(Command::Invoke(call)) => self.invoke(call, &tx),
                        Some(Command::Cancel(task)) => self.cancel(&tx, |_, p| p.task_id == task),
                        Some(Command::Abandon(n)) => self.cancel(&tx, |id, _| *id == Id::Number(n.into())),
                        None => return Error::Closed
                    }
                }
                result = reader.read(), if !eof && self.delivery.is_none() => {
                    let message = match result {
                        Ok(Some(message)) => message,
                        Ok(None) if closing.is_some() => {
                            eof = true;
                            continue;
                        }
                        Ok(None) | Err(custos_protocol::Error::Io(_) | custos_protocol::Error::Truncated) => return ended,
                        Err(_) => return Error::Protocol,
                    };
                    if let Err(error) = self.receive(plugin, message, &tx, closing.is_some()) {
                        return error;
                    }
                }
            }
        }
    }

    fn receive(
        &mut self,
        plugin: &Plugin,
        message: Message,
        tx: &Writer,
        closing: bool,
    ) -> Result<(), Error> {
        match message {
            Message::Response {
                id: Id::String(id),
                outcome,
            } if id == "init" && self.first.is_some() => {
                let info: InitializeResult =
                    serde_json::from_value(outcome.map_err(|_| Error::Mismatch)?)
                        .map_err(|_| Error::Protocol)?;
                if info.protocol_version != PROTOCOL_VERSION
                    || info.plugin.id != plugin.manifest.id
                    || info.plugin.version != plugin.manifest.version.to_string()
                {
                    return Err(Error::Mismatch);
                }
                if let Some(call) = self.first.take() {
                    self.invoke(call, tx)
                }
            }
            Message::Response {
                id: Id::String(id),
                outcome,
            } if id == "shutdown" && closing => {
                if !matches!(outcome, Ok(Value::Null)) {
                    return Err(Error::Protocol);
                }
            }
            Message::Response { id, outcome } => {
                if let std::collections::hash_map::Entry::Occupied(task) = self.pending.entry(id) {
                    let answer = match outcome {
                        Ok(value) => {
                            let mut result = serde_json::from_value::<InvokeResult>(value)
                                .map_err(|_| Error::Protocol)?;
                            task.get().redactor.value(&mut result.output);
                            Ok(result)
                        }
                        Err(mut error) => {
                            task.get().redactor.text(&mut error.message);
                            if let Some(data) = &mut error.data {
                                task.get().redactor.value(data);
                            }
                            Err(Error::Action(error))
                        }
                    };
                    let _ = task.remove().reply.send(answer);
                }
            }
            Message::Notification { method, params } => {
                self.notify(&method, params.unwrap_or_default())
                    .map_err(|_| Error::Protocol)?;
            }
            Message::Request { id, .. } => {
                tx.send(Message::Response {
                    id,
                    outcome: Err(RpcError {
                        code: code::METHOD_NOT_FOUND,
                        message: "Method not found".into(),
                        data: None,
                    }),
                });
            }
        }
        Ok(())
    }

    fn invoke(&mut self, call: Call, tx: &Writer) {
        // 已有视图在等取消确认时，不继续往可能卡死的进程堆积查询。
        if call.view.is_some()
            && self
                .pending
                .values()
                .any(|p| p.view.is_some() && p.deadline.is_some())
        {
            let _ = call.reply.send(Err(Error::Backoff));
            return;
        }
        if call.reply.is_closed() {
            return;
        }
        if self.pending.values().any(|p| p.task_id == call.task_id) {
            let _ = call.reply.send(Err(Error::Duplicate));
            return;
        }
        let id = Id::Number(call.id.into());
        let _ = tx.0.send(Outbound::Invoke(call.message, call.connected));
        self.pending.insert(
            id,
            Pending {
                view: call.view,
                redactor: call.redactor,
                task_id: call.task_id,
                events: call.events,
                reply: call.reply,
                deadline: None,
            },
        );
    }

    fn cancel(&mut self, tx: &Writer, matches: impl Fn(&Id, &Pending) -> bool) {
        if let Some((_, p)) = self.pending.iter_mut().find(|(id, p)| matches(id, p))
            && p.deadline.is_none()
        {
            p.deadline = Some(Instant::now() + self.timeouts.cancel);
            tx.send(Message::Notification {
                method: method::ACTION_CANCEL.into(),
                params: Some(json!({"task_id":p.task_id})),
            });
        }
    }

    fn notify(&mut self, name: &str, params: Value) -> serde_json::Result<()> {
        let mut event = match name {
            method::TASK_PROGRESS => Event::Progress(serde_json::from_value(params)?),
            method::TASK_LOG => Event::Log(serde_json::from_value(params)?),
            _ => return Ok(()),
        };
        let task = match &event {
            Event::Progress(p) => &p.task_id,
            Event::Log(p) => &p.task_id,
        };
        if let Some(p) = self.pending.values().find(|p| p.task_id == *task) {
            p.redactor.text(match &mut event {
                Event::Progress(v) => &mut v.message,
                Event::Log(v) => &mut v.message,
            });
            let Err(mpsc::error::TrySendError::Full(event)) = p.events.try_send(event) else {
                return Ok(());
            };
            let events = p.events.clone();
            self.delivery = Some(Box::pin(async move {
                let _ = events.send(event).await;
            }));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Backoff {
    retry: Option<Instant>,
    failures: u32,
}

impl Backoff {
    fn active(&self) -> bool {
        self.retry.is_some_and(|t| Instant::now() < t)
    }

    fn reset(&mut self) {
        *self = Self::default();
    }

    fn failed(&mut self, now: Instant) {
        let delay = Duration::from_millis(100 << self.failures).min(Duration::from_secs(30));
        self.retry = Some(now + delay);
        self.failures = (self.failures + 1).min(9);
    }
}

#[test]
fn backoff_grows_caps_and_resets() {
    let mut backoff = Backoff::default();
    let now = Instant::now();
    for ms in [
        100, 200, 400, 800, 1600, 3200, 6400, 12800, 25600, 30000, 30000,
    ] {
        backoff.failed(now);
        assert_eq!(backoff.retry, Some(now + Duration::from_millis(ms)));
    }
    backoff.reset();
    assert!(!backoff.active());
    backoff.failed(now);
    assert_eq!(backoff.retry, Some(now + Duration::from_millis(100)));
}
