use super::*;

async fn download(s: &Server, method: &str, extra: &str, status: u16) -> Result<(String, String)> {
    let mut stream = TcpStream::connect(("127.0.0.1", s.port)).await?;
    let req = format!(
        "{method} /api/backups/1/files/0 HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\n{extra}\r\n",
        s.port, s.token
    );
    stream.write_all(req.as_bytes()).await?;
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await?;
    let (headers, body) = raw.split_once("\r\n\r\n").ok_or("invalid response")?;
    assert_eq!(
        headers.split_whitespace().nth(1),
        Some(status.to_string().as_str())
    );
    Ok((headers.to_lowercase(), body.into()))
}
async fn run(s: &Server, mode: &str) -> Result<i64> {
    let v=s.checked("POST","tasks",json!({"plugin":"custos.echo","connection_id":1,"action":"backup","input":{"mode":mode}}),201).await?;
    v["id"].as_i64().ok_or("missing id".into())
}

#[tokio::test]
async fn backup_http() -> Result {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().to_owned();
    tokio::task::spawn_blocking(move || -> Result {
        common::install(&data.join("plugins"), &build_echo()?)?;
        Ok(())
    })
    .await??;
    timeout(Duration::from_secs(90), exercise_backups(tmp.path())).await?
}

async fn exercise_backups(data: &Path) -> Result {
    let mut s = Server::start(data).await?;
    let new = json!({"environment":"test","plugin":"custos.echo","name":"local","config":{"host":"first"},"secrets":{"password":PASSWORD}});
    s.checked("POST", "connections", new, 201).await?;
    list_backups(&s).await?;
    download_ranges(&s).await?;
    let restore = |action: &str| json!({"plugin":"custos.echo","action":action,"connection_id":1,"input":{"backup_id":1}});
    restore_backup(&s, &restore).await?;
    automatic_backups(&s, &restore).await?;
    let tested = async || s.checked("GET", "backups/1", Value::Null, 200).await;
    assert!(tested().await?["tested_at"].is_null());
    let t = s
        .checked("POST", "tasks", restore("test_backup"), 201)
        .await?;
    s.wait_task(t["id"].as_i64().ok_or("id")?, "succeeded")
        .await?;
    assert!(tested().await?["tested_at"].is_i64());
    failed_backups(&s, data).await?;
    let details = s.checked("GET", "backups/1", Value::Null, 200).await?;
    let dir = Path::new(details["directory"].as_str().ok_or("directory")?);
    let path = dir.join("echo.txt");
    #[cfg(unix)]
    damaged_backup(&s, data, &path, &restore).await?;
    missing_backup(&s, &path).await?;
    delete_backup(&s, dir).await?;
    s.checked("POST", "shutdown", json!({}), 202).await?;
    assert!(s.child.wait().await?.success());
    offline_backups(data).await?;
    Ok(())
}

async fn delete_backup(s: &Server, dir: &Path) -> Result {
    let patch = json!({"locked":true,"note":"note","version":1});
    s.checked("PATCH", "backups/1", patch.clone(), 200).await?;
    s.checked("PATCH", "backups/1", patch, 409).await?;
    let name = json!({"name":"local"});
    s.checked("DELETE", "backups/1", name.clone(), 409).await?;
    s.checked(
        "PATCH",
        "backups/1",
        json!({"locked":false,"version":2}),
        200,
    )
    .await?;
    s.checked("DELETE", "connections/1?version=1", Value::Null, 204)
        .await?;
    s.checked("DELETE", "backups/1", json!({"name":"bad"}), 428)
        .await?;
    tokio::fs::write(dir.join("unknown"), "user").await?;
    s.checked("DELETE", "backups/1", name, 204).await?;
    assert_eq!(tokio::fs::read(dir.join("unknown")).await?, b"user");
    for event in ["backup.updated", "backup.deleted"] {
        let audit = s
            .checked("GET", &format!("audit?event={event}"), Value::Null, 200)
            .await?;
        assert_eq!(audit["items"][0]["connection_name"], "local");
    }

    Ok(())
}

#[cfg(unix)]
async fn damaged_backup(
    s: &Server,
    data: &Path,
    path: &Path,
    restore: &impl Fn(&str) -> Value,
) -> Result {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        tokio::fs::metadata(path).await?.permissions().mode() & 0o777,
        0o400
    );
    tokio::fs::hard_link(path, data.join("copy")).await?;
    assert_eq!(
        s.checked("GET", "backups/1", Value::Null, 200).await?["status"],
        "available"
    );
    tokio::fs::remove_file(path).await?;
    tokio::fs::symlink(data.join("token"), path).await?;
    s.checked("GET", "backups/1/files/0", Value::Null, 409)
        .await?;
    tokio::fs::remove_file(path).await?;
    tokio::fs::write(path, b"Custos echo broken").await?;
    let v = s
        .checked("POST", "tasks", restore("restore_preview"), 201)
        .await?;
    s.wait_task(v["id"].as_i64().ok_or("id")?, "failed").await?;
    assert_eq!(
        s.checked("GET", "backups/1", Value::Null, 200).await?["status"],
        "corrupt"
    );
    s.checked("POST", "tasks", restore("restore_preview"), 409)
        .await?;

    Ok(())
}

async fn missing_backup(s: &Server, path: &Path) -> Result {
    tokio::fs::remove_file(path).await?;
    assert_eq!(
        s.checked("GET", "backups/1", Value::Null, 200).await?["status"],
        "missing"
    );

    Ok(())
}

async fn failed_backups(s: &Server, data: &Path) -> Result {
    for mode in [
        "fail",
        "escape",
        "extra",
        "symlink",
        "hardlink",
        "mismatch",
        "disk_full",
    ] {
        let id = run(s, mode).await?;
        let t = s.wait_task(id, "failed").await?;
        if mode == "disk_full" {
            assert!(
                t["error_message"]
                    .as_str()
                    .is_some_and(|v| v.contains("空间"))
            )
        }
    }
    let id = run(s, "wait").await?;
    loop {
        let history = s
            .checked("GET", &format!("tasks/{id}/events"), Value::Null, 200)
            .await?;
        if history.to_string().contains("Waiting") {
            break;
        }
        tokio::task::yield_now().await;
    }
    s.checked("POST", &format!("tasks/{id}/cancel"), Value::Null, 202)
        .await?;
    s.wait_task(id, "cancelled").await?;
    let mut entries = tokio::fs::read_dir(data.join("backups")).await?;
    while let Some(item) = entries.next_entry().await? {
        assert!(!item.file_name().to_string_lossy().starts_with(".partial-"))
    }

    Ok(())
}

async fn automatic_backups(s: &Server, restore: &impl Fn(&str) -> Value) -> Result {
    let start = async |before: &str, status: u16| -> Result<Value> {
        let mut request = restore("restore_preview");
        request["input"]["before"] = json!(before);
        let preview = s.checked("POST", "tasks", request.clone(), 201).await?;
        let id = preview["id"].as_i64().ok_or("preview")?;
        s.wait_task(id, "succeeded").await?;
        request["action"] = json!("restore");
        request["confirm"] = json!({"name":"local","preview_task":id});
        s.checked("POST", "tasks", request, status).await
    };
    let t = start("success", 201).await?;
    let before = t["backup_before"].as_i64().ok_or("backup_before")?;
    let t = s
        .wait_task(t["id"].as_i64().ok_or("id")?, "succeeded")
        .await?;
    assert_eq!(t["result"]["before"], json!([before, true]));
    let saved = s
        .checked("GET", &format!("backups/{before}"), Value::Null, 200)
        .await?;
    assert_eq!(saved["source"], "before_change");
    let t = start("fail", 201).await?;
    s.wait_task(t["backup_before"].as_i64().ok_or("before")?, "failed")
        .await?;
    let t = s.wait_task(t["id"].as_i64().ok_or("id")?, "failed").await?;
    assert_eq!(t["error_code"], "backup_before_failed");
    let t = start("skip", 201).await?;
    assert!(t.get("backup_before").is_none());
    let t = s
        .wait_task(t["id"].as_i64().ok_or("id")?, "succeeded")
        .await?;
    assert!(t["result"]["before"].is_null());
    start("invalid", 409).await?;
    start("unknown", 409).await?;
    for (event, count) in [("backup.before", 2), ("backup.skipped", 1)] {
        let audit = s
            .checked("GET", &format!("audit?event={event}"), Value::Null, 200)
            .await?;
        assert_eq!(audit["items"].as_array().map(Vec::len), Some(count));
    }

    Ok(())
}

async fn restore_backup(s: &Server, restore: &impl Fn(&str) -> Value) -> Result {
    let preview = s
        .checked("POST", "tasks", restore("restore_preview"), 201)
        .await?;
    s.wait_task(preview["id"].as_i64().ok_or("preview")?, "succeeded")
        .await?;
    let mut apply = restore("restore");
    apply["confirm"] = json!({"name":"local","preview_task":preview["id"]});
    let task = s.checked("POST", "tasks", apply, 201).await?;
    s.wait_task(task["id"].as_i64().ok_or("restore")?, "succeeded")
        .await?;

    Ok(())
}

async fn download_ranges(s: &Server) -> Result {
    let (h, body) = download(s, "HEAD", "", 200).await?;
    assert!(
        body.is_empty()
            && h.contains("content-length: 18")
            && h.contains("attachment")
            && h.contains("nosniff")
    );
    let tag = h
        .lines()
        .find_map(|l| l.strip_prefix("etag: "))
        .ok_or("etag")?;
    let (headers, part) = download(
        s,
        "GET",
        &format!("Range: bytes=7-10\r\nIf-Range: {tag}\r\n"),
        206,
    )
    .await?;
    assert_eq!(part, "echo");
    assert!(headers.contains("content-range: bytes 7-10/18"));
    assert_eq!(
        download(s, "GET", "Range: bytes=-6\r\n", 206).await?.1,
        "backup"
    );
    assert_eq!(
        download(s, "GET", "Range: bytes=1-\r\nIf-Range: \"old\"\r\n", 200)
            .await?
            .1,
        "Custos echo backup"
    );
    for bad in ["18-", "2-1", "0-1,4-5", "-0"] {
        assert!(
            download(s, "GET", &format!("Range: bytes={bad}\r\n"), 416)
                .await?
                .0
                .contains("content-range: bytes */18")
        );
    }
    for (n, status) in [
        ("1", 404),
        ("%2e%2e%2ftoken", 400),
        ("-1", 400),
        ("0/../../token", 404),
    ] {
        s.checked("GET", &format!("backups/1/files/{n}"), Value::Null, status)
            .await?;
    }

    Ok(())
}

async fn list_backups(s: &Server) -> Result {
    let a = run(s, "success").await?;
    let b = run(s, "success").await?;
    for id in [a, b] {
        let t = s.wait_task(id, "succeeded").await?;
        assert_eq!(t["result"]["backup_id"], id);
        assert!(!t.to_string().contains(".partial-"));
    }
    let list = s
        .checked(
            "GET",
            "backups?connection_id=1&status=available&limit=1",
            Value::Null,
            200,
        )
        .await?;
    assert_eq!(list["next"], 2);
    assert!(list["items"][0].get("directory").is_none());
    let older = s
        .checked("GET", "backups?before=2", Value::Null, 200)
        .await?;
    assert_eq!(older["items"][0]["id"], 1);
    for bad in ["limit=0", "status=lost", "before=0", "connection_id=-1"] {
        s.checked("GET", &format!("backups?{bad}"), Value::Null, 400)
            .await?;
    }
    let t = s
        .checked("POST", "backups/1/verify", Value::Null, 201)
        .await?;
    let t = s
        .wait_task(t["id"].as_i64().ok_or("id")?, "succeeded")
        .await?;
    assert_eq!(t["result"], json!({"backup_id":1,"verified":true}));
    for hours in ["1", "24", "168"] {
        let url = format!("connections/1/metrics?hours={hours}");
        let history = s.checked("GET", &url, Value::Null, 200).await?;
        assert_eq!(history["series"], json!([]));
    }
    s.checked("GET", "connections/1/metrics?hours=2", Value::Null, 400)
        .await?;

    Ok(())
}

async fn offline_backups(data: &Path) -> Result {
    let old = data.join("backups");
    let offline = data.join("offline");
    tokio::fs::rename(&old, &offline).await?;
    let child = daemon(data)
        .arg("--backup-dir")
        .arg(data.join("new"))
        .spawn()?;
    let mut s = Server::wait_ready(data, child).await?;
    assert_eq!(
        s.checked("GET", "backups/2", Value::Null, 200).await?["status"],
        "unavailable"
    );
    s.checked("DELETE", "backups/2", json!({"name":"local"}), 409)
        .await?;
    tokio::fs::rename(offline, old).await?;
    assert_eq!(
        s.checked("GET", "backups/2", Value::Null, 200).await?["status"],
        "available"
    );
    s.checked("POST", "shutdown", json!({}), 202).await?;
    assert!(s.child.wait().await?.success());

    Ok(())
}
