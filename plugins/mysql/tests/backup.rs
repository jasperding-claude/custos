//! 用真实服务端与官方工具验证备份和导出。
//! `CUSTOS_TEST_MYSQLD` 指定服务端，`CUSTOS_TEST_MYSQL_TOOLS` 指定客户端工具目录，
//! `CUSTOS_TEST_MYSQL_CLIENT` 可另行指定恢复所用 mysql 的目录。
mod common;
use common::*;
use custos_test_mysql::{Certs, Result, Server, Template, find};
use mysql_async::{Conn, Row, from_value, prelude::Queryable};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// 含选项文件中所有须转义的字符。
const HARD: &str = " T019-\"私'密\\n#;=\t[x]\\ ";
const ODD: &str = "-odd `库 %_";

struct Env {
    tmp: tempfile::TempDir,
    plugin: Plugin,
    source: Server,
    target: Server,
    admin: Conn,
    tools: Option<String>,
    version: String,
    count: u32,
}

impl Env {
    fn connection(&self, user: &str, password: &str) -> Value {
        let mut c = connection(self.source.port, user, password, "preferred");
        if let Some(dir) = &self.tools {
            c["config"]["tools_dir"] = json!(dir);
        }
        c
    }
    fn start(&mut self, action: &str, input: Value, c: &Value) -> Result<PathBuf> {
        self.count += 1;
        let dir = self.tmp.path().join(format!("work{}", self.count));
        fs::create_dir(&dir)?;
        self.plugin.begin_in(action, input, c, Some(&dir))?;
        Ok(dir)
    }
    fn dump(&mut self, action: &str, input: Value, c: &Value) -> Result<(Value, String, String)> {
        let dir = self.start(action, input, c)?;
        let (out, logs) = self.plugin.end()?;
        let out = out.map_err(|e| format!("{action}: {e}"))?;
        let sql = read(&dir, &out)?;
        assert_eq!(self.options()?.len(), 0, "选项文件未删除");
        Ok((out, sql, logs))
    }
    fn refuse(&mut self, action: &str, input: Value, c: &Value, reason: &str) -> Result<String> {
        self.start(action, input, c)?;
        let Err(e) = self.plugin.end()?.0 else {
            return Err(format!("{action} should fail with {reason}").into());
        };
        assert_eq!(e["data"]["reason"], reason, "{e}");
        assert_eq!(self.options()?.len(), 0);
        Ok(e["message"].to_string())
    }
    fn options(&self) -> Result<Vec<PathBuf>> {
        let dir = self.tmp.path().join("data/options");
        Ok(fs::read_dir(dir)?
            .map(|e| Ok(e?.path()))
            .collect::<std::io::Result<_>>()?)
    }
    /// 用官方客户端执行 SQL。
    fn restore(&self, database: Option<&str>, sql: &str) -> Result {
        let mut program = PathBuf::from("mysql");
        let client = std::env::var("CUSTOS_TEST_MYSQL_CLIENT").ok();
        if let Some(dir) = client.as_ref().or(self.tools.as_ref()) {
            program = Path::new(dir).join(program);
        }
        let file = self.tmp.path().join("restore.sql");
        fs::write(&file, sql)?;
        let mut c = Command::new(program);
        c.args(["--no-defaults", "-h127.0.0.1", "-uroot", "--protocol=TCP"])
            .arg(format!("-P{}", self.target.port))
            .arg("--default-character-set=utf8mb4");
        if let Some(d) = database {
            c.args(["--", d]);
        }
        let out = c
            .env_remove("MYSQL_PWD")
            .stdin(fs::File::open(file)?)
            .stdout(Stdio::null())
            .output()?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into());
        }
        Ok(())
    }
    /// 等待 mysqldump 在服务端出现等待锁的会话，返回会话编号。
    async fn waiting(&mut self) -> Result<u32> {
        let deadline = Instant::now() + LIMIT;
        while Instant::now() < deadline {
            let id: Option<u32> = self
                .admin
                .query_first("SELECT id FROM information_schema.processlist WHERE state LIKE 'Waiting for table%' OR state LIKE 'Waiting for global%'")
                .await?;
            if let Some(id) = id {
                return Ok(id);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("mysqldump did not wait for the lock".into())
    }
}

fn read(dir: &Path, out: &Value) -> Result<String> {
    let a = &out["artifacts"][0];
    let bytes = fs::read(dir.join(a["path"].as_str().ok_or("path")?))?;
    assert_eq!(a["size"], bytes.len());
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(a["sha256"], hex);
    assert_eq!(fs::read_dir(dir)?.count(), 1);
    let mut sql = String::new();
    flate2::read::GzDecoder::new(&bytes[..]).read_to_string(&mut sql)?;
    Ok(sql)
}

fn table<'a>(out: &'a Value, database: &str, name: &str) -> &'a Value {
    let find = |v: &'a Value, n: &str| {
        v.as_array()
            .into_iter()
            .flatten()
            .find(|x| x["name"] == n)
            .unwrap_or(&Value::Null)
    };
    find(
        &find(&out["summary"]["databases"], database)["tables"],
        name,
    )
}

/// 库中全部内容的文本形式，用于比较。
async fn snapshot(conn: &mut Conn, database: &str) -> Result<Vec<String>> {
    let quoted = format!("`{}`", database.replace('`', "``"));
    conn.query_drop(format!("USE {quoted}")).await?;
    let mut all = vec![];
    let mut show = vec![];
    let names: Vec<(String, String)> = conn.query("SHOW FULL TABLES").await?;
    for (name, _) in names {
        let t = format!("`{}`", name.replace('`', "``"));
        show.push(format!("SHOW CREATE TABLE {t}"));
        show.push(format!("SELECT * FROM {t} ORDER BY 1"));
    }
    for (kind, column) in [
        (
            "TRIGGER",
            "TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA",
        ),
        (
            "EVENT",
            "EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA",
        ),
        (
            "PROCEDURE",
            "ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_TYPE='PROCEDURE' AND ROUTINE_SCHEMA",
        ),
        (
            "FUNCTION",
            "ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_TYPE='FUNCTION' AND ROUTINE_SCHEMA",
        ),
    ] {
        let names: Vec<String> = conn
            .query(format!("SELECT {column}=DATABASE() ORDER BY 1"))
            .await?;
        assert!(database != "shop" || !names.is_empty(), "{kind}");
        show.extend(names.iter().map(|n| format!("SHOW CREATE {kind} `{n}`")));
    }
    for sql in show {
        let rows: Vec<Row> = conn.query(&sql).await?;
        for row in rows {
            // 触发器的创建时间不随备份保留。
            let trigger = sql.contains("TRIGGER");
            let values: Vec<_> = row
                .unwrap()
                .into_iter()
                .take(if trigger { 6 } else { 99 })
                .collect();
            all.push(format!("{sql} => {values:?}"));
        }
    }
    Ok(all)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_backup() -> Result {
    let Some(program) = find(1) else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("data");
    fs::create_dir(&data)?;
    // 用户自己的配置与环境变量不得影响备份。
    let home = tmp.path().join("home");
    fs::create_dir(&home)?;
    fs::write(
        home.join(".my.cnf"),
        "[client]\nuser=evil\nport=1\n[mysqldump]\nno-data\nskip-comments\n",
    )?;
    let home = home.to_str().ok_or("home")?;
    let mut plugin = Plugin::start_in(
        &data,
        &[
            ("HOME", home),
            ("MYSQL_PWD", "evil"),
            ("MYSQL_HOST", "evil"),
        ],
    )?;
    let template = Template::new(program)?;
    let args = [
        "--loose-mysql-native-password=ON",
        "--server-id=1",
        "--log-bin=log",
        "--log-bin-trust-function-creators=1",
        "--event-scheduler=OFF",
    ];
    let source = template.start(None, &args)?;
    encrypted(&template, &mut plugin)?;
    let target = template.start(None, &args)?;
    let tools = std::env::var("CUSTOS_TEST_MYSQL_TOOLS").ok();
    let mut root = connection(source.port, "root", "", "preferred");
    if let Some(dir) = &tools {
        root["config"]["tools_dir"] = json!(dir);
    }
    let tool = match plugin.call("check_tools", json!({}), &root)? {
        Ok(out) => field(&out, "工具版本"),
        Err(e) if e["code"] == -32005 => {
            eprintln!("SKIPPED 1 MySQL backup test: {}", e["message"]);
            return Ok(());
        }
        Err(e) => return Err(e.to_string().into()),
    };
    eprintln!("using {tool}");
    let mut admin = connect(source.port, "root", "").await?;
    let version: String = admin
        .query_first("SELECT VERSION()")
        .await?
        .ok_or("version")?;
    eprintln!("testing against {version}");
    seed(&mut admin, &version).await?;
    let mut env = Env {
        tmp,
        plugin,
        source,
        target,
        admin,
        tools,
        version,
        count: 0,
    };
    if env.version.starts_with("5.7") && tool.starts_with("mysqldump 8.0") {
        // 该组合不能正确处理中文，只验证 ASCII 可用、其余被拒绝。
        return ascii_only(&mut env).await;
    }
    round_trip(&mut env).await?;
    single(&mut env).await?;
    export(&mut env)?;
    engines(&mut env).await?;
    permissions(&mut env).await?;
    tools_missing(&mut env)?;
    consistency(&mut env).await?;
    interrupted(&mut env).await?;
    changed(&mut env).await?;
    crash(&mut env).await
}

/// 工具使用与连接相同的加密方式。
fn encrypted(template: &Template, plugin: &mut Plugin) -> Result {
    let certs = Certs::new()?;
    // 服务端拒绝明文，工具若降级便会失败。
    let server = template.start(Some(&certs), &["--require-secure-transport=ON"])?;
    let mut c = connection(server.port, "root", "", "verify");
    if let Ok(dir) = std::env::var("CUSTOS_TEST_MYSQL_TOOLS") {
        c["config"]["tools_dir"] = json!(dir);
    }
    c["config"]["ca_file"] = json!(certs.path("ca.pem"));
    // 证书按主机名签发，5.7 的工具不识别证书中的 IP。
    c["config"]["host"] = json!("localhost");
    for mode in ["verify", "required", "preferred"] {
        c["config"]["tls"] = json!(mode);
        let dir = tempfile::tempdir()?;
        // 新实例没有业务库，因此备份系统库。
        plugin.begin_in(
            "backup",
            json!({"databases":["mysql"]}),
            &c,
            Some(dir.path()),
        )?;
        match plugin.end()?.0 {
            Ok(out) => assert_eq!(out["artifacts"][0]["path"], "mysql-mysql.sql.gz"),
            Err(e) if e["code"] == -32005 => return Ok(()),
            Err(e) => return Err(format!("{mode}: {e}").into()),
        }
    }
    Ok(())
}

async fn seed(admin: &mut Conn, version: &str) -> Result {
    let auth = plugin_for(version);
    let odd = ODD.replace('`', "``");
    let hard = HARD.replace('\\', "\\\\").replace('\'', "\\'");
    for sql in [
        "CREATE DATABASE shop CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci".into(),
        "USE shop".into(),
        "CREATE TABLE `订单` (id INT PRIMARY KEY AUTO_INCREMENT, name VARCHAR(200) CHARACTER SET utf8mb4, raw VARBINARY(64), price DECIMAL(10,2), total DECIMAL(12,2) GENERATED ALWAYS AS (price*2) STORED, note TEXT COMMENT 'INSERT INTO (1),(2)', at TIMESTAMP NULL, b BIT(3), j JSON, f DOUBLE)".into(),
        "INSERT INTO `订单`(name,raw,price,note,at,b,j,f) VALUES ('中文😀\\'\"\\\\ (1),(2)',0x00FF275C0A,1.25,'第一行\\n-- Dump completed\\nUNLOCK TABLES;','2026-01-02 03:04:05',b'101','{\"键\":[1,\"😀\"]}',1.5e300),(NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL),('\\');\\'),(',0x00,0,'','1999-12-31 23:59:59',b'0','null',-0.1)".into(),
        "CREATE TABLE logs (id INT PRIMARY KEY, n INT)".into(),
        "CREATE TABLE empty_table (id INT PRIMARY KEY)".into(),
        "CREATE VIEW big AS SELECT id,name FROM `订单` WHERE price>1".into(),
        "CREATE TRIGGER tr AFTER INSERT ON `订单` FOR EACH ROW BEGIN\n-- Dumping data for table `logs`\nINSERT INTO logs VALUES (NEW.id,1);\nEND".into(),
        "CREATE PROCEDURE p(x INT) BEGIN\nINSERT INTO logs VALUES (x,2);\nEND".into(),
        "CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC RETURN x+1".into(),
        "CREATE EVENT ev ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00' DO INSERT INTO logs VALUES (9,9)".into(),
        format!("CREATE DATABASE `{odd}`"),
        format!("CREATE TABLE `{odd}`.`--t ``x` (id INT PRIMARY KEY)"),
        format!("INSERT INTO `{odd}`.`--t ``x` VALUES (7)"),
        format!("CREATE USER hard@'%' IDENTIFIED WITH {auth} BY '{hard}'"),
        "GRANT ALL ON *.* TO hard@'%'".into(),
    ] {
        admin.query_drop(&sql).await.map_err(|e| format!("{sql}: {e}"))?;
    }
    Ok(())
}

async fn round_trip(env: &mut Env) -> Result {
    let c = env.connection("hard", HARD);
    let (out, sql, logs) = env.dump("backup", json!({}), &c)?;
    for text in [&out.to_string(), &logs] {
        assert!(!text.contains("T019-") && !text.contains("evil"));
    }
    assert_eq!(out["artifacts"][0]["path"], "mysql.sql.gz");
    assert_eq!(table(&out, "shop", "订单")["rows"], 3, "{out}");
    assert_eq!(table(&out, "shop", "logs")["rows"], 0);
    assert_eq!(table(&out, "shop", "empty_table")["rows"], 0);
    assert_eq!(table(&out, ODD, "--t `x")["rows"], 1);
    let shop = out["summary"]["databases"]
        .as_array()
        .and_then(|d| d.iter().find(|d| d["name"] == "shop"))
        .ok_or("shop")?;
    for kind in ["views", "triggers", "events"] {
        assert_eq!(shop[kind], 1, "{kind}");
    }
    assert_eq!(shop["routines"], 2);
    assert_eq!(shop["collation"], "utf8mb4_unicode_ci");
    assert!(out["summary"]["binlog_before"]["file"].is_string(), "{out}");
    assert_eq!(out["summary"]["server_version"], env.version);
    assert!(
        logs.contains("shop.订单 已完成") && logs.contains("3 行"),
        "{logs}"
    );
    assert!(!sql.contains("performance_schema"));
    assert_eq!(field(&out, "内容"), "4 张表，4 行");
    env.restore(None, &sql)?;
    let mut target = connect(env.target.port, "root", "").await?;
    for name in ["shop", ODD] {
        let before = snapshot(&mut env.admin, name).await?;
        assert_eq!(before, snapshot(&mut target, name).await?);
    }
    // 名称须存在；系统自动生成的库不能备份。
    for bad in ["SHOP2", "sys", "Information_Schema", "--all-databases"] {
        env.refuse("backup", json!({"databases":[bad]}), &c, "invalid_input")?;
    }
    let (out, ..) = env.dump(
        "backup",
        json!({"databases":["shop"],"include_mysql":true}),
        &c,
    )?;
    assert_eq!(
        out["summary"]["databases"].as_array().map(Vec::len),
        Some(2)
    );
    Ok(())
}

async fn ascii_only(env: &mut Env) -> Result {
    let c = env.connection("root", "");
    let text = env.refuse(
        "backup",
        json!({"databases":["shop"]}),
        &c,
        "tool_incompatible",
    )?;
    assert!(text.contains("8.4"));
    env.admin
        .query_drop("CREATE DATABASE plain; CREATE TABLE plain.t (id INT PRIMARY KEY, n VARCHAR(20) CHARACTER SET utf8mb4); INSERT INTO plain.t VALUES (1,'中文😀')")
        .await?;
    let input = json!({"database":"plain","tables":["t"],"where":"n='中文😀'"});
    env.refuse("export", input, &c, "tool_incompatible")?;
    let (out, sql, _) = env.dump("backup", json!({"databases":["plain"]}), &c)?;
    assert!(sql.contains("(1,'中文😀')"));
    assert_eq!(table(&out, "plain", "t")["rows"], 1);
    Ok(())
}

/// 单库备份可以恢复到其他库名，且不影响原库。
async fn single(env: &mut Env) -> Result {
    let c = env.connection("root", "");
    let (out, sql, _) = env.dump("backup", json!({"databases":["shop"]}), &c)?;
    assert_eq!(out["artifacts"][0]["path"], "mysql-shop.sql.gz");
    assert!(
        !sql.lines()
            .any(|l| l.starts_with("USE ") || l.contains("CREATE DATABASE"))
    );
    let mut target = connect(env.target.port, "root", "").await?;
    target
        .query_drop("DROP DATABASE shop; CREATE DATABASE copy CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci")
        .await?;
    env.restore(Some("copy"), &sql)?;
    let shop: Option<u32> = target
        .query_first("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name='shop'")
        .await?;
    assert_eq!(shop, Some(0));
    let left = snapshot(&mut env.admin, "shop").await?;
    let right = snapshot(&mut target, "copy").await?;
    assert_eq!(left.len(), right.len());
    let (out, ..) = env.dump("backup", json!({"databases":[ODD]}), &c)?;
    assert_eq!(out["artifacts"][0]["path"], "mysql.sql.gz");
    Ok(())
}

fn export(env: &mut Env) -> Result {
    let c = env.connection("root", "");
    let go = |extra: Value| {
        let mut v = json!({"database":"shop","tables":["订单"]});
        for (k, x) in extra.as_object().into_iter().flatten() {
            v[k] = x.clone();
        }
        v
    };
    let (out, sql, _) = env.dump(
        "export",
        go(json!({"where":"id = 1 AND name LIKE '中文%'"})),
        &c,
    )?;
    assert_eq!(table(&out, "shop", "订单")["rows"], 1);
    assert_eq!(out["summary"]["kind"], "export");
    assert_eq!(out["summary"]["filtered"], true);
    assert!(sql.contains("CREATE TABLE `订单`") && sql.contains("TRIGGER"));
    assert!(!sql.contains("empty_table") && !sql.contains("PROCEDURE"));
    let (_, sql, _) = env.dump("export", go(json!({"content":"structure"})), &c)?;
    assert!(sql.contains("CREATE TABLE") && !sql.contains("\nINSERT INTO `订单`"));
    let (_, sql, _) = env.dump("export", go(json!({"content":"data"})), &c)?;
    assert!(!sql.contains("CREATE TABLE") && sql.contains("\nINSERT INTO `订单`"));
    assert!(!sql.contains("TRIGGER"));
    let missing = json!({"database":"shop","tables":["订单","--where=1"]});
    assert!(
        env.refuse("export", missing, &c, "invalid_input")?
            .contains("--where=1")
    );
    env.refuse(
        "export",
        go(json!({"where":"no_column=1"})),
        &c,
        "dump_failed",
    )?;
    Ok(())
}

async fn engines(env: &mut Env) -> Result {
    env.admin
        .query_drop("CREATE DATABASE old; CREATE TABLE old.t (id INT) ENGINE=MyISAM; INSERT INTO old.t VALUES (1)")
        .await?;
    let c = env.connection("root", "");
    let input = |v: &str| json!({"databases":["old"],"non_transactional":v});
    let text = env.refuse("backup", input("stop"), &c, "non_transactional")?;
    assert!(text.contains("old.t（MyISAM）"));
    let (out, ..) = env.dump("backup", input("continue"), &c)?;
    assert!(field(&out, "注意").contains("old.t"));
    let (out, ..) = env.dump("backup", input("lock"), &c)?;
    assert!(field(&out, "注意").contains("锁定"));
    env.admin.query_drop("DROP DATABASE old").await?;
    Ok(())
}

async fn permissions(env: &mut Env) -> Result {
    let secret = PASSWORD.replace('\\', "\\\\").replace('\'', "\\'");
    env.admin
        .query_drop(format!(
            "CREATE USER part@'%' IDENTIFIED WITH {} BY '{secret}'",
            plugin_for(&env.version)
        ))
        .await?;
    let c = env.connection("part", PASSWORD);
    let one = json!({"databases":["shop"]});
    let mut grant = async |sql: &str| env.admin.query_drop(sql).await;
    grant("GRANT SELECT, SHOW VIEW ON shop.* TO part@'%'").await?;
    let text = env.plugin_refusal(&one, &c)?;
    assert!(text.contains("TRIGGER") && text.contains("EVENT"), "{text}");
    env.admin
        .query_drop("GRANT TRIGGER, EVENT, EXECUTE ON shop.* TO part@'%'")
        .await?;
    // 能看到存储过程，但读不到内容。
    let text = env.plugin_refusal(&one, &c)?;
    assert!(text.contains("shop.p") && text.contains("SELECT"), "{text}");
    // 看不到其他库时，不能声称备份了全部。
    let text = env.plugin_refusal(&json!({}), &c)?;
    assert!(text.contains("SHOW DATABASES"), "{text}");
    let full = if env.version.starts_with("5.7") {
        "GRANT SELECT ON mysql.proc TO part@'%'"
    } else {
        // 经角色取得的权限同样有效。
        "CREATE ROLE reader; GRANT SHOW_ROUTINE ON *.* TO reader; GRANT reader TO part@'%'; SET DEFAULT ROLE ALL TO part@'%'"
    };
    env.admin.query_drop(full).await?;
    let (out, ..) = env.dump("backup", one, &c)?;
    assert_eq!(table(&out, "shop", "订单")["rows"], 3);
    Ok(())
}

impl Env {
    fn plugin_refusal(&mut self, input: &Value, c: &Value) -> Result<String> {
        self.refuse("backup", input.clone(), c, "permission_denied")
    }
}

fn tools_missing(env: &mut Env) -> Result {
    let dir = env.tmp.path().join("tools");
    fs::create_dir(&dir)?;
    let mut c = env.connection("root", "");
    c["config"]["tools_dir"] = json!(dir);
    let text = env.refuse("backup", json!({}), &c, "tool_missing")?;
    assert!(text.contains("安装"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("mysqldump");
        for (label, reason) in [
            (
                "Ver 10.19 Distrib 10.11.8-MariaDB, for x",
                "tool_incompatible",
            ),
            // 正常退出但没有输出，不能算作成功。
            ("Ver 9.9.9 for x", "incomplete"),
        ] {
            fs::write(
                &path,
                format!("#!/bin/sh\n[ \"$2\" = --version ] && echo 'mysqldump  {label}'\nexit 0\n"),
            )?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            env.refuse("backup", json!({}), &c, reason)?;
        }
    }
    Ok(())
}

/// 备份期间持续转账，恢复后的总额不变。
async fn consistency(env: &mut Env) -> Result {
    let mut sql = String::from(
        "CREATE DATABASE bank; USE bank; CREATE TABLE a (id INT PRIMARY KEY, n INT, pad VARCHAR(500)); CREATE TABLE z LIKE a; INSERT INTO a VALUES (1,100,REPEAT('x',500))",
    );
    for step in 0..15 {
        sql += &format!("; INSERT INTO a SELECT id+{},100,pad FROM a", 1 << step);
    }
    sql += "; INSERT INTO z SELECT * FROM a";
    env.admin.query_drop(sql).await?;
    let mut writer = connect(env.source.port, "root", "").await?;
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let mut n = 0u32;
        while stopped.try_recv().is_err() {
            let id = n * 7919 % 32768 + 1;
            writer.query_drop(format!("BEGIN; UPDATE bank.a SET n=n-1 WHERE id={id}; UPDATE bank.z SET n=n+1 WHERE id={id}; COMMIT")).await?;
            n += 1;
        }
        Ok::<_, mysql_async::Error>(n)
    });
    let c = env.connection("root", "");
    let (out, sql, _) = env.dump("backup", json!({"databases":["bank"]}), &c)?;
    let _ = stop.send(());
    assert!(task.await?? > 0);
    assert_eq!(table(&out, "bank", "z")["rows"], 32768);
    let mut target = connect(env.target.port, "root", "").await?;
    target.query_drop("CREATE DATABASE bank").await?;
    env.restore(Some("bank"), &sql)?;
    let sum = "SELECT CAST((SELECT SUM(n) FROM bank.a)+(SELECT SUM(n) FROM bank.z) AS SIGNED)";
    let row: Row = target.query_first(sum).await?.ok_or("sum")?;
    let total: i64 = from_value(row.unwrap().remove(0));
    assert_eq!(total, 2 * 32768 * 100);
    Ok(())
}

/// 系统中运行着的 mysqldump 的命令行。
fn processes() -> Result<String> {
    let out = Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok(text
        .lines()
        .filter(|l| l.contains("--defaults-file="))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// 等待锁期间检查密码是否外露，然后取消、断开。
async fn interrupted(env: &mut Env) -> Result {
    let c = env.connection("hard", HARD);
    let mark = env.tmp.path().display().to_string();
    let mut holder = connect(env.source.port, "root", "").await?;
    for cancel in [true, false] {
        holder.query_drop("LOCK TABLES bank.a WRITE").await?;
        let dir = env.start("backup", json!({"databases":["bank"]}), &c)?;
        let id = env.waiting().await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let running = processes()?;
            assert!(running.contains(&mark), "{running}");
            for secret in ["T019-", "hard", "bank.a"] {
                assert!(!running.contains(secret), "{running}");
            }
            for file in env.options()? {
                assert_eq!(fs::metadata(file)?.permissions().mode() & 0o777, 0o600);
            }
        }
        for file in fs::read_dir(&dir)? {
            assert!(!fs::read(file?.path())?.windows(5).any(|w| w == b"T019-"));
        }
        let start = Instant::now();
        if cancel {
            env.plugin.cancel()?;
        } else {
            env.admin.query_drop(format!("KILL {id}")).await?;
        }
        let Err(e) = env.plugin.end()?.0 else {
            return Err("interrupted backup succeeded".into());
        };
        assert!(start.elapsed() < Duration::from_secs(5));
        if cancel {
            assert_eq!(e["code"], -32001, "{e}");
        } else {
            assert_eq!(e["data"]["reason"], "disconnected", "{e}");
        }
        #[cfg(unix)]
        assert!(!processes()?.contains(&mark), "mysqldump 残留");
        assert_eq!(env.options()?.len(), 0);
        holder.query_drop("UNLOCK TABLES").await?;
    }
    Ok(())
}

/// 备份期间表被重建，必须失败。
async fn changed(env: &mut Env) -> Result {
    let c = env.connection("root", "");
    let mut holder = connect(env.source.port, "root", "").await?;
    holder.query_drop("LOCK TABLES bank.a WRITE").await?;
    env.start("backup", json!({"databases":["bank"]}), &c)?;
    env.waiting().await?;
    env.admin
        .query_drop("ALTER TABLE bank.z ADD COLUMN extra INT")
        .await?;
    holder.query_drop("UNLOCK TABLES").await?;
    let Err(e) = env.plugin.end()?.0 else {
        return Err("backup of changed table succeeded".into());
    };
    assert_eq!(e["data"]["reason"], "changed", "{e}");
    Ok(())
}

/// 插件崩溃后遗留的选项文件在下次启动后清除。
async fn crash(env: &mut Env) -> Result {
    let c = env.connection("hard", HARD);
    let mut holder = connect(env.source.port, "root", "").await?;
    holder.query_drop("LOCK TABLES bank.a WRITE").await?;
    env.start("backup", json!({"databases":["bank"]}), &c)?;
    let id = env.waiting().await?;
    env.plugin.child.kill()?;
    env.plugin.child.wait()?;
    // 实际运行时核心会终止整个进程组。
    env.admin.query_drop(format!("KILL {id}")).await?;
    let file = env.tmp.path().join("data/options/.left.cnf");
    fs::write(&file, "password=x")?;
    env.plugin = Plugin::start_in(&env.tmp.path().join("data"), &[])?;
    let root = env.connection("root", "");
    env.plugin.ok("test_connection", json!({}), &root)?;
    assert_eq!(env.options()?.len(), 0);
    Ok(())
}
