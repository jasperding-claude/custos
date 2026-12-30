//! 用真实服务端与官方工具验证恢复、导入和恢复验证。环境变量见 backup.rs。
mod common;
use common::*;
use custos_test_mysql::{Result, Server, Template, find};
use mysql_async::{Conn, prelude::Queryable};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

struct Env {
    tmp: tempfile::TempDir,
    plugin: Plugin,
    server: Server,
    admin: Conn,
    c: Value,
    count: u32,
}

/// 由插件生成的备份及其摘要，形式与核心传入的相同。
#[derive(Clone)]
struct Saved(Value);

type Reply = std::result::Result<(Value, String), (Value, String)>;

impl Env {
    fn backup(&mut self, action: &str, input: Value) -> Result<Saved> {
        self.count += 1;
        let dir = self.tmp.path().join(format!("work{}", self.count));
        fs::create_dir(&dir)?;
        self.plugin.begin_in(action, input, &self.c, Some(&dir))?;
        let out = self.plugin.end()?.0.map_err(|e| e.to_string())?;
        let mut a = out["artifacts"][0].clone();
        a["path"] = json!(dir.join(a["path"].as_str().ok_or("path")?));
        a["summary"] = out["summary"].clone();
        Ok(Saved(a))
    }
    /// 自行编写的内容，用于构造特殊情况。
    fn handmade(&mut self, sql: &str, summary: Value) -> Result<Saved> {
        self.count += 1;
        let path = self.tmp.path().join(format!("made{}.sql.gz", self.count));
        gzip(&path, sql)?;
        let size = fs::metadata(&path)?.len();
        Ok(Saved(
            json!({"path":path,"size":size,"sha256":"0".repeat(64),"summary":summary}),
        ))
    }
    fn begin(
        &mut self,
        action: &str,
        input: Value,
        saved: &Saved,
        before: Option<&Saved>,
    ) -> Result {
        let before = before.map(|b| json!({"id":77,"summary":b.0["summary"]}));
        let mut extra = json!({"artifacts":[saved.0]});
        if let Some(b) = before {
            extra["backup_before"] = b;
        }
        self.plugin.begin_with(action, input, &self.c, extra)
    }
    fn run(
        &mut self,
        action: &str,
        input: Value,
        saved: &Saved,
        before: Option<&Saved>,
    ) -> Result<Reply> {
        self.begin(action, input, saved, before)?;
        let (out, logs) = self.plugin.end()?;
        assert_eq!(
            fs::read_dir(self.tmp.path().join("data/options"))?.count(),
            0
        );
        Ok(match out {
            Ok(v) => Ok((v, logs)),
            Err(e) => Err((e, logs)),
        })
    }
    fn ok(
        &mut self,
        action: &str,
        input: Value,
        saved: &Saved,
        before: Option<&Saved>,
    ) -> Result<(Value, String)> {
        self.run(action, input, saved, before)?
            .map_err(|(e, logs)| format!("{action}: {e}\n{logs}").into())
    }
    fn refuse(
        &mut self,
        action: &str,
        input: Value,
        saved: &Saved,
        reason: &str,
    ) -> Result<String> {
        match self.run(action, input, saved, None)? {
            Err((e, _)) if e["data"]["reason"] == reason => Ok(e["message"].to_string()),
            other => Err(format!("{action}: expected {reason}, got {other:?}").into()),
        }
    }
    async fn number(&mut self, sql: &str) -> Result<i64> {
        Ok(self.admin.query_first(sql).await?.ok_or("no row")?)
    }
    async fn temporary(&mut self) -> Result<Vec<String>> {
        Ok(self
            .admin
            .query("SELECT schema_name FROM information_schema.schemata WHERE schema_name LIKE 'custos\\_verify\\_%'")
            .await?)
    }
    /// 等待恢复会话执行到 SLEEP，返回会话编号。
    async fn sleeping(&mut self) -> Result<u32> {
        let deadline = Instant::now() + LIMIT;
        while Instant::now() < deadline {
            let id: Option<u32> = self
                .admin
                .query_first(
                    "SELECT id FROM information_schema.processlist WHERE state='User sleep'",
                )
                .await?;
            if let Some(id) = id {
                return Ok(id);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("restore did not reach SLEEP".into())
    }
    async fn alive(&mut self, id: u32) -> Result<bool> {
        let sql = format!("SELECT COUNT(*) FROM information_schema.processlist WHERE id={id}");
        Ok(self.number(&sql).await? > 0)
    }
}

fn gzip(path: &Path, text: &str) -> Result {
    let mut gz =
        flate2::write::GzEncoder::new(fs::File::create(path)?, flate2::Compression::fast());
    gz.write_all(text.as_bytes())?;
    gz.finish()?;
    Ok(())
}

fn summary(tables: Value) -> Value {
    json!({"kind":"backup","server_version":"5.7.1","started_at":0,"definers":[],"databases":[{
        "name":"shop","charset":"utf8mb4","collation":"utf8mb4_unicode_ci","views":0,"triggers":0,
        "routines":0,"events":0,"table_count":tables.as_array().map_or(0, Vec::len),"tables":tables}]})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_restore() -> Result {
    let Some(program) = find(1) else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("data");
    fs::create_dir(&data)?;
    let mut plugin = Plugin::start_in(&data, &[])?;
    let args = [
        "--loose-mysql-native-password=ON",
        "--server-id=1",
        "--log-bin=log",
        "--log-bin-trust-function-creators=1",
        "--event-scheduler=ON",
    ];
    let server = Template::new(program)?.start(None, &args)?;
    let mut admin = connect(server.port, "root", "").await?;
    let version: String = admin
        .query_first("SELECT VERSION()")
        .await?
        .ok_or("version")?;
    let secret = PASSWORD.replace('\\', "\\\\").replace('\'', "\\'");
    for sql in [
        format!(
            "CREATE USER ops@'%' IDENTIFIED WITH {} BY '{secret}'",
            plugin_for(&version)
        ),
        "GRANT ALL ON *.* TO ops@'%'".into(),
    ] {
        admin.query_drop(sql).await?;
    }
    let mut c = connection(server.port, "ops", PASSWORD, "preferred");
    if let Ok(dir) = std::env::var("CUSTOS_TEST_MYSQL_TOOLS") {
        c["config"]["tools_dir"] = json!(dir);
    }
    let tool = match plugin.call("check_tools", json!({}), &c)? {
        Ok(out) if field(&out, "恢复所需的 mysql 客户端") == "已找到" => {
            field(&out, "工具版本")
        }
        other => {
            eprintln!("SKIPPED 1 MySQL restore test: {other:?}");
            return Ok(());
        }
    };
    eprintln!("using {tool}\ntesting against {version}");
    if version.starts_with("5.7") && tool.starts_with("mysqldump 8.0") {
        eprintln!("SKIPPED 1 MySQL restore test: tool cannot back up non-ASCII names");
        return Ok(());
    }
    seed(&mut admin).await?;
    let mut env = Env {
        tmp,
        plugin,
        server,
        admin,
        c,
        count: 0,
    };
    let saved = env.backup("backup", json!({"databases":["shop"]}))?;
    overwrite(&mut env, &saved).await?;
    copy(&mut env, &saved).await?;
    definer(&mut env, &saved).await?;
    verify(&mut env, &saved).await?;
    several(&mut env).await?;
    partial(&mut env).await?;
    failures(&mut env).await?;
    cancel(&mut env).await?;
    import(&mut env).await?;
    crash(&mut env, &saved).await
}

async fn seed(admin: &mut Conn) -> Result {
    for sql in [
        // 建表后修改字符集，备份中会出现 ALTER DATABASE。
        "CREATE DATABASE shop CHARACTER SET latin1",
        "USE shop",
        "CREATE TABLE `订单` (id INT PRIMARY KEY AUTO_INCREMENT, name VARCHAR(50) CHARACTER SET utf8mb4, raw VARBINARY(9))",
        "INSERT INTO `订单`(name,raw) VALUES ('中文😀',0x00FF27),('b;\\n\\\\! touch x',NULL),(NULL,'')",
        "CREATE TABLE logs (id INT, n INT)",
        "CREATE VIEW v AS SELECT id FROM `订单`",
        "CREATE TRIGGER tr AFTER INSERT ON `订单` FOR EACH ROW INSERT INTO logs VALUES (NEW.id,1)",
        "CREATE PROCEDURE p() BEGIN\n-- 注释\n/* 保留 */ INSERT INTO shop.logs VALUES (1,2);\nEND",
        "CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC RETURN x+1",
        "CREATE EVENT ev ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 00:00:00' COMMENT 'ENABLE' DO DELETE FROM logs",
        "ALTER DATABASE shop CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci",
        "CREATE DATABASE other",
        "CREATE TABLE other.t (id INT PRIMARY KEY)",
        "INSERT INTO other.t VALUES (1),(2)",
    ] {
        admin
            .query_drop(sql)
            .await
            .map_err(|e| format!("{sql}: {e}"))?;
    }
    Ok(())
}

/// 包含库的默认字符集。
async fn state(conn: &mut Conn, name: &str) -> Result<Vec<String>> {
    let mut all = snapshot(conn, name).await?;
    let c: Option<String> = conn
        .query_first(format!("SELECT CONCAT(default_character_set_name,default_collation_name) FROM information_schema.schemata WHERE schema_name='{name}'"))
        .await?;
    all.extend(c);
    Ok(all)
}

/// 覆盖原库：必须有自动备份，恢复后与备份时一致。
async fn overwrite(env: &mut Env, saved: &Saved) -> Result {
    let original = state(&mut env.admin, "shop").await?;
    for sql in [
        "DELETE FROM shop.`订单` WHERE id=1",
        "UPDATE shop.`订单` SET name='changed'",
        "DROP PROCEDURE shop.p",
        "DROP TABLE shop.logs",
        "CREATE TABLE shop.extra (id INT)",
    ] {
        env.admin.query_drop(sql).await?;
    }
    let input = json!({"backup_id":1});
    let (out, _) = env.ok("restore_preview", input.clone(), saved, None)?;
    assert_eq!(
        out["backup_before"],
        json!({"action":"backup","input":{"databases":["shop"],"non_transactional":"continue"}})
    );
    assert!(field(&out, "将被覆盖").contains("订单"), "{out}");
    assert_eq!(field(&out, "将新建"), "logs");
    assert!(field(&out, "其余内容").contains("2 张"), "{out}");
    assert!(
        out["command"]
            .as_str()
            .is_some_and(|c| c.ends_with("| mysql shop"))
    );
    let skip = json!({"backup_id":1,"skip_backup":true});
    let (out, _) = env.ok("restore_preview", skip, saved, None)?;
    assert!(out.get("backup_before").is_some_and(Value::is_null));
    // 没有自动备份，或备份的不是目标库，都不执行。
    let before = state(&mut env.admin, "shop").await?;
    env.refuse("restore", input.clone(), saved, "changed")?;
    let wrong = env.backup("backup", json!({"databases":["other"]}))?;
    let reply = env.run("restore", input.clone(), saved, Some(&wrong))?;
    assert!(matches!(reply, Err((e, _)) if e["data"]["reason"] == "changed"));
    same(&before, &state(&mut env.admin, "shop").await?)?;
    let right = env.backup("backup", json!({"databases":["shop"]}))?;
    let (out, logs) = env.ok("restore", input, saved, Some(&right))?;
    assert!(!logs.contains("中文"));
    assert_eq!(field(&out, "执行前的自动备份"), "编号 77");
    assert_eq!(field(&out, "注意"), "", "{out}");
    env.admin.query_drop("DROP TABLE shop.extra").await?;
    same(&original, &state(&mut env.admin, "shop").await?)?;
    Ok(())
}

/// 恢复为副本：原库的数据、字符集和事件都不变。
async fn copy(env: &mut Env, saved: &Saved) -> Result {
    let original = state(&mut env.admin, "shop").await?;
    let input = json!({"backup_id":1,"database":"副本 `x"});
    let (out, _) = env.ok("restore_preview", input.clone(), saved, None)?;
    assert!(out.get("backup_before").is_none(), "{out}");
    assert!(field(&out, "目标 副本 `x").contains("新建"));
    let (out, _) = env.ok("restore", input, saved, None)?;
    assert!(field(&out, "注意").contains("p 仍引用原库 shop"), "{out}");
    same(&original, &state(&mut env.admin, "shop").await?)?;
    let copied = snapshot(&mut env.admin, "副本 `x").await?;
    // 除事件停用外与原库一致，另有一项为库的字符集。
    assert_eq!(copied.len(), original.len() - 1);
    let differ: Vec<_> = copied
        .iter()
        .zip(&original)
        .filter(|(a, b)| a != b)
        .collect();
    let [(a, b)] = differ[..] else {
        return Err(format!("{differ:#?}").into());
    };
    assert_eq!(*a, b.replace("PRESERVE ENABLE", "PRESERVE DISABLE"));
    let same = env
        .number("SELECT COUNT(*) FROM information_schema.schemata WHERE schema_name IN ('shop','副本 `x') AND default_collation_name='utf8mb4_unicode_ci'")
        .await?;
    assert_eq!(same, 2);
    env.admin.query_drop("DROP DATABASE `副本 ``x`").await?;
    for bad in ["mysql", "SYS", "a/b", "x "] {
        env.refuse(
            "restore_preview",
            json!({"backup_id":1,"database":bad}),
            saved,
            "invalid_input",
        )?;
    }
    Ok(())
}

async fn definer(env: &mut Env, saved: &Saved) -> Result {
    let mut ghost = saved.clone();
    ghost.0["summary"]["definers"] = json!(["ghost@%", "root@localhost"]);
    let input = |d: &str| json!({"backup_id":1,"database":"own","definer":d});
    let (out, _) = env.ok("restore_preview", input("original"), &ghost, None)?;
    let note = field(&out, "注意");
    assert!(note.contains("ghost@%") && !note.contains("root@"), "{out}");
    let (out, _) = env.ok("restore_preview", input("current"), &ghost, None)?;
    assert!(!field(&out, "注意").contains("ghost"));
    for (d, expected) in [("current", "ops@%"), ("original", "root@%")] {
        env.ok("restore", input(d), saved, None)?;
        for (kind, column) in [
            ("views", "table_schema"),
            ("triggers", "trigger_schema"),
            ("events", "event_schema"),
            ("routines", "routine_schema"),
        ] {
            let found: Vec<String> = env
                .admin
                .query(format!(
                    "SELECT definer FROM information_schema.{kind} WHERE {column}='own'"
                ))
                .await?;
            assert!(
                !found.is_empty()
                    && found
                        .iter()
                        .all(|f| f == expected || f == "root@localhost" && d == "original"),
                "{kind}: {found:?}"
            );
        }
        env.admin.query_drop("DROP DATABASE own").await?;
    }
    Ok(())
}

async fn verify(env: &mut Env, saved: &Saved) -> Result {
    let original = state(&mut env.admin, "shop").await?;
    let input = json!({"backup_id":1});
    let (out, _) = env.ok("verify_backup", input.clone(), saved, None)?;
    assert_eq!(field(&out, "结论"), "可以恢复");
    assert!(field(&out, "已核对").contains("2 张表，"), "{out}");
    assert_eq!(field(&out, "临时库"), "已删除");
    // 行数或对象数与备份时不同，必须报告。
    for (pointer, text) in [
        ("/summary/databases/0/tables/0/rows", "行"),
        ("/summary/databases/0/triggers", "触发器"),
    ] {
        let mut wrong = saved.clone();
        *wrong.0.pointer_mut(pointer).ok_or("pointer")? = json!(99);
        let message = env.refuse("verify_backup", input.clone(), &wrong, "mismatch")?;
        assert!(
            message.contains(text) && message.contains("99"),
            "{message}"
        );
    }
    assert!(env.temporary().await?.is_empty());
    same(&original, &state(&mut env.admin, "shop").await?)?;
    Ok(())
}

/// 多库备份只能恢复到原库名，账号所在的系统库不恢复。
async fn several(env: &mut Env) -> Result {
    let saved = env.backup(
        "backup",
        json!({"databases":["shop","other"],"include_mysql":true}),
    )?;
    let named = json!({"backup_id":1,"database":"new"});
    assert!(
        env.refuse("restore", named, &saved, "invalid_input")?
            .contains("多个数据库")
    );
    let (out, _) = env.ok("verify_backup", json!({"backup_id":1}), &saved, None)?;
    assert!(field(&out, "已核对").contains("3 张表"), "{out}");
    let original = state(&mut env.admin, "shop").await?;
    env.admin
        .query_drop("CREATE USER later@'%'; DELETE FROM other.t; DELETE FROM shop.logs")
        .await?;
    let (out, _) = env.ok("restore", json!({"backup_id":1}), &saved, Some(&saved))?;
    assert!(field(&out, "目标").contains("other"));
    assert_eq!(env.number("SELECT COUNT(*) FROM other.t").await?, 2);
    assert_eq!(
        env.number("SELECT COUNT(*) FROM mysql.user WHERE user='later'")
            .await?,
        1
    );
    same(&original, &state(&mut env.admin, "shop").await?)?;
    let only = env.backup("backup", json!({"databases":["mysql"]}))?;
    env.refuse(
        "restore_preview",
        json!({"backup_id":1}),
        &only,
        "invalid_input",
    )?;
    Ok(())
}

/// 不完整的导出不得覆盖已有的表。
async fn partial(env: &mut Env) -> Result {
    let export = |extra: Value| {
        let mut v = json!({"database":"other","tables":["t"]});
        for (k, x) in extra.as_object().into_iter().flatten() {
            v[k] = x.clone();
        }
        v
    };
    let input = json!({"backup_id":1});
    for extra in [json!({"where":"id=1"}), json!({"content":"structure"})] {
        let saved = env.backup("export", export(extra.clone()))?;
        env.refuse("restore_preview", input.clone(), &saved, "invalid_input")?;
        let rows = i64::from(extra.get("where").is_some());
        env.ok(
            "restore",
            json!({"backup_id":1,"database":"part"}),
            &saved,
            None,
        )?;
        assert_eq!(env.number("SELECT COUNT(*) FROM part.t").await?, rows);
        env.ok("verify_backup", input.clone(), &saved, None)?;
        env.admin.query_drop("DROP DATABASE part").await?;
    }
    let saved = env.backup("export", export(json!({"content":"data"})))?;
    env.refuse(
        "restore",
        json!({"backup_id":1,"database":"part"}),
        &saved,
        "invalid_input",
    )?;
    env.refuse("verify_backup", input.clone(), &saved, "invalid_input")?;
    // 数据重复时中途失败，说明状态。
    let reply = env.run("restore", input, &saved, Some(&saved))?;
    let Err((e, _)) = reply else {
        return Err("duplicate restore succeeded".into());
    };
    let message = e["message"].to_string();
    assert!(
        message.contains("1062") && message.contains("不完整"),
        "{message}"
    );
    assert_eq!(env.number("SELECT COUNT(*) FROM other.t").await?, 2);
    Ok(())
}

async fn failures(env: &mut Env) -> Result {
    let input = json!({"backup_id":1,"database":"broken"});
    let one = summary(json!([{"name":"a","rows":1,"estimate":1}]));
    for (sql, reason, touched) in [
        (
            "CREATE TABLE a (id INT);\nINSERT INTO a VALUES ('private');\nBAD;\n",
            "restore_failed",
            true,
        ),
        (
            "CREATE TABLE a (id INT);\nUSE `shop`;\nDROP TABLE logs;\n",
            "unexpected_content",
            true,
        ),
        (
            "ALTER DATABASE `other` CHARACTER SET latin1;\n",
            "unexpected_content",
            false,
        ),
    ] {
        let saved = env.handmade(sql, one.clone())?;
        let message = env.refuse("restore", input.clone(), &saved, reason)?;
        // 同一块中的危险内容在发送前已被发现。
        if touched && reason == "restore_failed" {
            assert!(
                message.contains("不完整") && message.contains("第 "),
                "{message}"
            );
        }
        assert!(!message.contains("private"));
        env.admin.query_drop("DROP DATABASE broken").await?;
    }
    assert_eq!(env.number("SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='shop' AND table_name='logs'").await?, 1);
    // 压缩内容损坏。
    let saved = env.handmade(&"CREATE TABLE a (id INT);\n".repeat(2000), one)?;
    let path = saved.0["path"].as_str().ok_or("path")?;
    let bytes = fs::read(path)?;
    fs::write(path, &bytes[..bytes.len() - 12])?;
    env.refuse("verify_backup", json!({"backup_id":1}), &saved, "damaged")
        .or_else(|_| {
            // 重复建表的错误可能先于文件结尾出现。
            env.refuse(
                "verify_backup",
                json!({"backup_id":1}),
                &saved,
                "restore_failed",
            )
        })?;
    assert!(env.temporary().await?.is_empty());
    Ok(())
}

/// 取消后客户端与服务端会话都已结束，且密码不外露。
async fn cancel(env: &mut Env) -> Result {
    let slow = summary(json!([{"name":"a","rows":0,"estimate":0}]));
    let saved = env.handmade("CREATE TABLE a (id INT);\nSELECT SLEEP(300);\n", slow)?;
    let mark = env.tmp.path().display().to_string();
    for (action, input) in [
        ("restore", json!({"backup_id":1,"database":"stopped"})),
        ("verify_backup", json!({"backup_id":1})),
    ] {
        env.begin(action, input, &saved, None)?;
        let id = env.sleeping().await?;
        let sql = format!(
            "SELECT variable_value FROM performance_schema.variables_by_thread JOIN performance_schema.threads USING(thread_id) WHERE processlist_id={id} AND variable_name='lock_wait_timeout'"
        );
        let wait: Option<String> = env.admin.query_first(sql).await?;
        assert_eq!(wait.as_deref(), Some("300"));
        let ps = Command::new("ps")
            .args(["-axww", "-o", "command="])
            .output()?;
        let ps = String::from_utf8_lossy(&ps.stdout).into_owned();
        assert!(ps.contains("--defaults-file=") && !ps.contains("T016"));
        let start = Instant::now();
        env.plugin.cancel()?;
        let (out, logs) = env.plugin.end()?;
        assert!(matches!(out, Err(e) if e["code"] == -32001));
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(!env.alive(id).await?, "服务端会话仍在执行");
        let ps = Command::new("ps")
            .args(["-axww", "-o", "command="])
            .output()?;
        assert!(
            !String::from_utf8_lossy(&ps.stdout)
                .lines()
                .any(|l| l.contains("--defaults-file=") && l.contains(&mark))
        );
        if action == "restore" {
            assert!(logs.contains("stopped 已处于不完整状态"), "{logs}");
        }
    }
    assert!(env.temporary().await?.is_empty());
    env.admin.query_drop("DROP DATABASE stopped").await?;
    Ok(())
}

async fn import(env: &mut Env) -> Result {
    let dir = env.tmp.path().to_owned();
    let none = Saved(Value::Null);
    let _ = none;
    let write = |name: &str, text: &str| -> Result<PathBuf> {
        let path = dir.join(name);
        if name.ends_with(".gz") {
            gzip(&path, text)?;
        } else {
            fs::write(&path, text)?;
        }
        Ok(path)
    };
    let mark = dir.join("executed");
    let go = |env: &mut Env, action: &str, input: Value, before: Option<&Saved>| -> Result<Reply> {
        let extra = before.map_or(
            json!({}),
            |b| json!({"backup_before":{"id":77,"summary":b.0["summary"]}}),
        );
        env.plugin
            .begin_with(action, input, &env.c.clone(), extra)?;
        let (out, logs) = env.plugin.end()?;
        Ok(match out {
            Ok(v) => Ok((v, logs)),
            Err(e) => Err((e, logs)),
        })
    };
    let reason = |r: Reply| {
        r.err()
            .map(|(e, _)| e["data"]["reason"].clone())
            .unwrap_or_default()
    };
    // 客户端命令不会在本机执行。
    let shell = mark.display();
    for (i, command) in [
        format!("\\! touch {shell}"),
        format!("system touch {shell}"),
        format!("SELECT 1; \\! touch {shell}"),
        format!("\\T {shell}"),
        format!("tee {shell}"),
        format!("pager cat > {shell}\nSELECT 1;"),
        format!("DELIMITER ;;\nSELECT 1;;\n\\! touch {shell}"),
        format!("-- x\n\\! touch {shell}"),
    ]
    .iter()
    .enumerate()
    {
        let path = write(&format!("evil{i}.sql"), &format!("{command}\n"))?;
        let _ = go(env, "import", json!({"path":path,"database":"imp"}), None)?;
        assert!(!mark.exists(), "执行了 {command}");
    }
    let nested = write("nested.sql", "CREATE TABLE sourced (id INT);\n")?;
    let path = write("source.sql", &format!("source {}\n", nested.display()))?;
    let _ = go(env, "import", json!({"path":path,"database":"imp"}), None)?;
    let path = write(
        "infile.sql",
        &format!(
            "CREATE TABLE l (x TEXT);\nLOAD DATA LOCAL INFILE '{}' INTO TABLE l;\n",
            nested.display()
        ),
    )?;
    assert!(go(env, "import", json!({"path":path,"database":"imp"}), None)?.is_err());
    let sql = "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema='imp' AND table_name='sourced'";
    assert_eq!(env.number(sql).await?, 0);
    assert_eq!(env.number("SELECT COUNT(*) FROM imp.l").await?, 0);
    env.admin.query_drop("DROP DATABASE imp").await?;
    // 正常导入，含分隔符与中文，压缩与否均可。
    let text = "CREATE TABLE t (id INT PRIMARY KEY, n VARCHAR(20) CHARACTER SET utf8mb4);\r\nINSERT INTO t VALUES (1,'中文😀');\nDELIMITER //\nCREATE PROCEDURE q() BEGIN SELECT 1; SELECT 2; END//\nDELIMITER ;\nINSERT INTO t VALUES (2,'无换行')";
    for name in ["ok.sql", "ok.SQL.gz"] {
        let path = write(name, text)?;
        let input = json!({"path":path,"database":"imp"});
        let (out, _) =
            go(env, "import_preview", input.clone(), None)?.map_err(|(e, _)| e.to_string())?;
        assert!(
            out.get("backup_before").is_none() && field(&out, "开头内容").contains("中文"),
            "{out}"
        );
        go(env, "import", input.clone(), None)?.map_err(|(e, _)| e.to_string())?;
        assert_eq!(
            env.number("SELECT COUNT(*) FROM imp.t WHERE n IN ('中文😀','无换行')")
                .await?,
            2
        );
        // 再次导入会写入已有内容，须先备份。
        let (out, _) =
            go(env, "import_preview", input.clone(), None)?.map_err(|(e, _)| e.to_string())?;
        assert_eq!(out["backup_before"]["input"]["databases"], json!(["imp"]));
        assert_eq!(reason(go(env, "import", input.clone(), None)?), "changed");
        let saved = env.backup("backup", json!({"databases":["imp"]}))?;
        let Err((e, _)) = go(env, "import", input, Some(&saved))? else {
            return Err("duplicate import succeeded".into());
        };
        assert!(e["message"].to_string().contains("1050"), "{e}");
        env.admin.query_drop("DROP DATABASE imp").await?;
    }
    // 文件指明的库同样需要备份。
    let path = write(
        "named.sql",
        "USE other;\nINSERT INTO shop.logs VALUES (5,5);\n",
    )?;
    let (out, _) =
        go(env, "import_preview", json!({"path":path}), None)?.map_err(|(e, _)| e.to_string())?;
    assert_eq!(
        out["backup_before"]["input"]["databases"],
        json!(["other", "shop"])
    );
    for (name, text, input) in [
        ("loose.sql", "INSERT INTO t VALUES (1)", json!({})),
        (
            "system.sql",
            "DROP TABLE mysql.user;",
            json!({"database":"imp"}),
        ),
        ("empty.sql", "", json!({"database":"imp"})),
        ("notes.txt", "SELECT 1", json!({"database":"imp"})),
    ] {
        let mut input = input;
        input["path"] = json!(write(name, text)?);
        assert_eq!(
            reason(go(env, "import_preview", input, None)?),
            "invalid_input",
            "{name}"
        );
    }
    fs::create_dir(dir.join("dir.sql"))?;
    for (path, expected) in [
        ("relative.sql".into(), "invalid_input"),
        (dir.join("dir.sql"), "read_failed"),
        (dir.join("none.sql"), "read_failed"),
    ] {
        assert_eq!(
            reason(go(
                env,
                "import_preview",
                json!({"path":path,"database":"imp"}),
                None
            )?),
            expected
        );
    }
    Ok(())
}

/// 崩溃遗留的临时库在下次验证时删除，他人的同类库不动。
async fn crash(env: &mut Env, saved: &Saved) -> Result {
    let slow = summary(json!([]));
    let made = env.handmade("SELECT SLEEP(300);\n", slow)?;
    env.begin("verify_backup", json!({"backup_id":1}), &made, None)?;
    let id = env.sleeping().await?;
    env.plugin.child.kill()?;
    env.plugin.child.wait()?;
    env.admin.query_drop(format!("KILL {id}")).await?;
    assert_eq!(env.temporary().await?.len(), 1);
    env.admin
        .query_drop("CREATE DATABASE custos_verify_someone")
        .await?;
    env.plugin = Plugin::start_in(&env.tmp.path().join("data"), &[])?;
    let (_, logs) = env.ok("verify_backup", json!({"backup_id":1}), saved, None)?;
    assert!(logs.contains("已删除上次中断遗留的临时库"), "{logs}");
    assert!(logs.contains("custos_verify_someone"));
    assert_eq!(env.temporary().await?, ["custos_verify_someone"]);
    assert_eq!(fs::read_dir(env.tmp.path().join("data/verify"))?.count(), 0);
    let _ = env.server.port;
    Ok(())
}
