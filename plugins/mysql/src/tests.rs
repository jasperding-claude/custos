use super::*;
use custos_protocol::{Artifact, BackupBefore, Connection, LogLevel};
use mysql_async::Params;
use std::{path::Path, sync::Mutex};

#[derive(Clone)]
pub struct Context {
    pub dir: Arc<tempfile::TempDir>,
    pub connection: Option<Arc<Connection>>,
    pub artifacts: Vec<Artifact>,
    pub logs: Arc<Mutex<Vec<String>>>,
    pub queries: Vec<(&'static str, String)>,
}

impl Context {
    pub fn new(port: u16) -> Self {
        Self{dir:Arc::new(tempfile::tempdir().unwrap()),connection:Some(Arc::new(serde_json::from_value(json!({"id":1,"name":"test","config":{"host":"127.0.0.1","user":"root","port":port,"tls":"disabled"},"secrets":{}})).unwrap())),artifacts:vec![],logs:Default::default(),queries:vec![]}
    }
    pub fn replace(&mut self, key: &'static str, value: impl Into<String>) {
        self.queries.insert(0, (key, value.into()));
    }
    pub fn query<'a>(&'a self, sql: &'a str, params: Params) -> (&'a str, Params) {
        for (key, value) in &self.queries {
            if sql.contains(key) {
                return (value, Params::Empty);
            }
        }
        assert!(!sql.starts_with("ALTER USER") && !sql.starts_with("KILL CONNECTION"));
        (sql, params)
    }
    pub fn connection(&self) -> Option<&Connection> {
        self.connection.as_deref()
    }
    pub fn config(&mut self) -> &mut Value {
        &mut Arc::get_mut(self.connection.as_mut().unwrap())
            .unwrap()
            .config
    }
    pub fn artifacts(&self) -> &[Artifact] {
        &self.artifacts
    }
    pub fn backup_before(&self) -> Option<&BackupBefore> {
        None
    }
    pub fn data_dir(&self) -> &Path {
        self.dir.path()
    }
    pub fn workspace(&self) -> Option<&Path> {
        self.connection.as_ref().map(|_| self.data_dir())
    }
    pub fn is_view(&self) -> bool {
        false
    }
    pub async fn cancelled(&self) {
        std::future::pending::<()>().await
    }
    pub fn cancelled_error(&self) -> custos_protocol::RpcError {
        dump::cancelled().into()
    }
    pub async fn log(&self, _: LogLevel, msg: impl Into<String>) {
        self.logs.lock().unwrap().push(msg.into());
    }
    pub async fn progress(&self, n: Option<u8>, msg: impl Into<String>) {
        self.log(LogLevel::Info, format!("{n:?} {}", msg.into()))
            .await
    }
    pub fn messages(&self) -> String {
        self.logs.lock().unwrap().join("\n")
    }
    pub async fn db(&self) -> Db {
        Db::open(self).await.unwrap()
    }
}

pub fn server() -> Option<custos_test_mysql::Server> {
    let template = custos_test_mysql::Template::new(custos_test_mysql::find(1)?).unwrap();
    Some(
        template
            .start(None, &["--loose-mysql-native-password=ON"])
            .unwrap(),
    )
}

#[tokio::test]
async fn aborted_worker() {
    let task = tokio::spawn(std::future::pending::<()>());
    task.abort();
    let e = internal(task.await.unwrap_err());
    assert_eq!(e.code, code::EXECUTION_FAILED);
    assert_eq!(e.message, "内部错误");
}

pub fn signal(n: u16) -> String {
    format!("SIGNAL SQLSTATE '45000' SET MYSQL_ERRNO={n}, MESSAGE_TEXT='private-marker'")
}

#[test]
fn query_results() {
    let Some(server) = server() else { return };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let port = server.port;
    rt.block_on(async {
        client::tests::lost_sessions(port).await;
        let ctx = Context::new(port);
        let e = run(Arc::default(), ctx, "unknown", json!({}))
            .await
            .unwrap_err();
        assert_eq!(e.code, code::INVALID_PARAMS);
        password_cases(port).await;
        overview_cases(port).await;
        session_cases(port).await;
        cache::tests::expiry(port).await;
        tools::cases::files(port).await;
        dump::cases::catalog(port).await;
        feed::tests::session(port).await;
        restore::tests::cases(port).await;
        #[cfg(unix)]
        dump::cases::programs(port).await;
    });
}

async fn password_cases(port: u16) {
    let mut ctx = Context::new(port);
    let input = json!({});
    let preview = "change_password_preview";
    ctx.replace("SELECT VERSION()", "SELECT '5.7.44'");
    ctx.replace("SHOW GLOBAL VARIABLES", "SELECT NULL,NULL");
    ctx.replace("SHOW SLAVE STATUS", "SELECT 1");
    ctx.replace(
        "FROM mysql.user",
        "SELECT CURRENT_USER(),'mysql_native_password' UNION ALL SELECT NULL,NULL",
    );
    let mut db = ctx.db().await;
    let out = password::run(&ctx, &mut db, preview, &input).await.unwrap();
    assert!(out.to_string().contains("上游复制") && out.to_string().contains("未查到公开策略"));
    for (name, reason) in [
        ("discard_password", "unsupported"),
        ("change_password", "invalid_input"),
    ] {
        assert_eq!(
            password::run(&ctx, &mut db, name, &input)
                .await
                .unwrap_err()
                .reason,
            reason
        );
    }
    db.maria = true;
    assert_eq!(
        password::run(&ctx, &mut db, preview, &input)
            .await
            .unwrap_err()
            .reason,
        "unsupported"
    );
    for (key, sql, reason) in [
        ("SHOW SLAVE STATUS", signal(1064), "server_error"),
        (
            "FROM mysql.user",
            "SELECT CURRENT_USER(),'unsupported'".into(),
            "account",
        ),
        ("FROM mysql.user", signal(1064), "server_error"),
        ("SELECT CURRENT_USER()", "SELECT NULL".into(), "account"),
    ] {
        ctx.replace(key, sql);
        let err = password::run(&ctx, &mut ctx.db().await, preview, &input)
            .await
            .unwrap_err();
        assert_eq!(err.reason, reason);
        assert!(!err.message.contains("private-marker"));
    }
    let mut missing = Context::new(port);
    missing.config()["user"] = Value::Null;
    assert_eq!(
        password::run(
            &missing,
            &mut Context::new(port).db().await,
            preview,
            &input
        )
        .await
        .unwrap_err()
        .reason,
        "invalid_input"
    );
    let mut ctx = Context::new(port);
    Arc::get_mut(ctx.connection.as_mut().unwrap())
        .unwrap()
        .staged = Some(serde_json::from_value(json!({"password":"private-marker"})).unwrap());
    ctx.replace(
        "FROM mysql.user",
        "SELECT CURRENT_USER(),'mysql_native_password'",
    );
    for (n, reason) in [(1290, "read_only"), (1064, "server_error")] {
        ctx.replace("ALTER USER", signal(n));
        let e = run(
            Arc::default(),
            ctx.clone(),
            "change_password",
            input.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(e.data.unwrap()["reason"], reason);
        assert_eq!(e.message.contains("拒绝了修改"), n == 1290);
        assert!(
            !e.message.contains("private-marker") && !ctx.messages().contains("private-marker")
        );
    }
}

async fn overview_cases(port: u16) {
    let mut ctx = Context::new(port);
    ctx.replace("SELECT VERSION()", "SELECT '10.5.0-MariaDB'");
    ctx.replace("SHOW GLOBAL STATUS", "SELECT NULL,NULL");
    ctx.replace("SHOW GLOBAL VARIABLES", "SELECT 'read_only','ON'");
    ctx.replace(
        "SHOW SLAVE STATUS",
        "SELECT 61 Seconds_Behind_Master, 7 Last_IO_Errno",
    );
    ctx.replace(
        "SELECT s.schema_name",
        "SELECT table_name,1,2 FROM information_schema.tables LIMIT 21",
    );
    let mut db = ctx.db().await;
    let out = overview::overview(&mut db, false)
        .await
        .unwrap()
        .to_string();
    for word in ["1 分 1 秒", "Last_IO_Errno 7", "只列出最大的 20", "是"] {
        assert!(out.contains(word), "{out}");
    }
    ctx.replace("SHOW GLOBAL STATUS", signal(3024));
    let out = overview::overview(&mut ctx.db().await, false)
        .await
        .unwrap();
    assert!(out.to_string().contains("超时") && out.to_string().contains("Last_IO_Errno"));
    ctx.replace("SHOW SESSION STATUS", "SELECT 'cipher',''");
    let mut db = ctx.db().await;
    db.encrypted = true;
    assert_eq!(
        overview::test(&mut db).await.unwrap_err().reason,
        "tls_failed"
    );
    ctx.replace(
        "SELECT CURRENT_USER(), USER()",
        "SELECT 1 FROM DUAL WHERE FALSE",
    );
    assert_eq!(
        overview::test(&mut ctx.db().await)
            .await
            .unwrap_err()
            .reason,
        "protocol"
    );
    let mut ctx = Context::new(port);
    for key in ["@@global.max_connections", "SHOW GLOBAL STATUS"] {
        ctx.replace(key, signal(1064));
        assert_eq!(
            metrics::sample(&ctx, &mut ctx.db().await)
                .await
                .unwrap_err()
                .reason,
            "server_error"
        );
    }
    ctx.replace("SHOW GLOBAL STATUS", signal(1142));
    ctx.replace("@@global.max_connections", signal(1142));
    let result = metrics::sample(&ctx, &mut ctx.db().await).await.unwrap();
    assert!(result["metrics"][0]["value"].is_null());
}

async fn session_cases(port: u16) {
    let mut ctx = Context::new(port);
    ctx.replace("SELECT VERSION()", "SELECT '10.5.0-MariaDB'");
    ctx.replace("setup_instruments", "SELECT 0");
    ctx.replace("trx_state=", "SELECT 1");
    ctx.replace(
        "innodb_lock_waits",
        "SELECT 1,2 FROM information_schema.columns LIMIT 1001",
    );
    ctx.replace(
        "SHOW GLOBAL STATUS",
        "SELECT 'other',1 UNION ALL SELECT 'null',NULL",
    );
    let cache = Arc::new(cache::Cache::default());
    let mut db = cache.open(&ctx).await.unwrap();
    assert!(cache.own(&db).is_empty());
    let locks = sessions::locks(&mut db).await.unwrap();
    assert_eq!(locks["rows"].as_array().unwrap().len(), 200);
    assert!(locks.to_string().contains("未启用"));
    let out = sessions::list(&mut db, &json!({}), &[]).await.unwrap();
    assert!(out.to_string().contains("1000") && out["metrics"][0]["value"] == "未知");
    ctx.replace("innodb_lock_waits", "SELECT 1 FROM DUAL WHERE FALSE");
    ctx.replace("SHOW GLOBAL STATUS", signal(1064));
    let out = sessions::list(&mut ctx.db().await, &json!({}), &[])
        .await
        .unwrap()
        .to_string();
    assert!(out.contains("全局会话数无法获取") && out.contains("未取得阻塞关系"));
    ctx.replace("innodb_lock_waits", signal(1064));
    ctx.replace("setup_instruments", signal(1064));
    assert!(
        sessions::locks(&mut ctx.db().await)
            .await
            .unwrap()
            .to_string()
            .contains("1064")
    );
    for (n, reason) in [(3024, "timeout"), (1053, "disconnected")] {
        ctx.replace("SHOW GLOBAL STATUS", signal(n));
        let err = cache
            .query(&ctx, "overview", &json!({}), 1)
            .await
            .unwrap_err();
        assert_eq!(err.reason, reason);
    }
    kill_cases(port).await;
}

async fn kill_cases(port: u16) {
    let mut ctx = Context::new(port);
    let mut db = ctx.db().await;
    let id = db.session().unwrap();
    assert_eq!(
        sessions::check(&mut db, &json!({}))
            .await
            .unwrap_err()
            .reason,
        "invalid_input"
    );
    assert_eq!(
        sessions::check(&mut db, &json!({"session_id":id}))
            .await
            .unwrap_err()
            .reason,
        "session_protected"
    );
    db.process = Some(false);
    assert!(
        sessions::check(&mut db, &json!({"session_id":0}))
            .await
            .unwrap_err()
            .message
            .contains("PROCESS")
    );
    assert_eq!(
        sessions::kill(db, json!({})).await.unwrap_err().reason,
        "invalid_input"
    );
    let session = json!({"session_id":99999,"id":99999,"user":"u","host":"h"});
    ctx.replace("WHERE id=?", "SELECT 99999,'u','h',NULL,'Binlog Dump'");
    for (n, word) in [(1142, "PROCESS"), (1064, "1064")] {
        ctx.replace("SELECT trx_rows", signal(n));
        let preview = sessions::preview(&mut ctx.db().await, &session)
            .await
            .unwrap()
            .to_string();
        assert!(preview.contains("自动重连") && preview.contains(word));
    }
    for (n, reason) in [(1094, "session_missing"), (1053, "unknown_result")] {
        ctx.replace("KILL CONNECTION", signal(n));
        assert_eq!(
            sessions::kill(ctx.db().await, session.clone())
                .await
                .unwrap_err()
                .reason,
            reason
        );
    }
    ctx.replace("KILL CONNECTION", "SELECT 1");
    let result = sessions::kill(ctx.db().await, session.clone())
        .await
        .unwrap();
    assert!(result.to_string().contains("可能正在回滚"));
    ctx.replace("WHERE id=?", signal(1064));
    assert!(
        sessions::kill(ctx.db().await, session)
            .await
            .unwrap()
            .to_string()
            .contains("无法确认")
    );
}

#[cfg(unix)]
pub async fn script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::write(path, format!("#!/bin/sh\n{body}\n"))
        .await
        .unwrap();
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .await
        .unwrap();
}
