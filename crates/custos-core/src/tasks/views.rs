//! 实时查询只读连接快照，通知随响应返回，不经过任务写入者。
use super::*;
use serde_json::json;
use std::sync::Mutex;
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout_at},
};

#[derive(Clone, Serialize)]
pub struct ViewResult {
    pub output: Value,
    pub events: Vec<Value>,
    pub truncated: bool,
}

#[derive(Hash, Eq, PartialEq)]
struct Key {
    plugin: String,
    view: String,
    connection: i64,
    version: i64,
    input: Value,
}
type Shared = watch::Sender<Option<Result<ViewResult>>>;
type Flights = Arc<Mutex<HashMap<Arc<Key>, Shared>>>;

#[derive(Default)]
pub(super) struct Gates<T = tokio::sync::RwLock<()>>(Mutex<HashMap<i64, std::sync::Weak<T>>>);
pub(super) struct Queries {
    pub gates: Gates,
    flights: Flights,
    slots: Arc<Semaphore>,
}

impl<T: Default> Gates<T> {
    // 视图从取快照到结束持读锁；改密入队到暂存提交持写锁，防止旧快照跨越改密。
    pub(super) fn gate(&self, id: i64) -> Result<Arc<T>> {
        let mut gates = self.0.lock().map_err(|_| TaskError::Closed)?;
        gates.retain(|_, v| v.strong_count() > 0);
        if let Some(gate) = gates.get(&id).and_then(std::sync::Weak::upgrade) {
            return Ok(gate);
        }
        let gate = Arc::new(T::default());
        gates.insert(id, Arc::downgrade(&gate));
        Ok(gate)
    }
}
impl Queries {
    #[cfg(test)]
    pub(super) fn waiters(&self) -> usize {
        self.flights
            .lock()
            .map(|map| map.values().map(Shared::receiver_count).sum())
            .unwrap_or_default()
    }
    pub fn new() -> Self {
        Self {
            gates: Gates::default(),
            flights: Flights::default(),
            slots: Arc::new(Semaphore::new(4)),
        }
    }
}

impl TaskEngine {
    pub async fn query_view(
        &self,
        plugin: &str,
        view: &str,
        connection: i64,
        input: Value,
    ) -> Result<ViewResult> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut stop = self.stop.subscribe();
        let request = async {
            let manifest = &self
                .host
                .clients
                .get(plugin)
                .ok_or(TaskError::Unknown)?
                .plugin
                .manifest;
            let spec = manifest
                .views
                .iter()
                .find(|v| v.id == view)
                .ok_or(TaskError::Unknown)?;
            let action = manifest
                .actions
                .iter()
                .find(|a| a.id == spec.action && a.connection && a.risk == Risk::Safe)
                .ok_or(TaskError::Unknown)?;
            let (_, params) = self.validate(plugin, &action.id, input).await?;
            let guard = self
                .views
                .gates
                .gate(connection)?
                .try_read_owned()
                .map_err(|_| TaskError::Pending)?;
            let snapshot =
                connections::Snapshot::read(&mut *self.readers.acquire().await?, connection)
                    .await?;
            if snapshot.data.rotation_task.is_some() {
                return Err(TaskError::Pending);
            }
            let key = Arc::new(Key {
                plugin: plugin.into(),
                view: view.into(),
                connection,
                version: snapshot.data.version,
                input: params.input.clone(),
            });
            let mut response = self.join_view(key, snapshot, params, deadline, guard)?;
            response.changed().await.map_err(|_| TaskError::Closed)?;
            response.borrow().clone().ok_or(TaskError::Closed)?
        };
        tokio::select! {
            biased;
            _=stop.wait_for(|s| *s)=>Err(TaskError::Closed),
            result=timeout_at(deadline,request)=>result.map_err(|_|TaskError::ViewTimeout)?,
        }
    }

    fn join_view(
        &self,
        key: Arc<Key>,
        snapshot: connections::Snapshot,
        mut params: InvokeParams,
        deadline: Instant,
        lease: tokio::sync::OwnedRwLockReadGuard<()>,
    ) -> Result<watch::Receiver<Option<Result<ViewResult>>>> {
        let flights = self.views.flights.clone();
        let mut map = self.views.flights.lock().map_err(|_| TaskError::Closed)?;
        if let Some(tx) = map.get(&key) {
            let rx = tx.subscribe();
            // 最后一位等待者已离开时不能复活正在取消的调用。
            if tx.receiver_count() > 1 {
                return Ok(rx);
            }
        }
        let permit = self
            .views
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| TaskError::ViewBusy)?;
        let (tx, rx) = watch::channel(None);
        map.insert(key.clone(), tx.clone());
        let host = self.host.clone();
        let keys = self.keys.clone();
        let mut stop = self.stop.subscribe();
        params.task_id = format!(
            "{}{}",
            custos_protocol::VIEW_PREFIX,
            host.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        tokio::spawn(async move {
            let _lease = lease;
            let work = async {
                let data = snapshot.resolve(&host, &key.plugin, &keys, None).await?;
                params.connection = crate::redact::wire(&data);
                let (events, mut stream) = mpsc::channel(8);
                // 名额直到插件实际响应或进程退出才归还，包括取消等待期。
                let (reply, mut guard) = host
                    .enqueue(&key.plugin, params, events, Some(permit))
                    .await
                    .map_err(failure)?;
                let mut result = ViewResult {
                    output: Value::Null,
                    events: Vec::new(),
                    truncated: false,
                };
                let mut remaining = 65536usize;
                while let Some(event) = stream.recv().await {
                    let (kind, payload) = match event {
                        Event::Log(p) => ("log", json!({"level":p.level,"message":p.message})),
                        Event::Progress(p) => {
                            ("progress", json!({"percent":p.percent,"message":p.message}))
                        }
                    };
                    let n = payload["message"].as_str().map_or(0, str::len);
                    if result.events.len() >= 128 || n > remaining {
                        result.truncated = true;
                        continue;
                    }
                    remaining -= n;
                    result.events.push(json!({"kind":kind,"payload":payload,"created_at":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64}));
                }
                let outcome = reply.await.unwrap_or(Err(Error::Closed));
                guard.0 = None;
                result.output = outcome.map_err(failure)?.output;
                Ok(result)
            };
            let result = tokio::select! {
                biased;
                _=tx.closed()=>Err(TaskError::Closed),
                _=stop.wait_for(|s|*s)=>Err(TaskError::Closed),
                r=timeout_at(deadline,work)=>r.unwrap_or(Err(TaskError::ViewTimeout)),
            };
            if let Ok(mut map) = flights.lock()
                && map.get(&key).is_some_and(|other| tx.same_channel(other))
            {
                map.remove(&key);
            }
            let _ = tx.send(Some(result));
        });
        Ok(rx)
    }
}

fn failure(e: Error) -> TaskError {
    match e {
        Error::Closed => TaskError::Closed,
        Error::InvalidInput { path, rule } => TaskError::InvalidInput { path, rule },
        Error::Backoff => TaskError::ViewBusy,
        other => TaskError::ViewFailed(
            End::resolve(Err(other), false, false)
                .error
                .map(|(_, message)| message)
                .unwrap_or_default(),
        ),
    }
}
