use super::*;
use custos_platform::KeyError;
use futures_util::StreamExt;
use tokio::io::AsyncReadExt;

type Test = std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>;

#[tokio::test]
async fn engine_errors_map_to_status_and_code() -> Test {
    for (error, status, code) in [
        (TaskError::BackupBusy, 409, "backup_busy"),
        (TaskError::BackupMissing, 404, "backup_not_found"),
        (TaskError::ScheduleBusy, 409, "schedule_busy"),
        (TaskError::ViewBusy, 503, "view_busy"),
        (TaskError::ViewTimeout, 504, "view_timeout"),
        (TaskError::MetricsUnavailable, 503, "metrics_unavailable"),
        (TaskError::Closed, 503, "engine_closed"),
        (
            TaskError::Key(KeyError::Unavailable),
            503,
            "keychain_unavailable",
        ),
        (TaskError::Key(KeyError::File), 503, "key_file_unavailable"),
        (TaskError::Storage, 500, "internal_error"),
    ] {
        let response = ApiError(error).into_response();
        assert_eq!(response.status(), status);
        let body: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
        assert_eq!(body["error"]["code"], code);
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty())
        );
    }
    Ok(())
}

#[test]
fn only_absolute_roots_are_concealed() {
    let root = std::env::temp_dir().join("plugins");
    let reason = format!("{}/a: missing", root.display());
    assert_eq!(conceal(&root, &reason), "./a: missing");
    assert_eq!(conceal("a".as_ref(), "a/b: bad"), "a/b: bad");
}

#[test]
fn download_name_is_encoded() {
    let header = backups::attachment("files/备份 1.sql");
    assert!(header.ends_with("''%E5%A4%87%E4%BB%BD%201.sql"));
    assert!(header.is_ascii());
}

#[tokio::test]
async fn truncated_file_fails_the_download() -> Test {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a");
    tokio::fs::write(&path, "abc").await?;
    let read = async |size| -> std::io::Result<Vec<_>> {
        let file = tokio::fs::File::open(&path).await?.take(size);
        Ok(backups::chunks(file, ()).collect().await)
    };
    let whole = read(3).await?;
    assert_eq!(whole.len(), 1);
    assert!(whole[0].as_ref().is_ok_and(|b| b == b"abc"));
    let truncated = read(4).await?;
    assert_eq!(truncated.len(), 2);
    let error = truncated[1].as_ref().err().map(std::io::Error::kind);
    assert_eq!(error, Some(std::io::ErrorKind::UnexpectedEof));
    Ok(())
}
