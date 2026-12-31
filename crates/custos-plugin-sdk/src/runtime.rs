use super::*;
use custos_protocol::{
    CancelParams, Id, InitializeParams, InitializeResult, InvokeParams, MessageReader,
    PROTOCOL_VERSION, code, write_message,
};
use serde_json::json;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Duration, timeout};

const GRACE: Duration = Duration::from_secs(3);

#[derive(Default)]
struct Running {
    tasks: Mutex<HashMap<String, watch::Sender<bool>>>,
    empty: tokio::sync::Notify,
}

impl Running {
    async fn stop(&self) {
        {
            let tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
            if tasks.is_empty() {
                return;
            }
            for cancel in tasks.values() {
                cancel.send_replace(true);
            }
        }
        let _ = timeout(GRACE, async {
            while !self
                .tasks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            {
                self.empty.notified().await;
            }
        })
        .await;
    }
}

fn failure(code: i32, message: &str) -> Output {
    Err(RpcError {
        code,
        message: message.into(),
        data: None,
    })
}

impl Plugin {
    pub(super) async fn serve(
        self,
        input: impl AsyncRead + Unpin,
        output: impl AsyncWrite + Unpin,
    ) -> Result<(), Error> {
        let (control, controls) = mpsc::channel(16);
        let (events, messages) = mpsc::channel(16);
        let running = Arc::new(Running::default());
        let writer = write_loop(output, controls, messages);
        tokio::pin!(writer);
        let dispatch = tokio::select! {
            result = self.dispatch(MessageReader::new(input), &control, events, &running) => result,
            result = &mut writer => {
                running.stop().await;
                return result;
            },
        };
        let (shutdown, read_result) = match dispatch {
            Ok(id) => (id, Ok(())),
            Err(error) => (None, Err(error)),
        };
        let eof = shutdown.is_none();
        let cleanup = async {
            running.stop().await;
            let _ = control.send(Control::Stop(shutdown)).await;
        };
        let finish = async {
            let ((), result) = tokio::join!(cleanup, writer);
            result
        };
        let write_result = if eof {
            timeout(GRACE, finish).await.unwrap_or(Ok(()))
        } else {
            finish.await
        };
        read_result.and(write_result)
    }

    async fn dispatch(
        &self,
        mut reader: MessageReader<impl AsyncRead + Unpin>,
        control: &mpsc::Sender<Control>,
        events: mpsc::Sender<Message>,
        running: &Arc<Running>,
    ) -> Result<Option<Id>, Error> {
        let mut data_dir: Option<Arc<str>> = None;

        loop {
            let (id, name, params) = match reader.read().await {
                Err(Error::InvalidMessage) => continue,
                Err(error) => return Err(error),
                Ok(None) => return Ok(None),
                Ok(Some(Message::Request { id, method, params })) => (id, method, params),
                Ok(Some(Message::Notification { method, params }))
                    if data_dir.is_some() && method == method::ACTION_CANCEL =>
                {
                    if matches!(params, Some(Value::Object(_)))
                        && let Ok(cancel) =
                            serde_json::from_value::<CancelParams>(params.unwrap_or_default())
                        && let Some(tx) = running
                            .tasks
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(&cancel.task_id)
                    {
                        tx.send_replace(true);
                    }
                    continue;
                }
                _ => continue,
            };

            let outcome = match name.as_str() {
                method::INITIALIZE if data_dir.is_some() => {
                    failure(code::INVALID_REQUEST, "Already initialized")
                }
                method::INITIALIZE if !matches!(params, Some(Value::Object(_))) => {
                    failure(code::INVALID_PARAMS, "Invalid parameters")
                }
                method::INITIALIZE => {
                    match serde_json::from_value::<InitializeParams>(params.unwrap_or_default()) {
                        Err(_) => failure(code::INVALID_PARAMS, "Invalid parameters"),
                        Ok(p) if !p.protocol_versions.contains(&PROTOCOL_VERSION) => {
                            failure(code::INVALID_PARAMS, "Unsupported protocol version")
                        }
                        Ok(p) => {
                            data_dir = Some(p.data_dir.into());
                            Ok(json!(InitializeResult {
                                protocol_version: PROTOCOL_VERSION,
                                plugin: self.info.clone()
                            }))
                        }
                    }
                }
                _ if data_dir.is_none() => failure(code::INVALID_REQUEST, "Not initialized"),
                method::SHUTDOWN
                    if params.is_none()
                        || params == Some(json!({}))
                        || params == Some(json!([])) =>
                {
                    return Ok(Some(id));
                }
                method::SHUTDOWN => failure(code::INVALID_PARAMS, "Invalid parameters"),
                method::ACTION_INVOKE if !matches!(params, Some(Value::Object(_))) => {
                    failure(code::INVALID_PARAMS, "Invalid parameters")
                }
                method::ACTION_INVOKE => match invocation(params.unwrap_or_default()) {
                    Err(_) => failure(code::INVALID_PARAMS, "Invalid parameters"),
                    Ok((p, connection)) => match self.actions.get(&p.action) {
                        None => failure(code::ACTION_NOT_FOUND, "Unknown action"),
                        Some(handler) => {
                            if start(
                                running,
                                events.clone(),
                                handler.clone(),
                                id.clone(),
                                p,
                                connection,
                                data_dir.clone().unwrap_or_default(),
                            ) {
                                continue;
                            }
                            failure(code::INVALID_PARAMS, "Duplicate task id")
                        }
                    },
                },
                _ => failure(code::METHOD_NOT_FOUND, "Unknown method"),
            };
            if control
                .send(Control::Reply(Message::Response { id, outcome }))
                .await
                .is_err()
            {
                return Ok(None);
            }
        }
    }
}

struct Close(Arc<Mutex<bool>>);
impl Drop for Close {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }
}

fn invocation(value: Value) -> serde_json::Result<(InvokeParams, Option<Connection>)> {
    let mut params = serde_json::from_value::<InvokeParams>(value)?;
    let connection = serde_json::from_value(params.connection.take())?;
    Ok((params, connection))
}

fn start(
    running: &Arc<Running>,
    events: mpsc::Sender<Message>,
    handler: Handler,
    id: Id,
    p: InvokeParams,
    connection: Option<Connection>,
    data_dir: Arc<str>,
) -> bool {
    let (cancel, rx) = watch::channel(false);
    {
        let mut tasks = running.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let std::collections::hash_map::Entry::Vacant(entry) = tasks.entry(p.task_id.clone())
        else {
            return false;
        };
        entry.insert(cancel);
    }
    let ctx = Context {
        data_dir,
        workspace: p.workspace.map(Arc::from),
        artifacts: p.artifacts.into(),
        backup_before: p.backup_before.map(Arc::new),
        connection: connection.map(Arc::new),
        task_id: Arc::from(p.task_id.as_str()),
        cancel: rx,
        events: events.clone(),
        closed: Arc::default(),
    };
    let call = tokio::spawn(async move {
        let _close = Close(ctx.closed.clone());
        let result = handler(ctx, p.input).await;
        result.map(|output| Value::Object([("output".into(), output)].into_iter().collect()))
    });
    let running = running.clone();
    tokio::spawn(async move {
        let outcome = call
            .await
            .unwrap_or_else(|_| failure(code::EXECUTION_FAILED, "Action failed"));
        let slot = events.reserve().await;
        let mut tasks = running.tasks.lock().unwrap_or_else(|e| e.into_inner());
        tasks.remove(&p.task_id);
        if let Ok(slot) = slot {
            slot.send(Message::Response { id, outcome });
        }
        if tasks.is_empty() {
            running.empty.notify_one();
        }
    });
    true
}

enum Control {
    Reply(Message),
    Stop(Option<Id>),
}

async fn write_loop(
    mut output: impl AsyncWrite + Unpin,
    mut controls: mpsc::Receiver<Control>,
    mut messages: mpsc::Receiver<Message>,
) -> Result<(), Error> {
    loop {
        let message = tokio::select! {
            biased;
            Some(control) = controls.recv() => match control {
                Control::Reply(message) => message,
                Control::Stop(id) => {
                    messages.close();
                    while let Some(message) = messages.recv().await {
                        write_one(&mut output, message).await?;
                    }
                    if let Some(id) = id {
                        write_one(&mut output, Message::Response {id, outcome: Ok(Value::Null)}).await?;
                    }
                    return Ok(())
                }
            },
            Some(message) = messages.recv() => message,
            else => return Ok(())
        };
        write_one(&mut output, message).await?;
    }
}

async fn write_one(output: &mut (impl AsyncWrite + Unpin), message: Message) -> Result<(), Error> {
    match write_message(output, &message).await {
        Err(Error::TooLong) => {
            if let Message::Response { id, .. } = message {
                write_message(
                    output,
                    &Message::Response {
                        id,
                        outcome: failure(code::EXECUTION_FAILED, "Output too large"),
                    },
                )
                .await?;
            }
        }
        result => result?,
    }
    Ok(())
}
