use super::*;
use axum::http::Method;
use custos_core::tasks::BackupPatch;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Filter {
    connection_id: Option<i64>,
    status: Option<String>,
    before: Option<i64>,
    limit: Option<u32>,
}
pub(super) async fn list(State(app): State<Shared>, Query(q): Query<Filter>) -> Reply<Response> {
    let n = q.limit.unwrap_or(50);
    if !(1..=100).contains(&n)
        || q.connection_id.is_some_and(|id| id <= 0)
        || q.before.is_some_and(|id| id <= 0)
        || q.status.as_deref().is_some_and(|s| {
            !matches!(
                s,
                "available" | "missing" | "corrupt" | "unavailable" | "deleting"
            )
        })
    {
        return Ok(framework(Status::BAD_REQUEST));
    }
    let items = app
        .engine
        .backups(q.connection_id, q.status, q.before, n + 1)
        .await?;
    Ok(Json(page(items, n, |b| b.id)).into_response())
}
pub(super) async fn detail(
    State(app): State<Shared>,
    Path(id): Path<i64>,
) -> Reply<impl IntoResponse> {
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(app.engine.backup(id).await?),
    ))
}
pub(super) async fn patch(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(p): Json<BackupPatch>,
) -> Reply<impl IntoResponse> {
    Ok(Json(app.engine.patch_backup(id, p).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirm {
    name: String,
}
pub(super) async fn delete(
    State(app): State<Shared>,
    Path(id): Path<i64>,
    Json(c): Json<Confirm>,
) -> Reply<Status> {
    app.engine.delete_backup(id, c.name).await?;
    Ok(Status::NO_CONTENT)
}
pub(super) async fn verify(
    State(app): State<Shared>,
    Path(id): Path<i64>,
) -> Reply<impl IntoResponse> {
    Ok((Status::CREATED, Json(app.engine.verify_backup(id).await?)))
}

// 内部统一为左闭右开区间，避免空文件和最大整数的溢出。
fn range(header: &str, size: u64) -> Option<(u64, u64)> {
    fn number(s: &str) -> Option<u64> {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }
    let (a, b) = header.strip_prefix("bytes=")?.split_once('-')?;
    let (start, end) = if a.is_empty() {
        (size.saturating_sub(number(b)?), size)
    } else {
        (
            number(a)?,
            if b.is_empty() {
                size
            } else {
                number(b)?.saturating_add(1).min(size)
            },
        )
    };
    (start < end).then_some((start, end))
}
fn attachment(path: &str) -> String {
    let mut name = String::from("attachment; filename=\"backup.bin\"; filename*=UTF-8''");
    for b in path.rsplit('/').next().unwrap_or_default().bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
            name.push(b as char)
        } else {
            name.push_str(&format!("%{b:02X}"))
        }
    }
    name
}

pub(super) async fn download(
    State(app): State<Shared>,
    Path((id, n)): Path<(i64, usize)>,
    method: Method,
    headers: HeaderMap,
) -> Reply<Response> {
    let download = app.engine.download(id, n).await?;
    let a = download.metadata;
    let tag = format!("\"{}\"", a.sha256);
    let partial = headers.contains_key(header::RANGE)
        && (!headers.contains_key(header::IF_RANGE) || single(&headers, "if-range") == Some(&tag));
    let mut response = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, tag)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_DISPOSITION, attachment(&a.path));
    let (start, end) = if partial {
        let Some((start, end)) = single(&headers, "range").and_then(|s| range(s, a.size)) else {
            let mut r = error(
                Status::RANGE_NOT_SATISFIABLE,
                "invalid_range",
                "无效的文件范围",
            );
            r.headers_mut().insert(
                header::CONTENT_RANGE,
                format!("bytes */{}", a.size)
                    .parse()
                    .map_err(|_| TaskError::BackupIo)?,
            );
            return Ok(r);
        };
        response = response.status(Status::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{}", end - 1, a.size),
        );
        (start, end)
    } else {
        (0, a.size)
    };
    let body = if method == Method::HEAD || start == end {
        Body::empty()
    } else {
        let mut f = tokio::fs::File::from_std(download.file);
        f.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(TaskError::from)?;
        // 客户端断开时直接释放文件和使用权，不启动后台发送任务。
        let state = (f.take(end - start), download.lease);
        Body::from_stream(futures_util::stream::try_unfold(
            state,
            |(mut f, lease)| async move {
                if f.limit() == 0 {
                    return Ok::<_, std::io::Error>(None);
                }
                let mut buf = vec![0; 65536];
                let n = f.read(&mut buf).await?;
                if n == 0 {
                    return Err(std::io::ErrorKind::UnexpectedEof.into());
                }
                buf.truncate(n);
                Ok(Some((buf, (f, lease))))
            },
        ))
    };
    Ok(response
        .header(header::CONTENT_LENGTH, end - start)
        .body(body)
        .map_err(|_| TaskError::BackupIo)?)
}
