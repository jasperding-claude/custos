use super::*;
use crate::tests::signal;

#[test]
fn partial_preview() {
    assert_eq!(
        verification_id(|_| Err(ring::error::Unspecified))
            .unwrap_err()
            .reason,
        "internal"
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.sql");
    let stop = false.into();
    fs::write(&path, b"\x1f\x8bwrong").unwrap();
    assert_eq!(
        inspect(&path, &stop, std::time::Instant::now)
            .err()
            .unwrap()
            .reason,
        "damaged"
    );
    fs::write(
        &path,
        format!("DROP DATABASE sample;\n{}", " ".repeat(600000)),
    )
    .unwrap();
    let start = std::time::Instant::now();
    let ticks = std::cell::Cell::new(start);
    let (file, contents) = inspect(&path, &stop, || {
        ticks.replace(start + INSPECT + Duration::from_secs(1))
    })
    .unwrap();
    assert!(!contents.complete);
    let states = [(
        "sample".into(),
        State {
            exists: true,
            ..Default::default()
        },
    )]
    .into();
    let mut i = Import {
        file,
        path,
        contents,
        database: None,
        states,
    };
    let out = import_details(&i, &json!({})).to_string();
    assert!(out.contains("只检查了前") && out.contains("没有内容"));
    (i.file, i.contents) = inspect(&i.path, &stop, std::time::Instant::now).unwrap();
    assert!(
        import_details(&i, &json!({}))
            .to_string()
            .contains("删除整个数据库 sample")
    );
}

pub(crate) async fn cases(port: u16) {
    let ctx = Context::new(port);
    assert_eq!(Source::new(&ctx).err().unwrap().reason, "invalid_input");
    assert_eq!(
        open(ctx.data_dir().join("absent"))
            .await
            .unwrap_err()
            .reason,
        "read_failed"
    );
    let mut db = ctx.db().await;
    assert!(
        State::read(&mut db, &BTreeSet::new())
            .await
            .unwrap()
            .is_empty()
    );
    records(&ctx, &mut db).await;
    let mut changed = ctx.clone();
    changed.replace("SELECT schema_name FROM", "SELECT 'SAMPLE'");
    changed.replace("SHOW GRANTS", "SELECT 'GRANT USAGE ON *.* TO u'");
    changed.replace("SELECT CURRENT_ROLE", "SELECT 'NONE'");
    let mut limited = changed.db().await;
    let states = State::read(&mut limited, &["sample".into()].into())
        .await
        .unwrap();
    assert!(states["sample"].exists);
    let mut value = json!({});
    before(&mut value, &json!({}), &states);
    assert_eq!(value["backup_before"]["action"], "backup");
    assert!(
        privileges(&mut limited, &[("sample".into(), true)])
            .await
            .unwrap_err()
            .message
            .contains("CREATE")
    );
    drop(changed);
    drop(db);
    drop(limited);
    let mut ctx = Context::new(port);
    if let Ok(dir) = std::env::var("CUSTOS_TEST_MYSQL_TOOLS") {
        ctx.config()["tools_dir"] = json!(dir);
    }
    let mut db = ctx.db().await;
    if tools::select(&ctx, &db)
        .await
        .and_then(|t| t.client())
        .is_err()
    {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr(),
            "SKIPPED MySQL preview cases: client tools missing"
        );
        return;
    }
    tools::clean(&ctx).await;
    let path = ctx.data_dir().join("sample.sql");
    tokio::fs::write(&path, "SELECT 1;\n").await.unwrap();
    let result = import(&ctx, &json!({"path":path})).await.unwrap();
    assert!(result.to_string().contains("未识别到"));
    ctx.artifacts.push(custos_protocol::Artifact{path:path.to_string_lossy().into_owned(),size:10,sha256:String::new(),summary:json!({"kind":"export","databases":[{"name":"sample","tables":[{"name":"t"}]},{"name":"mysql"}],"server_version":"99.1.0"})});
    previews(&mut ctx, &mut db).await;
    trials(&mut ctx, &mut db).await;
}

async fn records(ctx: &Context, db: &mut Db) {
    let active = Active::new("busy");
    let busy = Record::new(ctx, "busy", 1).await.unwrap();
    assert_eq!(
        Record::new(ctx, "busy", 1).await.err().unwrap().reason,
        "internal"
    );
    let dir = Record::directory(ctx);
    let junk = dir.join("junk.json");
    let remote = dir.join("remote.json");
    tokio::fs::write(&junk, "{").await.unwrap();
    tokio::fs::write(&remote, "{}").await.unwrap();
    Record::leftovers(ctx, db).await.unwrap();
    assert!(busy.path.exists() && remote.exists() && !junk.exists());
    drop(active);
    let record = Record {
        path: remote.clone(),
        names: vec!["sample".into()],
    };
    assert_eq!(record.remove(db).await.unwrap_err().reason, "internal");
    assert!(remote.exists());
    assert_eq!(
        db.one("SELECT COUNT(*) FROM sample.t")
            .await
            .unwrap()
            .as_deref(),
        Some("1")
    );
}

async fn previews(ctx: &mut Context, db: &mut Db) {
    let input = json!({});
    for (key, val, word) in [
        ("content", json!("data"), "将写入"),
        ("content", json!("all"), "将被覆盖"),
        ("tables_omitted", json!(true), "数量过多"),
    ] {
        ctx.artifacts[0].summary[key] = val;
        let out = preview(ctx, db, &input).await.unwrap().to_string();
        assert!(out.contains(word) && out.contains("系统库") && out.contains("高于目标"));
    }
    ctx.artifacts[0].summary = json!({"kind":"export","databases":[{"name":"sample","tables":[{"name":"absent","rows":1}]}],"definers":["x@y"]});
    let out = preview(ctx, db, &input).await.unwrap().to_string();
    assert!(out.contains("将新建") && out.contains("其余内容"));
    let source = Source::new(ctx).unwrap();
    for n in [1142, 1064] {
        let mut copy = ctx.clone();
        copy.replace("FROM mysql.user", signal(n));
        let result = definers(&mut copy.db().await, &source).await;
        if n == 1142 {
            assert!(result.unwrap().unwrap().contains("无权"));
        } else {
            assert_eq!(result.unwrap_err().reason, "server_error");
        }
    }
    let out = restore(ctx, &json!({"skip_backup":true})).await.unwrap();
    assert!(out.to_string().contains("没有找到表"));
    let mut fail = ctx.clone();
    fail.replace("INSTR(", signal(1064));
    let out = restore(&fail, &json!({"database":"fresh"})).await.unwrap();
    assert!(out.to_string().contains("未能核对结果"));
    assert!(
        preview(ctx, db, &json!({"database":"fresh"}))
            .await
            .unwrap()
            .to_string()
            .contains("没有内容")
    );
}

async fn trials(ctx: &mut Context, db: &mut Db) {
    let mut denied = ctx.clone();
    denied.replace("SELECT COUNT(*) FROM `custos_verify_", signal(1142));
    assert_eq!(
        verify(&denied).await.unwrap_err().reason,
        "permission_denied"
    );
    assert!(verify(ctx).await.unwrap_err().message.contains("无法读取"));
    let check = "SHOW DATABASES LIKE 'custos\\_verify\\_%'";
    assert!(db.rows(check, (), QUERY).await.unwrap().is_empty());
    ctx.artifacts[0].summary = json!({"kind":"export","databases":[{"name":"sample"}],"tables_omitted":true,"server_version":"99.0.1"});
    let mut stuck = ctx.clone();
    stuck.replace("DROP DATABASE IF EXISTS", signal(1142));
    let out = verify(&stuck).await.unwrap().to_string();
    assert!(out.contains("未能删除") && out.contains("只核对了对象数量"));
    assert!(ctx.messages().contains("下次执行恢复验证") && ctx.messages().contains("高于目标"));
    assert_eq!(db.rows(check, (), QUERY).await.unwrap().len(), 1);
    assert!(verify(ctx).await.unwrap().to_string().contains("已删除"));
    assert!(db.rows(check, (), QUERY).await.unwrap().is_empty());
    assert_eq!(
        db.one("SELECT COUNT(*) FROM sample.t")
            .await
            .unwrap()
            .as_deref(),
        Some("1")
    );
    assert!(
        tokio::fs::read_dir(ctx.data_dir().join("options"))
            .await
            .unwrap()
            .next_entry()
            .await
            .unwrap()
            .is_none()
    );
}
