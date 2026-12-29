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
    tasks::{TaskEngine, TaskError},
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
        .route("/api/plugins", get(plugins))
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
        match self.0 {
            TaskError::Unknown => error(Status::NOT_FOUND, "unknown_action", "插件或动作不存在"),
            TaskError::NotFound => error(Status::NOT_FOUND, "task_not_found", "任务不存在"),
            TaskError::Finished => error(Status::CONFLICT, "task_finished", "任务已结束"),
            TaskError::InvalidInput { path, rule } => failure(
                Status::UNPROCESSABLE_ENTITY,
                json!({"code":"invalid_input","message":"输入校验失败","path":path,"rule":rule}),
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
                        "input_schema": app.host.input_schema(&p.id, &a.id)
                    })
                })
                .collect();
            json!({"id":p.id,"name":p.name,"version":p.version.to_string(),"actions":actions})
        })
        .collect();
    Json(json!({"plugins":plugins,"errors":app.errors}))
}

#[derive(Deserialize)]
struct Create {
    plugin: String,
    action: String,
    input: Value,
}

async fn create(State(app): State<Shared>, Json(c): Json<Create>) -> Reply<Response> {
    launch(&app, &c.plugin, &c.action, c.input).await
}

/// 创建任务。直接执行与按已存配置执行共用同一套限制。
async fn launch(app: &App, plugin: &str, action: &str, input: Value) -> Reply<Response> {
    if app
        .host
        .plugins()
        .find(|p| p.id == plugin)
        .and_then(|p| p.actions.iter().find(|a| a.id == action))
        .is_some_and(|a| a.risk == Risk::Dangerous)
    {
        return Ok(error(
            Status::FORBIDDEN,
            "dangerous_action",
            "暂不允许执行危险动作",
        ));
    }
    let task = app.engine.create(plugin, action, input).await?;
    Ok((Status::CREATED, Json(task)).into_response())
}

async fn presets(State(app): State<Shared>) -> Reply<Response> {
    Ok(Json(json!({"items":app.engine.presets().await?})).into_response())
}

/// 忽略多余字段，因此可以直接提交 `GET /api/presets/{id}` 的内容来导入。
#[derive(Deserialize)]
struct NewPreset {
    name: String,
    plugin: String,
    action: String,
    input: Value,
}

async fn create_preset(State(app): State<Shared>, Json(p): Json<NewPreset>) -> Reply<Response> {
    let preset = app
        .engine
        .create_preset(&p.name, &p.plugin, &p.action, p.input)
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
}

async fn update_preset(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(p): Json<PresetEdit>,
) -> Reply<impl IntoResponse> {
    let preset = app
        .engine
        .update_preset(id, p.version, &p.name, p.input)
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

async fn run_preset(State(app): State<Shared>, Path(id): Path<i64>) -> Reply<Response> {
    let preset = app.engine.preset(id).await?;
    let summary = preset.summary;
    launch(&app, &summary.plugin, &summary.action, preset.input).await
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

fn page<T: Serialize>(mut items: Vec<T>, limit: u32, id: impl Fn(&T) -> i64) -> Response {
    let next = if items.len() > limit as usize {
        items.pop();
        items.last().map(id)
    } else {
        None
    };
    Json(json!({"items":items,"next":next})).into_response()
}

async fn list(State(app): State<Shared>, Query(p): Query<Page>) -> Reply<Response> {
    let Some(n) = p
        .size()
        .filter(|_| p.after.is_none() && p.before.is_none_or(|v| v > 0))
    else {
        return Ok(framework(Status::BAD_REQUEST));
    };
    Ok(page(app.engine.list(p.before, n + 1).await?, n, |t| t.id))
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
    Ok(page(app.engine.events(id, after, n + 1).await?, n, |e| {
        e.id
    }))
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
