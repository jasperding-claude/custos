mod backups;
mod schedules;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, StatusCode as Status, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use custos_core::{
    PluginHost,
    tasks::{AuditFilter, Confirmation, ConnectionInput, SecretPatch, TaskEngine, TaskError},
};
use custos_protocol::{ResultView, Risk};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::watch;

const MAX_BODY: usize = 4 * 1024 * 1024;
struct App {
    host: Arc<PluginHost>,
    engine: Arc<TaskEngine>,
    errors: Vec<Value>,
    port: u16,
    token: Vec<u8>,
    stop: watch::Sender<bool>,
    closed: watch::Receiver<()>,
}
type Shared = Arc<App>;
pub fn router(
    host: Arc<PluginHost>,
    engine: Arc<TaskEngine>,
    root: PathBuf,
    port: u16,
    token: Vec<u8>,
    stop: watch::Sender<bool>,
    closed: watch::Receiver<()>,
) -> Router {
    let errors = host
        .load_errors()
        .iter()
        .map(|(path, reason)| {
            let relative = path
                .strip_prefix(&root)
                .unwrap_or(std::path::Path::new("."));
            let reason = if root.is_absolute() {
                reason.replace(root.to_string_lossy().as_ref(), ".")
            } else {
                reason.clone()
            };
            tracing::warn!(path = %relative.display(), reason = %reason, "plugin load failed");
            json!({
                "path": relative.to_string_lossy(), "code": "plugin_load_failed",
                "message": format!("插件加载失败：{reason}")
            })
        })
        .collect();
    let app = Arc::new(App {
        host,
        engine,
        errors,
        port,
        token,
        stop,
        closed,
    });
    Router::new()
        .route(
            "/api/health",
            get(|| async { Json(json!({"status":"ok"})) }),
        )
        .route(
            "/api/info",
            get(|| async { Json(json!({"version":env!("CARGO_PKG_VERSION")})) }),
        )
        .route("/api/backups", get(backups::list))
        .route(
            "/api/backups/{id}",
            get(backups::detail)
                .patch(backups::patch)
                .delete(backups::delete),
        )
        .route("/api/backups/{id}/verify", post(backups::verify))
        .route("/api/backups/{id}/files/{n}", get(backups::download))
        .route("/api/plugins", get(plugins))
        .route("/api/connections", get(connections).post(create_connection))
        .route(
            "/api/connections/{id}",
            get(connection)
                .put(update_connection)
                .delete(delete_connection),
        )
        .route("/api/connections/{id}/metrics", get(metrics))
        .route("/api/connections/{id}/test", post(test_saved))
        .route("/api/connections/{id}/rotate", post(rotate))
        .route("/api/connections/{id}/resolve", post(resolve))
        .route("/api/connections/test", post(test_unsaved))
        .route("/api/audit", get(audit))
        .route("/api/views/{plugin}/{view}", post(query_view))
        .route("/api/tasks", get(list).post(create))
        .route("/api/tasks/{id}", get(detail))
        .route("/api/tasks/{id}/cancel", post(cancel))
        .route("/api/tasks/{id}/events", get(history))
        .route("/api/presets", get(presets).post(create_preset))
        .route(
            "/api/presets/{id}",
            get(preset).put(update_preset).delete(delete_preset),
        )
        .route("/api/presets/{id}/run", post(run_preset))
        .route(
            "/api/schedules",
            get(schedules::list).post(schedules::create),
        )
        .route("/api/schedules/preview", post(schedules::preview))
        .route(
            "/api/schedules/{id}",
            get(schedules::detail)
                .put(schedules::update)
                .delete(schedules::delete),
        )
        .route("/api/schedules/{id}/run", post(schedules::run))
        .route("/api/schedules/{id}/runs", get(schedules::runs))
        .route("/api/events", get(events))
        .route("/api/shutdown", post(shutdown))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .with_state(app)
}

#[derive(Clone)]
struct ErrorBody;
fn error(status: Status, code: &str, message: &str) -> Response {
    failure(status, json!({"code":code,"message":message}))
}

fn failure(status: Status, detail: Value) -> Response {
    let mut response = (status, Json(json!({"error":detail}))).into_response();
    response.extensions_mut().insert(ErrorBody);
    response
}

fn framework(status: Status) -> Response {
    let (code, message) = match status {
        Status::NOT_FOUND => ("not_found", "接口不存在"),
        Status::METHOD_NOT_ALLOWED => ("method_not_allowed", "请求方法不支持"),
        Status::PAYLOAD_TOO_LARGE => ("body_too_large", "请求体超过大小限制"),
        Status::UNSUPPORTED_MEDIA_TYPE => ("unsupported_media_type", "需要 JSON 请求体"),
        Status::UNPROCESSABLE_ENTITY => ("invalid_fields", "请求字段不正确"),
        s if s.is_server_error() => ("internal_error", "服务内部错误"),
        _ => ("bad_request", "请求格式或参数不正确"),
    };
    error(status, code, message)
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = self.0.connection_code();
        match self.0 {
            TaskError::BackupNotFound | TaskError::BackupMissing => {
                error(Status::NOT_FOUND, "backup_not_found", &self.0.to_string())
            }
            TaskError::BackupBusy => error(Status::CONFLICT, "backup_busy", &self.0.to_string()),
            TaskError::BackupLocked => {
                error(Status::CONFLICT, "backup_locked", &self.0.to_string())
            }
            TaskError::BackupConflict => {
                error(Status::CONFLICT, "backup_conflict", &self.0.to_string())
            }
            TaskError::BackupBefore
            | TaskError::BackupInvalid
            | TaskError::BackupUnavailable
            | TaskError::BackupIo => {
                error(Status::CONFLICT, "backup_unavailable", &self.0.to_string())
            }
            TaskError::ConfirmationRequired(detail) => failure(
                Status::PRECONDITION_REQUIRED,
                json!({"code":"confirmation_required","message":self.0.to_string(),"detail":detail}),
            ),
            TaskError::Referenced { tasks, presets } => failure(
                Status::CONFLICT,
                json!({"code":code,"message":"连接仍被引用","tasks":tasks,"presets":presets}),
            ),
            TaskError::Pending
            | TaskError::ConnectionBusy
            | TaskError::Untested
            | TaskError::ConnectionConflict
            | TaskError::ConnectionExists => error(Status::CONFLICT, code, &self.0.to_string()),
            TaskError::ConnectionMissing => error(Status::NOT_FOUND, code, &self.0.to_string()),
            TaskError::ConnectionInvalid => {
                error(Status::UNPROCESSABLE_ENTITY, code, &self.0.to_string())
            }
            TaskError::Key(_) | TaskError::Cipher => {
                error(Status::SERVICE_UNAVAILABLE, code, &self.0.to_string())
            }
            TaskError::ViewBusy => error(
                Status::SERVICE_UNAVAILABLE,
                "view_busy",
                &self.0.to_string(),
            ),
            TaskError::ViewTimeout => {
                error(Status::GATEWAY_TIMEOUT, "view_timeout", &self.0.to_string())
            }
            TaskError::ViewFailed(_) => {
                error(Status::BAD_GATEWAY, "view_failed", &self.0.to_string())
            }
            TaskError::MetricsUnavailable => error(Status::SERVICE_UNAVAILABLE, code, "指标不可用"),
            TaskError::Unknown => error(Status::NOT_FOUND, "unknown_action", "插件或动作不存在"),
            TaskError::NotFound => error(Status::NOT_FOUND, "task_not_found", "任务不存在"),
            TaskError::Finished => error(Status::CONFLICT, "task_finished", "任务已结束"),
            TaskError::InvalidInput { path, rule }
                if path == "/environment" && rule == "production | test" =>
            {
                failure(
                    Status::UNPROCESSABLE_ENTITY,
                    json!({"code":"invalid_input","message":"连接环境 environment 必填，请选择 production 或 test。旧客户端请升级后重试","path":path,"rule":rule}),
                )
            }
            TaskError::InvalidInput { path, rule } => failure(
                Status::UNPROCESSABLE_ENTITY,
                json!({"code":"invalid_input","message":"输入校验失败","path":path,"rule":rule}),
            ),
            TaskError::ScheduleNotFound => {
                error(Status::NOT_FOUND, "schedule_not_found", &self.0.to_string())
            }
            TaskError::ScheduleConflict => {
                error(Status::CONFLICT, "schedule_conflict", &self.0.to_string())
            }
            TaskError::ScheduleExists => {
                error(Status::CONFLICT, "schedule_exists", &self.0.to_string())
            }
            TaskError::ScheduleBusy => {
                error(Status::CONFLICT, "schedule_busy", &self.0.to_string())
            }
            TaskError::NotSchedulable => error(
                Status::UNPROCESSABLE_ENTITY,
                "not_schedulable",
                &self.0.to_string(),
            ),
            TaskError::InvalidSchedule(_) => error(
                Status::UNPROCESSABLE_ENTITY,
                "invalid_schedule",
                &self.0.to_string(),
            ),
            TaskError::PresetNotFound => {
                error(Status::NOT_FOUND, "preset_not_found", "已存配置不存在")
            }
            TaskError::PresetConflict => error(
                Status::CONFLICT,
                "preset_conflict",
                "配置已被修改，请刷新后重试",
            ),
            TaskError::PresetExists => {
                error(Status::CONFLICT, "preset_exists", "同一动作下已有同名配置")
            }
            TaskError::PresetName => error(
                Status::UNPROCESSABLE_ENTITY,
                "invalid_name",
                "名称须为 1 至 100 个字符，且不含换行等控制字符",
            ),
            TaskError::Closed => error(
                Status::SERVICE_UNAVAILABLE,
                "engine_closed",
                "任务引擎已停止",
            ),
            _ => framework(Status::INTERNAL_SERVER_ERROR),
        }
    }
}
struct ApiError(TaskError);
impl From<TaskError> for ApiError {
    fn from(value: TaskError) -> Self {
        Self(value)
    }
}
type Reply<T> = Result<T, ApiError>;

fn single<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

async fn guard(State(app): State<Shared>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = single(headers, "host").unwrap_or_default();
    if host != format!("127.0.0.1:{}", app.port) && host != format!("localhost:{}", app.port) {
        return error(Status::FORBIDDEN, "invalid_host", "主机名或端口不正确");
    }
    if headers.contains_key(header::ORIGIN)
        && single(headers, "origin") != Some(format!("http://{host}").as_str())
    {
        return error(Status::FORBIDDEN, "invalid_origin", "请求来源不允许");
    }
    if req.uri().path() != "/api/health"
        && !single(headers, "authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .is_some_and(|s| bool::from(s.as_bytes().ct_eq(&app.token)))
    {
        return error(Status::UNAUTHORIZED, "unauthorized", "访问令牌缺失或无效");
    }
    if *app.stop.borrow() {
        return ApiError(TaskError::Closed).into_response();
    }
    let (parts, body) = req.into_parts();
    let Ok(bytes) = to_bytes(body, MAX_BODY).await else {
        return framework(Status::PAYLOAD_TOO_LARGE);
    };
    if *app.stop.borrow() {
        return ApiError(TaskError::Closed).into_response();
    }
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    if !response.status().is_success() && response.extensions().get::<ErrorBody>().is_none() {
        return framework(response.status());
    }
    response
}

async fn plugins(State(app): State<Shared>) -> Json<Value> {
    let plugins: Vec<_> = app
        .host
        .plugins()
        .map(|p| {
            let actions: Vec<_> = p
                .actions
                .iter()
                .map(|a| {
                    let risk = match a.risk {
                        Risk::Safe => "safe",
                        Risk::Caution => "caution",
                        Risk::Dangerous => "dangerous",
                    };
                    let view = match a.result_view {
                        ResultView::Table => "table",
                        ResultView::KeyValue => "keyvalue",
                        ResultView::Chart => "chart",
                        ResultView::Text => "text",
                        ResultView::Topology => "topology",
                    };
                    json!({
                        "id": a.id, "title": a.title, "risk": risk,
                        "result_view": view, "mobile": a.mobile, "implements": a.implements,
                        "connection":a.connection,"preview":a.preview,
                        "input_schema": app.host.input_schema(&p.id, &a.id)
                    })
                })
                .collect();
            json!({"metrics":p.metrics,"views":p.views,"connection":p.connection.as_ref().map(|c|json!({"schema":app.host.connection_schema(&p.id),"test":c.test})),"id":p.id,"name":p.name,"version":p.version.to_string(),"actions":actions})
        })
        .collect();
    Json(json!({"plugins":plugins,"errors":app.errors}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewQuery {
    connection_id: i64,
    #[serde(default = "empty_input")]
    input: Value,
}
fn empty_input() -> Value {
    json!({})
}

async fn query_view(
    State(app): State<Shared>,
    Path((plugin, view)): Path<(String, String)>,
    Json(q): Json<ViewQuery>,
) -> Reply<Response> {
    let mut stop = app.stop.subscribe();
    tokio::select! {
        _=stop.wait_for(|v|*v)=>Err(ApiError(TaskError::Closed)),
        result=app.engine.query_view(&plugin,&view,q.connection_id,q.input)=>Ok(([("cache-control","no-store")],Json(result?)).into_response())
    }
}

#[derive(Deserialize)]
struct Create {
    confirm: Option<Value>,
    plugin: String,
    action: String,
    input: Value,
    connection_id: Option<i64>,
}

async fn create(State(app): State<Shared>, Json(c): Json<Create>) -> Reply<Response> {
    launch(
        &app,
        &c.plugin,
        &c.action,
        c.input,
        c.connection_id,
        c.confirm,
    )
    .await
}

/// 创建任务。直接执行与按已存配置执行共用同一套限制。
async fn launch(
    app: &App,
    plugin: &str,
    action: &str,
    input: Value,
    connection_id: Option<i64>,
    confirm: Option<Value>,
) -> Reply<Response> {
    // 类型不符的确认字段视为缺失，两个入口统一由核心返回具体原因。
    let confirm = confirm.map(|v| Confirmation {
        name: v["name"].as_str().map(str::to_owned),
        preview_task: v["preview_task"].as_i64(),
    });
    let task = app
        .engine
        .create_confirmed(plugin, action, input, connection_id, confirm)
        .await?;
    Ok((Status::CREATED, Json(task)).into_response())
}

async fn presets(State(app): State<Shared>) -> Reply<Response> {
    Ok(Json(json!({"items":app.engine.presets().await?})).into_response())
}

/// 跨机器导入只提交名称、插件、动作和输入，连接编号仅在本机有效。
#[derive(Deserialize)]
struct NewPreset {
    name: String,
    plugin: String,
    action: String,
    input: Value,
    connection_id: Option<i64>,
}

async fn create_preset(State(app): State<Shared>, Json(p): Json<NewPreset>) -> Reply<Response> {
    let preset = app
        .engine
        .create_bound_preset(&p.name, &p.plugin, &p.action, p.input, p.connection_id)
        .await?;
    Ok((Status::CREATED, Json(preset)).into_response())
}

async fn preset(State(app): State<Shared>, Path(id): Path<i64>) -> Reply<impl IntoResponse> {
    Ok(Json(app.engine.preset(id).await?))
}

#[derive(Deserialize)]
struct PresetEdit {
    version: i64,
    name: String,
    input: Value,
    #[serde(default, deserialize_with = "present_connection")]
    connection_id: Option<Option<i64>>,
}

fn present_connection<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<i64>>, D::Error> {
    Option::<i64>::deserialize(d).map(Some)
}

async fn update_preset(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(p): Json<PresetEdit>,
) -> Reply<impl IntoResponse> {
    let preset = app
        .engine
        .patch_preset(id, p.version, &p.name, p.input, p.connection_id)
        .await?;
    Ok(Json(preset))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Version {
    version: i64,
}

async fn delete_preset(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Query(v): Query<Version>,
) -> Reply<Status> {
    app.engine.delete_preset(id, v.version).await?;
    Ok(Status::NO_CONTENT)
}

async fn run_preset(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    body: axum::body::Bytes,
) -> Reply<Response> {
    #[derive(Deserialize)]
    struct Run {
        confirm: Option<Value>,
    }
    // 兼容已有客户端发送的空请求体或 JSON null。
    let confirm = if body.is_empty() {
        None
    } else {
        let Ok(run) = serde_json::from_slice::<Option<Run>>(&body) else {
            return Ok(framework(Status::BAD_REQUEST));
        };
        run.and_then(|r| r.confirm)
    };
    let preset = app.engine.preset(id).await?;
    let summary = preset.summary;
    launch(
        &app,
        &summary.plugin,
        &summary.action,
        preset.input,
        summary.connection_id,
        confirm,
    )
    .await
}

async fn detail(State(app): State<Shared>, Path(id): Path<i64>) -> Reply<impl IntoResponse> {
    Ok(Json(app.engine.get(id).await?))
}

async fn cancel(State(app): State<Shared>, Path(id): Path<i64>) -> Reply<Status> {
    app.engine.cancel(id).await?;
    Ok(Status::ACCEPTED)
}

async fn shutdown(State(app): State<Shared>) -> Status {
    app.stop.send_replace(true);
    Status::ACCEPTED
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    /// 仅用于任务列表。
    connection_id: Option<i64>,
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<u32>,
}
impl Page {
    fn size(&self) -> Option<u32> {
        let limit = self.limit.unwrap_or(50);
        (1..=100).contains(&limit).then_some(limit)
    }
}

fn page<T: Serialize>(mut items: Vec<T>, limit: u32, id: impl Fn(&T) -> i64) -> Value {
    let next = if items.len() > limit as usize {
        items.pop();
        items.last().map(id)
    } else {
        None
    };
    json!({"items":items,"next":next})
}

async fn list(State(app): State<Shared>, Query(p): Query<Page>) -> Reply<Response> {
    let Some(n) = p
        .size()
        .filter(|_| p.after.is_none() && p.before.is_none_or(|v| v > 0))
    else {
        return Ok(framework(Status::BAD_REQUEST));
    };
    let mut result = page(
        app.engine
            .list_for(p.connection_id, p.before, n + 1)
            .await?,
        n,
        |t| t.id,
    );
    let (running, queued) = app.engine.active_counts().await?;
    result["running"] = running.into();
    result["queued"] = queued.into();
    Ok(Json(result).into_response())
}

async fn audit(
    State(app): State<Shared>,
    Query(mut filter): Query<AuditFilter>,
) -> Reply<Response> {
    let n = filter.limit.unwrap_or(50);
    if !(1..=100).contains(&n)
        || filter.before.is_some_and(|id| id <= 0)
        || filter.connection_id.is_some_and(|id| id <= 0)
        || filter.from.zip(filter.to).is_some_and(|(a, b)| a > b)
    {
        return Ok(framework(Status::BAD_REQUEST));
    }
    filter.limit = Some(n + 1);
    Ok(Json(page(app.engine.audit(&filter).await?, n, |a| a.id)).into_response())
}

async fn history(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Query(p): Query<Page>,
) -> Reply<Response> {
    let after = p.after.unwrap_or(0);
    let Some(n) = p.size().filter(|_| p.before.is_none() && after >= 0) else {
        return Ok(framework(Status::BAD_REQUEST));
    };
    app.engine.get(id).await?;
    Ok(
        Json(page(app.engine.events(id, after, n + 1).await?, n, |e| {
            e.id
        }))
        .into_response(),
    )
}

async fn events(State(app): State<Shared>, headers: HeaderMap) -> Reply<Response> {
    let max = app.engine.max_event_id().await?;
    let after = if headers.contains_key("last-event-id") {
        let Some(id) = single(&headers, "last-event-id")
            .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<i64>().ok())
        else {
            return Ok(error(
                Status::BAD_REQUEST,
                "invalid_event_id",
                "事件编号无效",
            ));
        };
        if id > max {
            return Ok(error(
                Status::CONFLICT,
                "event_cursor_ahead",
                "事件编号超前，请从 0 重新订阅",
            ));
        }
        id
    } else {
        max
    };
    let state = (app.engine.subscribe(after), app.closed.clone());
    let stream = futures_util::stream::unfold(state, |(mut sub, mut stop)| async move {
        let item = tokio::select! {
            biased;
            _ = stop.changed() => return None,
            event = sub.next() => event.ok()?,
        };
        let event = Event::default()
            .id(item.id.to_string())
            .event(&item.kind)
            .json_data(item);
        Some((event, (sub, stop)))
    });
    let sse = Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)));
    Ok((
        [
            ("cache-control", "no-cache, no-store"),
            ("x-accel-buffering", "no"),
        ],
        sse,
    )
        .into_response())
}

#[derive(Deserialize)]
struct NewConnection {
    metrics_enabled: Option<bool>,
    environment: Option<String>,
    id: Option<i64>,
    name: String,
    plugin: String,
    config: Value,
    #[serde(default)]
    secrets: SecretPatch,
}
impl NewConnection {
    fn split(self) -> (String, ConnectionInput) {
        (
            self.plugin,
            ConnectionInput {
                metrics_enabled: self.metrics_enabled,
                environment: self.environment,
                name: self.name,
                config: self.config,
                secrets: self.secrets,
            },
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditConnection {
    metrics_enabled: Option<bool>,
    environment: Option<String>,
    version: i64,
    name: String,
    config: Value,
    #[serde(default)]
    secrets: SecretPatch,
}

#[derive(Deserialize)]
struct RangeQuery {
    hours: u16,
}
async fn metrics(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Query(q): Query<RangeQuery>,
) -> Reply<Response> {
    if !matches!(q.hours, 1 | 24 | 168) {
        return Ok(error(
            Status::BAD_REQUEST,
            "invalid_range",
            "请选择 1 小时、24 小时或 7 天",
        ));
    }
    Ok((
        [("cache-control", "no-store")],
        Json(app.engine.metrics(id, q.hours).await?),
    )
        .into_response())
}
async fn connections(State(app): State<Shared>) -> Reply<Json<Value>> {
    Ok(Json(json!({"items":app.engine.connections().await?})))
}
async fn connection(State(app): State<Shared>, Path(id): Path<i64>) -> Reply<impl IntoResponse> {
    Ok(Json(app.engine.connection(id).await?))
}
async fn create_connection(
    State(app): State<Shared>,
    Json(c): Json<NewConnection>,
) -> Reply<impl IntoResponse> {
    let (plugin, input) = c.split();
    Ok((
        Status::CREATED,
        Json(app.engine.create_connection(&plugin, input).await?),
    ))
}
async fn update_connection(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(c): Json<EditConnection>,
) -> Reply<impl IntoResponse> {
    let input = ConnectionInput {
        metrics_enabled: c.metrics_enabled,
        environment: c.environment,
        name: c.name,
        config: c.config,
        secrets: c.secrets,
    };
    Ok(Json(
        app.engine.update_connection(id, c.version, input).await?,
    ))
}
async fn delete_connection(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Query(v): Query<Version>,
) -> Reply<Status> {
    app.engine.delete_connection(id, v.version).await?;
    Ok(Status::NO_CONTENT)
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Side {
    Current,
    Staged,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    r#use: Option<Side>,
}

async fn test_saved(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Query(q): Query<Probe>,
) -> Reply<impl IntoResponse> {
    let task = match q.r#use {
        Some(side) => app.engine.probe(id, matches!(side, Side::Staged)).await?,
        None => app.engine.test_saved(id).await?,
    };
    Ok((Status::CREATED, Json(task)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rotate {
    secrets: custos_protocol::Secrets,
    input: Value,
    confirm: Option<Value>,
}

async fn rotate(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(r): Json<Rotate>,
) -> Reply<impl IntoResponse> {
    let confirm = r.confirm.map(|v| Confirmation {
        name: v["name"].as_str().map(str::to_owned),
        preview_task: v["preview_task"].as_i64(),
    });
    Ok((
        Status::CREATED,
        Json(app.engine.rotate(id, r.secrets, r.input, confirm).await?),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolve {
    r#use: Side,
    version: Option<i64>,
}

async fn resolve(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(r): Json<Resolve>,
) -> Reply<impl IntoResponse> {
    Ok(Json(
        app.engine
            .resolve_rotation(id, matches!(r.r#use, Side::Staged), r.version)
            .await?,
    ))
}
async fn test_unsaved(
    State(app): State<Shared>,
    Json(c): Json<NewConnection>,
) -> Reply<impl IntoResponse> {
    let id = c.id;
    let (plugin, input) = c.split();
    Ok((
        Status::CREATED,
        Json(app.engine.test_draft(&plugin, input, id).await?),
    ))
}
