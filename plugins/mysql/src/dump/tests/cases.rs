use super::*;
use crate::tests::signal;

#[tokio::test(start_paused = true)]
async fn deadlines() {
    let mut ctx = Context::new(1);
    let (_tx, mut rx) = tokio::io::duplex(4);
    assert_eq!(
        read_chunk(&ctx, &mut rx, &mut vec![])
            .await
            .unwrap_err()
            .reason,
        "disconnected"
    );
    assert!(ctx.messages().contains("已 1 分钟") && ctx.messages().contains("119 分钟"));
    ctx.connection = None;
    assert!(
        run(&ctx, "backup", &json!({}))
            .await
            .unwrap_err()
            .message
            .contains("目录")
    );
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    assert_eq!(
        send_error(tx.send(Part::Finish).await.err().unwrap()).reason,
        "write_failed"
    );
    assert_eq!(lost().reason, "dump_failed");
    let task = tokio::spawn(std::future::pending::<std::io::Result<Written>>());
    task.abort();
    assert_eq!(finish(Ok(()), task.await).err().unwrap().reason, "internal");
    for (kind, reason) in [
        (ErrorKind::StorageFull, "disk_full"),
        (ErrorKind::PermissionDenied, "write_failed"),
    ] {
        assert_eq!(
            finish(Ok(()), Ok(Err(kind.into()))).err().unwrap().reason,
            reason
        );
    }
    let written = Written {
        size: 1,
        sha256: String::new(),
    };
    assert_eq!(
        finish(Err(cancelled()), Ok(Ok(written)))
            .err()
            .unwrap()
            .reason,
        "cancelled"
    );
}

#[test]
fn digest_and_errors() {
    let mut out = Output {
        file: tempfile::tempfile().unwrap(),
        digest: ring::digest::Context::new(&ring::digest::SHA256),
        size: 0,
    };
    out.write_all(b"data").unwrap();
    out.flush().unwrap();
    assert_eq!(out.size, 4);
    assert_eq!(out.file.metadata().unwrap().len(), 4);
    for (n, reason) in [(1356, "invalid_view"), (2026, "tls_failed")] {
        assert_eq!(explain(&[&format!("Error {n}: failed")]).0, reason);
    }
    assert_eq!(tools::redact("secret", "secret"), "***");
    assert_eq!(tools::redact("a\0b", "a\0b"), "***");
}

pub(crate) async fn catalog(port: u16) {
    let mut ctx = Context::new(port);
    let mut db = ctx.db().await;
    let input = json!({});
    ctx.replace("SHOW DATABASES", "SELECT 'mysql'");
    assert!(
        Plan::new(&mut ctx.db().await, "backup", &input)
            .await
            .err()
            .unwrap()
            .message
            .contains("业务数据库")
    );
    for sql in [
        "CREATE DATABASE sample",
        "CREATE TABLE sample.t(n INT)",
        "INSERT INTO sample.t VALUES(1)",
    ] {
        db.rows(sql, (), QUERY).await.unwrap();
    }
    ctx.replace("SHOW DATABASES", "SELECT 'sample'");
    ctx.replace("SELECT VERSION()", "SELECT '8.4.1'");
    ctx.replace("SELECT CURRENT_ROLE()", "SELECT '`r`@`%`'");
    ctx.replace("SHOW GRANTS FOR", "SELECT 'GRANT ALL ON *.* TO u'");
    ctx.replace("SELECT schema_name,", "SELECT 'unknown'");
    ctx.replace(
        "SELECT table_schema,table_name",
        "SELECT NULL,NULL UNION ALL SELECT 'other','table'",
    );
    ctx.replace("GROUP BY", "SELECT 'other',1");
    ctx.replace("SHOW BINARY LOG STATUS", signal(1053));
    assert_eq!(
        Plan::new(&mut ctx.db().await, "backup", &input)
            .await
            .err()
            .unwrap()
            .reason,
        "disconnected"
    );
    let mut plan = Plan::new(&mut db, "backup", &json!({"databases":["sample"]}))
        .await
        .unwrap();
    let mut tool = Tool {
        path: PathBuf::new(),
        version: (8, 0, 1),
        maria: false,
    };
    db.number = (5, 7, 44);
    plan.encoding(&mut db, &tool, &input, false).await.unwrap();
    assert_eq!(
        plan.encoding(&mut db, &tool, &json!({"where":"中文"}), false)
            .await
            .unwrap_err()
            .reason,
        "tool_incompatible"
    );
    plan.tables.push("表".into());
    assert!(
        plan.encoding(&mut db, &tool, &input, true)
            .await
            .unwrap_err()
            .message
            .contains("Windows")
    );
    let options = plan.options(&db, &tool, &input);
    assert!(options.iter().any(|(k, _)| *k == "loose-column-statistics"));
    assert!(!options.iter().any(|(k, _)| *k == "init-command"));
    tool.version = (8, 4, 1);
    assert!(
        plan.options(&db, &tool, &input)
            .iter()
            .any(|(k, _)| *k == "init-command")
    );
    ctx.replace("routine_definition IS NULL", "SELECT 'sample.proc'");
    ctx.replace("SHOW GRANTS", "SELECT 'GRANT SELECT ON sample.* TO u'");
    ctx.replace("SELECT engine", "SELECT 'other'");
    let mut db = ctx.db().await;
    for (v, word) in [((5, 7, 44), "mysql.proc"), ((8, 0, 15), "全局 SELECT")] {
        db.number = v;
        assert!(
            plan.routines(&mut db)
                .await
                .unwrap_err()
                .message
                .contains(word)
        );
    }
    db.number = (5, 7, 44);
    let grants = Grants::load(&mut db).await.unwrap();
    assert!(!grants.global("RELOAD"));
    assert!(
        plan.engines(&mut db, &json!({"non_transactional":"lock"}), &grants)
            .await
            .unwrap_err()
            .message
            .contains("RELOAD")
    );
    plan.databases
        .get_mut("sample")
        .unwrap()
        .tables
        .insert("a".repeat(SUMMARY), Table::default());
    let summary = plan.summary(&db, &tool, 1, &input);
    assert_eq!(summary["tables_omitted"], true);
    assert!(summary["databases"][0]["tables"].is_null());
    assert_eq!(summary["databases"][0]["table_count"], 2);
}

#[cfg(unix)]
pub(crate) async fn programs(port: u16) {
    use crate::tests::script;
    let mut ctx = Context::new(port);
    let dir = ctx.data_dir().to_owned();
    ctx.config()["tools_dir"] = json!(dir);
    ctx.replace("SELECT VERSION()", "SELECT '8.4.0'");
    ctx.replace("SELECT CURRENT_ROLE()", "SELECT 'NONE'");
    tools::clean(&ctx).await;
    tokio::fs::create_dir(dir.join("bin")).await.unwrap();
    let tool = dir.join("mysqldump");
    let second = dir.join("bin/mysqldump");
    script(&tool, "echo 'mysqldump Ver 8.0.1'").await;
    for (v, word) in [("10.4.0-MariaDB", "MariaDB 版本"), ("8.0.0", "未选用")] {
        script(&second, &format!("echo 'mysqldump Ver {v}'")).await;
        let out = tools::check(&ctx, &ctx.db().await)
            .await
            .unwrap()
            .to_string();
        assert!(out.contains(word) && out.contains("低于服务端"));
    }
    tokio::fs::remove_file(second).await.unwrap();
    script(&tool, "echo 'mysqldump Ver 8.0.1'; rm \"$0\"").await;
    let err = run(&ctx, "backup", &json!({"databases":["sample"]}))
        .await
        .unwrap_err();
    assert_eq!(err.reason, "tool_missing");
    assert!(ctx.messages().contains("低于服务端"));
    assert!(!dir.join("mysql-sample.sql.gz").exists());
    assert!(
        tokio::fs::read_dir(dir.join("options"))
            .await
            .unwrap()
            .next_entry()
            .await
            .unwrap()
            .is_none()
    );
}

async fn diagnostic(password: &str, raw: &str) -> (String, Result<()>) {
    let mut ctx = Context::new(1);
    std::sync::Arc::get_mut(ctx.connection.as_mut().unwrap())
        .unwrap()
        .secrets
        .insert(
            "password".into(),
            custos_protocol::Secret::new(password.to_owned()),
        );
    let result = diagnose(raw.as_bytes(), &ctx).await;
    (ctx.messages(), result)
}

#[tokio::test]
async fn diagnostic_warning_password() {
    let (logs, result) = diagnostic("warning", "mysqldump: [warning] test").await;
    assert!(result.is_ok());
    assert_eq!(logs, "mysqldump: [***] test");
}

#[tokio::test]
async fn diagnostic_error_code_password() {
    for password in ["1412", "Error"] {
        let (_, result) = diagnostic(password, "mysqldump: Error 1412: changed").await;
        let error = result.unwrap_err();
        assert_eq!(error.reason, "changed");
        assert!(error.message.contains("修改结构"));
        assert!(!error.message.contains(password));
    }
}

#[tokio::test]
async fn diagnostic_password_across_limit() {
    let line = format!("{}private-value{}", "数".repeat(495), "x".repeat(20));
    let warning = format!(
        "warning: {}private-value{}",
        "数".repeat(486),
        "x".repeat(20)
    );
    let (logs, result) = diagnostic("private-value", &format!("{warning}\n{line}")).await;
    let error = result.unwrap_err();
    assert_eq!(error.reason, "dump_failed");
    let detail = error.message.split_once("工具输出：").unwrap().1;
    for text in [logs.as_str(), detail] {
        assert_eq!(text.chars().count(), 500);
        assert!(text.ends_with("***xx"));
        assert!(!text.contains("priv"));
    }
}

#[tokio::test]
async fn diagnostic_multiline_password() {
    let (logs, result) = diagnostic(
        "first-part\nsecond-part",
        "warning: first-part\nsecond-part",
    )
    .await;
    let fault = result.unwrap_err();
    assert_eq!(fault.reason, "dump_failed");
    assert!(!logs.contains("first-part") && !fault.message.contains("second-part"));
}
