use super::*;
use custos_core::tasks::ScheduleInput;

#[derive(Deserialize)]
pub(super) struct New {
    plugin: String,
    action: String,
    #[serde(flatten)]
    values: Value,
}

fn values(v: Value) -> Result<ScheduleInput, Response> {
    serde_json::from_value(v).map_err(|_| framework(Status::UNPROCESSABLE_ENTITY))
}

pub(super) async fn list(State(app): State<Shared>) -> Reply<impl IntoResponse> {
    Ok(Json(json!({"items":app.engine.schedules().await?})))
}

pub(super) async fn create(State(app): State<Shared>, Json(n): Json<New>) -> Reply<Response> {
    let v = match values(n.values) {
        Ok(v) => v,
        Err(r) => return Ok(r),
    };
    let s = app.engine.create_schedule(&n.plugin, &n.action, v).await?;
    Ok((Status::CREATED, Json(s)).into_response())
}

pub(super) async fn detail(
    State(app): State<Shared>,
    Path(id): Path<i64>,
) -> Reply<impl IntoResponse> {
    Ok(Json(app.engine.schedule(id).await?))
}

#[derive(Deserialize)]
pub(super) struct Edit {
    version: i64,
    #[serde(flatten)]
    values: Value,
}

pub(super) async fn update(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(e): Json<Edit>,
) -> Reply<Response> {
    let v = match values(e.values) {
        Ok(v) => v,
        Err(r) => return Ok(r),
    };
    let s = app.engine.update_schedule(id, e.version, v).await?;
    Ok(Json(s).into_response())
}

pub(super) async fn delete(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Query(v): Query<Version>,
) -> Reply<Status> {
    app.engine.delete_schedule(id, v.version).await?;
    Ok(Status::NO_CONTENT)
}

pub(super) async fn run(
    State(app): State<Shared>,
    Path(id): Path<i64>,
) -> Reply<impl IntoResponse> {
    Ok((Status::CREATED, Json(app.engine.run_schedule(id).await?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Runs {
    before: Option<i64>,
    limit: Option<u32>,
}

pub(super) async fn runs(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Query(q): Query<Runs>,
) -> Reply<Response> {
    let n = q.limit.unwrap_or(50);
    if !(1..=100).contains(&n) || q.before.is_some_and(|id| id <= 0) {
        return Ok(framework(Status::BAD_REQUEST));
    }
    let items = app.engine.schedule_runs(id, q.before, n + 1).await?;
    Ok(Json(page(items, n, |r| r.id)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    cron: String,
    zone: Option<String>,
}

pub(super) async fn preview(
    State(app): State<Shared>,
    Json(r): Json<Rule>,
) -> Reply<impl IntoResponse> {
    Ok(Json(app.engine.preview_schedule(&r.cron, r.zone, None)?))
}
