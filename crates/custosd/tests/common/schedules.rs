use super::*;

#[tokio::test]
async fn schedule_http() -> Result {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().to_owned();
    tokio::task::spawn_blocking(move || -> Result {
        common::install(&data.join("plugins"), &build_echo()?)?;
        Ok(())
    })
    .await??;
    timeout(Duration::from_secs(90), exercise_schedules(tmp.path())).await?
}

async fn exercise_schedules(data: &Path) -> Result {
    let mut s = Server::start(data).await?;
    let new = json!({"environment":"test","plugin":"custos.echo","name":"local","config":{"host":"first"},"secrets":{"password":PASSWORD}});
    s.checked("POST", "connections", new, 201).await?;
    preview_schedule(&s).await?;
    let mut plan = json!({"plugin":"custos.echo","action":"backup","name":"夜间备份","connection_id":1,
        "input":{},"cron":"0 2 * * *","enabled":true,"catch_up":true,"keep_count":2});
    for (field, value, status) in [
        ("action", json!("restore"), 422),
        ("cron", json!("x"), 422),
        ("connection_id", json!(9), 404),
        ("extra", json!(1), 422),
    ] {
        let mut wrong = plan.clone();
        wrong[field] = value;
        s.checked("POST", "schedules", wrong, status).await?;
    }
    let made = s.checked("POST", "schedules", plan.clone(), 201).await?;
    assert!(made["next_at"].is_i64() && made["problem"].is_null());
    s.checked("POST", "schedules", plan.clone(), 409).await?;
    let (ids, manual) = schedule_runs(&s).await?;
    check_retention(&s, &ids, manual, data).await?;
    plan["version"] = made["version"].clone();
    plan["input"] = json!({"mode":"fail"});
    plan["keep_count"] = json!(1);
    for key in ["plugin", "action"] {
        plan.as_object_mut().ok_or("plan")?.remove(key);
    }
    let edited = s.checked("PUT", "schedules/1", plan.clone(), 200).await?;
    s.checked("PUT", "schedules/1", plan, 409).await?;
    s.checked("PUT", "schedules/1", json!({"version":1}), 422)
        .await?;
    let all = s.checked("GET", "schedules", Value::Null, 200).await?;
    assert_eq!(all["items"][0]["name"], "夜间备份");
    s.checked("GET", "schedules/1/runs?limit=0", Value::Null, 400)
        .await?;
    let t = s
        .checked("POST", "schedules/1/run", Value::Null, 201)
        .await?;
    s.wait_task(t["id"].as_i64().ok_or("id")?, "failed").await?;
    let list = s.checked("GET", "backups", Value::Null, 200).await?;
    assert_eq!(list["items"].as_array().map(Vec::len), Some(4));
    failed_schedule(&s).await?;
    delete_schedule(&s, edited).await?;
    s.checked("POST", "shutdown", json!({}), 202).await?;
    assert!(s.child.wait().await?.success());
    Ok(())
}

async fn failed_schedule(s: &Server) -> Result {
    let now = s.checked("GET", "schedules/1", Value::Null, 200).await?;
    assert_eq!(now["failures"], 1);
    assert_eq!(now["last_run"]["state"], "failed");
    let runs = s
        .checked("GET", "schedules/1/runs?limit=2", Value::Null, 200)
        .await?;
    assert_eq!(runs["items"].as_array().map(Vec::len), Some(2));
    assert!(runs["next"].is_i64());
    Ok(())
}

async fn delete_schedule(s: &Server, edited: Value) -> Result {
    s.checked("DELETE", "connections/1?version=1", Value::Null, 204)
        .await?;
    let now = s.checked("GET", "schedules/1", Value::Null, 200).await?;
    assert_eq!(now["problem"]["code"], "connection_missing");
    assert_eq!(now["connection_name"], "local");
    assert!(now["next_at"].is_null());
    s.checked("POST", "schedules/1/run", Value::Null, 404)
        .await?;
    let version = edited["version"].as_i64().ok_or("version")?;
    s.checked(
        "DELETE",
        &format!("schedules/1?version={version}"),
        Value::Null,
        204,
    )
    .await?;
    s.checked("GET", "schedules/1", Value::Null, 404).await?;
    s.checked("GET", "schedules/1/runs", Value::Null, 200)
        .await?;

    Ok(())
}

async fn check_retention(s: &Server, ids: &[i64], manual: i64, data: &Path) -> Result {
    let mut expected = vec![ids[3], ids[2], ids[0], manual];
    expected.sort_by_key(|n| -n);
    loop {
        let list = s.checked("GET", "backups", Value::Null, 200).await?;
        let found: Vec<_> = list["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|b| b["id"].as_i64())
            .collect();
        if found == expected {
            break;
        }
        assert!(found.contains(&ids[1]), "{found:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut dirs = 0;
    let mut entries = tokio::fs::read_dir(data.join("backups")).await?;
    while let Some(e) = entries.next_entry().await? {
        dirs += usize::from(e.file_name().to_string_lossy().starts_with("backup-"));
    }
    assert_eq!(dirs, 4);
    let audit = s
        .checked("GET", "audit?event=backup.expired", Value::Null, 200)
        .await?;
    assert_eq!(audit["items"].as_array().map(Vec::len), Some(1));
    assert_eq!(audit["items"][0]["source"], "schedule");

    Ok(())
}

async fn schedule_runs(s: &Server) -> Result<(Vec<i64>, i64)> {
    let manual = s
        .checked(
            "POST",
            "tasks",
            json!({"plugin":"custos.echo","action":"backup","connection_id":1,"input":{}}),
            201,
        )
        .await?;
    let manual = manual["id"].as_i64().ok_or("id")?;
    s.wait_task(manual, "succeeded").await?;
    let mut ids = vec![];
    for n in 0..4 {
        let t = s
            .checked("POST", "schedules/1/run", Value::Null, 201)
            .await?;
        assert_eq!(t["schedule_id"], 1);
        let id = t["id"].as_i64().ok_or("id")?;
        s.wait_task(id, "succeeded").await?;
        ids.push(id);
        if n == 0 {
            let b = s
                .checked("GET", &format!("backups/{id}"), Value::Null, 200)
                .await?;
            s.checked(
                "PATCH",
                &format!("backups/{id}"),
                json!({"version":b["version"],"locked":true}),
                200,
            )
            .await?;
            assert_eq!(b["source"], "schedule");
            assert_eq!(b["schedule_name"], "夜间备份");
        }
    }

    Ok((ids, manual))
}

async fn preview_schedule(s: &Server) -> Result {
    let p = s
        .checked(
            "POST",
            "schedules/preview",
            json!({"cron":"0 2 * * *","zone":"Asia/Shanghai"}),
            200,
        )
        .await?;
    assert_eq!(p["description"], "每天 02:00");
    assert_eq!(p["next"].as_array().map(Vec::len), Some(5));
    let p = s
        .checked(
            "POST",
            "schedules/preview",
            json!({"cron":"*/5 * * * *"}),
            200,
        )
        .await?;
    assert!(p["zone"].as_str().is_some_and(|z| !z.is_empty()));
    let bad = s
        .checked(
            "POST",
            "schedules/preview",
            json!({"cron":"61 * * * *"}),
            422,
        )
        .await?;
    assert!(
        bad["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("分须在"))
    );

    Ok(())
}
