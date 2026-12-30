//! 对真实服务端运行每个动作。设置 CUSTOS_TEST_MYSQLD 可指定版本。
use custos_test_mysql::{Certs, Result, Server, Template, find};
use mysql_async::{Conn, OptsBuilder, prelude::Queryable};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

const PASSWORD: &str = "T016-私密'\"\\pass";
const WRONG: &str = "T016-wrong-secret";
const LIMIT: Duration = Duration::from_secs(30);

struct Plugin {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    next: u64,
    live: bool,
}

impl Drop for Plugin {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

type Outcome = std::result::Result<Value, Value>;

impl Plugin {
    fn start() -> Result<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_custos-mysql"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (tx, lines) = mpsc::channel();
        let stdout = child.stdout.take().ok_or("stdout")?;
        let stderr = child.stderr.take().ok_or("stderr")?;
        let copy = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
                let _ = tx.send(line);
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(|l| l.ok()) {
                let _ = copy.send(json!({"stderr":line}).to_string());
            }
        });
        let stdin = child.stdin.take().ok_or("stdin")?;
        let mut p = Self {
            child,
            stdin,
            lines,
            next: 1,
            live: false,
        };
        p.send(json!({"id":1,"method":"initialize","params":{"protocol_versions":[0],"core_version":"0","data_dir":".","locale":"zh-CN"}}))?;
        assert_eq!(p.read()?["result"]["plugin"]["id"], "custos.mysql");
        Ok(p)
    }
    fn send(&mut self, mut m: Value) -> Result {
        m["jsonrpc"] = json!("2.0");
        Ok(writeln!(self.stdin, "{m}")?)
    }
    fn read(&self) -> Result<Value> {
        let line = self.lines.recv_timeout(LIMIT)?;
        for secret in [PASSWORD, WRONG] {
            let encoded = serde_json::to_string(secret)?;
            assert!(!line.contains(encoded.trim_matches('"')), "密码泄漏");
        }
        let value: Value = serde_json::from_str(&line)?;
        assert!(value["stderr"].is_null(), "{line}");
        Ok(value)
    }
    fn task_id(&self) -> String {
        if self.live {
            format!("view-{}", self.next)
        } else {
            self.next.to_string()
        }
    }
    fn begin(&mut self, action: &str, input: Value, connection: &Value) -> Result {
        self.next += 1;
        let id = self.next;
        self.send(json!({"id":id,"method":"action.invoke","params":{"action":action,"input":input,"task_id":self.task_id(),"connection":connection}}))
    }
    fn end(&mut self) -> Result<(Outcome, String)> {
        let mut logs = String::new();
        loop {
            let m = self.read()?;
            if m["id"] == self.next {
                let outcome = match m.get("result") {
                    Some(r) => Ok(r["output"].clone()),
                    None => Err(m["error"].clone()),
                };
                return Ok((outcome, logs));
            }
            logs += m["params"]["message"].as_str().unwrap_or_default();
            logs.push('\n');
        }
    }
    fn call(&mut self, action: &str, input: Value, connection: &Value) -> Result<Outcome> {
        self.begin(action, input, connection)?;
        Ok(self.end()?.0)
    }
    fn ok(&mut self, action: &str, input: Value, connection: &Value) -> Result<Value> {
        self.call(action, input, connection)?
            .map_err(|e| format!("{action}: {e}").into())
    }
    fn fail(&mut self, action: &str, input: Value, connection: &Value, reason: &str) -> Result {
        match self.call(action, input, connection)? {
            Err(e) if e["data"]["reason"] == reason => Ok(()),
            other => Err(format!("{action}: expected {reason}, got {other:?}").into()),
        }
    }
}

fn connection(port: u16, user: &str, password: &str, tls: &str) -> Value {
    json!({"id":1,"name":"t","config":{"host":"127.0.0.1","port":port,"user":user,"tls":tls},
        "secrets":{"password":password},"staged":null})
}

/// 键值结果中某一项的内容。
fn field(output: &Value, label: &str) -> String {
    let items = output["items"].as_array().into_iter().flatten();
    items
        .filter(|i| i["label"] == label)
        .map(|i| {
            i["value"]
                .as_str()
                .map_or(i["value"].to_string(), str::to_owned)
        })
        .collect()
}

async fn connect(port: u16, user: &str, password: &str) -> Result<Conn> {
    let opts = OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(port)
        .prefer_socket(false)
        .user(Some(user))
        .pass(Some(password));
    Ok(Conn::new(opts).await?)
}

/// 反复查询直到满足条件。
async fn until(conn: &mut Conn, sql: &str) -> Result {
    let deadline = Instant::now() + LIMIT;
    while conn.query_first::<u64, _>(sql).await?.unwrap_or(0) == 0 {
        if Instant::now() > deadline {
            return Err(format!("timeout: {sql}").into());
        }
        // innodb_trx 有 0.1 秒缓存，间隔更短的查询会一直读到旧内容。
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    Ok(())
}

struct Env {
    plugin: Plugin,
    secure: Server,
    plain: Server,
    certs: Certs,
    admin: Conn,
    version: String,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_server() -> Result {
    let Some(program) = find(1) else {
        return Ok(());
    };
    let template = Template::new(program)?;
    let certs = Certs::new()?;
    // 8.4 默认停用该认证方式，旧版本忽略此选项。
    let args = ["--loose-mysql-native-password=ON", "--server-id=1"];
    let secure = template.start(Some(&certs), &args)?;
    let plain = template.start(None, &args)?;
    let mut version = String::new();
    for port in [plain.port, secure.port] {
        let mut admin = connect(port, "root", "").await?;
        version = admin
            .query_first("SELECT VERSION()")
            .await?
            .ok_or("version")?;
        for (user, plugin) in [
            ("ops", "mysql_native_password"),
            ("limited", "mysql_native_password"),
            ("sha2", "caching_sha2_password"),
        ] {
            if plugin.starts_with("caching") && version.starts_with("5.7") {
                continue;
            }
            // 每次使用独立语句，密码经参数绑定不可用，因此转义。
            let escaped = PASSWORD.replace('\\', "\\\\").replace('\'', "\\'");
            admin
                .query_drop(format!(
                    "CREATE USER {user}@'%' IDENTIFIED WITH {plugin} BY '{escaped}'"
                ))
                .await?;
        }
        admin
            .query_drop("GRANT ALL ON *.* TO ops@'%' WITH GRANT OPTION")
            .await?;
        admin.query_drop("CREATE DATABASE shop").await?;
        admin
            .query_drop("CREATE TABLE shop.orders (id INT PRIMARY KEY, n INT) ENGINE=InnoDB")
            .await?;
        admin
            .query_drop("INSERT INTO shop.orders VALUES (1,0),(2,0)")
            .await?;
        admin.disconnect().await?;
    }
    eprintln!("testing against {version}");
    let mut env = Env {
        plugin: Plugin::start()?,
        admin: connect(secure.port, "ops", PASSWORD).await?,
        secure,
        plain,
        certs,
        version,
    };
    login(&mut env)?;
    failures(&mut env).await?;
    overview(&mut env).await?;
    sessions(&mut env).await?;
    locks(&mut env).await?;
    kill(&mut env).await?;
    cancel(&mut env).await?;
    unavailable_sizes(&mut env).await?;
    retained(&mut env).await
}

fn login(env: &mut Env) -> Result {
    let p = &mut env.plugin;
    let mut users = vec!["ops"];
    if !env.version.starts_with("5.7") {
        users.push("sha2");
    }
    for user in users {
        // 明文连接首次登录时，caching_sha2_password 须经公钥交换。
        for tls in ["disabled", "preferred"] {
            let out = p.ok(
                "test_connection",
                json!({}),
                &connection(env.plain.port, user, PASSWORD, tls),
            )?;
            assert!(field(&out, "加密").starts_with("未加密"), "{out}");
            assert_eq!(field(&out, "加密").contains("退回明文"), tls == "preferred");
            assert!(field(&out, "版本").starts_with(&env.version));
            assert!(field(&out, "登录账号").starts_with(user));
        }
        for tls in ["required", "verify"] {
            // 不支持 TLS 时绝不退回明文。
            let c = connection(env.plain.port, user, PASSWORD, tls);
            p.fail("test_connection", json!({}), &c, "tls_unsupported")?;
        }
        for tls in ["preferred", "required"] {
            let c = connection(env.secure.port, user, PASSWORD, tls);
            let out = p.ok("test_connection", json!({}), &c)?;
            assert!(field(&out, "加密").contains("未校验"), "{out}");
            assert!(field(&out, "加密").contains("TLSv1."), "{out}");
        }
        let mut c = connection(env.secure.port, user, PASSWORD, "verify");
        p.fail("test_connection", json!({}), &c, "cert_untrusted")?;
        c["config"]["ca_file"] = json!(env.certs.path("ca.pem"));
        for host in ["127.0.0.1", "localhost"] {
            c["config"]["host"] = json!(host);
            let out = p.ok("test_connection", json!({}), &c)?;
            assert!(field(&out, "加密").contains("校验通过"), "{out}");
        }
        // 证书只签发给 127.0.0.1 与 localhost。
        c["config"]["host"] = json!("127.0.0.2");
        if std::net::TcpStream::connect(("127.0.0.2", env.secure.port)).is_ok() {
            p.fail("test_connection", json!({}), &c, "cert_name")?;
        }
        c["config"]["host"] = json!("127.0.0.1");
        for (file, content) in [
            ("missing.pem", None),
            ("bad.pem", Some("not a certificate")),
        ] {
            let path = env.certs.path(file);
            if let Some(content) = content {
                std::fs::write(&path, content)?;
            }
            c["config"]["ca_file"] = json!(path);
            p.fail("test_connection", json!({}), &c, "ca_invalid")?;
        }
    }
    Ok(())
}

async fn failures(env: &mut Env) -> Result {
    let p = &mut env.plugin;
    let port = env.secure.port;
    let good = connection(port, "ops", PASSWORD, "preferred");
    let wrong = connection(port, "ops", WRONG, "preferred");
    p.fail("test_connection", json!({}), &wrong, "auth_failed")?;
    // 账号不存在时，8.0 起会随机伪装认证方式，两种结果都须提示检查用户名。
    for user in ["nobody", "nobody2", "nobody3", "nobody4"] {
        let c = connection(port, user, WRONG, "preferred");
        let error = p.call("test_connection", json!({}), &c)?.err();
        let error = error.ok_or("unknown user accepted")?;
        assert_eq!(error["code"], -32004);
        assert!(error["message"].to_string().contains("用户名"), "{error}");
    }
    let mut c = good.clone();
    c["config"]["host"] = json!("no-such-host.invalid");
    p.fail("test_connection", json!({}), &c, "dns_failed")?;
    // 占用后释放的端口没有服务。
    let free = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    c = connection(free, "ops", PASSWORD, "preferred");
    p.fail("test_connection", json!({}), &c, "refused")?;
    // 接受连接但从不回应的服务，须在时限内结束。
    let silent = std::net::TcpListener::bind("127.0.0.1:0")?;
    c = connection(silent.local_addr()?.port(), "ops", PASSWORD, "preferred");
    p.fail("test_connection", json!({}), &c, "connect_timeout")?;
    env.admin
        .query_drop("CREATE USER expired@'%' PASSWORD EXPIRE")
        .await?;
    c = connection(port, "expired", "", "preferred");
    p.fail("test_connection", json!({}), &c, "password_expired")?;
    env.admin
        .query_drop("CREATE USER locked@'%' ACCOUNT LOCK")
        .await?;
    c = connection(port, "locked", "", "preferred");
    p.fail("test_connection", json!({}), &c, "account_locked")?;
    Ok(())
}

async fn overview(env: &mut Env) -> Result {
    let p = &mut env.plugin;
    let c = connection(env.secure.port, "ops", PASSWORD, "preferred");
    let out = p.ok("overview", json!({}), &c)?;
    assert!(field(&out, "连接数").contains(" / "), "{out}");
    assert!(field(&out, "缓冲池命中率").contains('%'), "{out}");
    assert_eq!(field(&out, "缓冲池大小"), "64.0 MiB");
    assert_eq!(field(&out, "复制状态"), "未配置为从库");
    assert!(field(&out, "数据库 shop").contains("1 张表"), "{out}");
    // 指向一个主库但不启动复制，检查各版本不同的列名。
    let mut admin = connect(env.plain.port, "root", "").await?;
    admin
        .query_drop(if env.version.starts_with("5.7") {
            "CHANGE MASTER TO MASTER_HOST='source.test'"
        } else {
            "CHANGE REPLICATION SOURCE TO SOURCE_HOST='source.test'"
        })
        .await?;
    let plain = connection(env.plain.port, "ops", PASSWORD, "disabled");
    let out = p.ok("overview", json!({}), &plain)?;
    assert_eq!(
        field(&out, "复制状态"),
        "主库 source.test，接收线程 No，执行线程 No，延迟 未知"
    );
    // 单项权限不足不影响其余部分。
    let c = connection(env.secure.port, "limited", PASSWORD, "preferred");
    let out = p.ok("overview", json!({}), &c)?;
    assert!(
        field(&out, "复制状态").contains("REPLICATION CLIENT"),
        "{out}"
    );
    assert!(field(&out, "连接数").contains(" / "), "{out}");
    assert!(!field(&out, "数据库").is_empty(), "{out}");
    Ok(())
}

fn rows(output: &Value) -> Vec<Value> {
    output["rows"].as_array().cloned().unwrap_or_default()
}

async fn sessions(env: &mut Env) -> Result {
    let mut busy = connect(env.secure.port, "ops", PASSWORD).await?;
    let id = busy.id();
    // 多字节字符按字符截断；非 UTF-8 字节不能使动作失败。
    let mut sql = format!("SELECT /*{}", "数".repeat(300)).into_bytes();
    sql.extend_from_slice(b"\xff\xfe*/ SLEEP(60)");
    let task = tokio::spawn(async move {
        let _ = busy.query_drop(sql).await;
    });
    until(
        &mut env.admin,
        &format!("SELECT COUNT(*) FROM information_schema.processlist WHERE id={id} AND state='User sleep'"),
    )
    .await?;
    let c = connection(env.secure.port, "ops", PASSWORD, "preferred");
    env.plugin
        .begin("sessions", json!({"user":"ops","include_idle":false}), &c)?;
    let (out, logs) = env.plugin.end()?;
    let out = out.map_err(|e| e.to_string())?;
    let found = rows(&out);
    assert_eq!(found.len(), 1, "{out}");
    assert_eq!(found[0]["id"], id);
    let text = found[0]["statement"].as_str().ok_or("statement")?;
    assert_eq!(text.chars().count(), 202);
    assert!(text.starts_with("SELECT /*数") && text.ends_with("数 …"));
    assert_eq!(found[0]["truncated"], true);
    // 允许输出查询模板，禁止会话语句、绑定值和返回数据。
    assert!(
        logs.contains("SELECT id,user,host")
            && logs.contains("user=?")
            && logs.contains(" 行，")
            && logs.contains(" ms")
    );
    for private in ["SELECT /*", "数数", "SLEEP(60)", "ops"] {
        assert!(!logs.contains(private), "会话内容或参数写入了日志");
    }
    for (input, hit) in [
        (json!({"min_seconds":100000}), false),
        (json!({"database":"shop"}), false),
        (json!({"user":"ops' OR '1'='1"}), false),
        (json!({}), true),
    ] {
        let out = env.plugin.ok("sessions", input, &c)?;
        assert_eq!(rows(&out).iter().any(|r| r["id"] == id), hit);
    }
    let out = env.plugin.ok("sessions", json!({"limit":1}), &c)?;
    assert_eq!(rows(&out).len(), 1);
    assert!(out["notes"].to_string().contains("只显示 1 条"));
    assert!(!out["notes"].to_string().contains("PROCESS"));
    let c = connection(env.secure.port, "limited", PASSWORD, "preferred");
    let out = env.plugin.ok("sessions", json!({}), &c)?;
    assert!(rows(&out).is_empty());
    assert!(out["notes"].to_string().contains("PROCESS"));
    env.admin.query_drop(format!("KILL {id}")).await?;
    task.await?;
    Ok(())
}

async fn locks(env: &mut Env) -> Result {
    let c = connection(env.secure.port, "ops", PASSWORD, "preferred");
    let out = env.plugin.ok("locks", json!({}), &c)?;
    assert!(rows(&out).is_empty());
    let mut idle = Vec::new();
    for _ in 0..4 {
        idle.push(connect(env.secure.port, "ops", PASSWORD).await?);
    }
    let mut holder = connect(env.secure.port, "ops", PASSWORD).await?;
    holder.query_drop("BEGIN").await?;
    holder
        .query_drop("UPDATE shop.orders SET n=1 WHERE id=1")
        .await?;
    let mut waiter = connect(env.secure.port, "ops", PASSWORD).await?;
    let (blocking, waiting) = (holder.id(), waiter.id());
    let task = tokio::spawn(async move {
        waiter
            .query_drop("UPDATE shop.orders SET n=2 WHERE id=1")
            .await
    });
    until(
        &mut env.admin,
        "SELECT COUNT(*) FROM information_schema.innodb_trx WHERE trx_state='LOCK WAIT'",
    )
    .await?;
    let out = env.plugin.ok("locks", json!({}), &c)?;
    let found = rows(&out);
    assert_eq!(found.len(), 1, "{out}");
    assert_eq!(found[0]["kind"], "行锁");
    assert_eq!(found[0]["waiting_id"], waiting);
    assert_eq!(found[0]["blocking_id"], blocking);
    assert_eq!(found[0]["blocking_user"], "ops");
    assert_eq!(found[0]["object"], "shop.orders");
    let sessions = env.plugin.ok("sessions", json!({}), &c)?;
    let list = rows(&sessions);
    let parent = list
        .iter()
        .position(|r| r["id"] == blocking)
        .ok_or("missing blocker")?;
    let child = list
        .iter()
        .position(|r| r["id"] == waiting)
        .ok_or("missing waiter")?;
    assert!(parent < child);
    assert_eq!(list[parent]["command"], "Sleep");
    for input in [
        json!({"limit":2}),
        json!({"limit":1,"include_idle":false,"user":"missing","database":"absent","min_seconds":99999}),
    ] {
        let filtered = env.plugin.ok("sessions", input, &c)?;
        let shown = rows(&filtered);
        assert_eq!(shown[0]["id"], blocking);
        assert_eq!(shown[1]["id"], waiting);
        assert_eq!(shown[1]["level"], 1);
        assert_eq!(filtered["metrics"][0], sessions["metrics"][0]);
        assert!(
            filtered["metrics"][0]["value"]
                .as_u64()
                .is_some_and(|v| v >= 8)
        );
        assert_eq!(filtered["metrics"][2]["value"], 1);
        assert_eq!(filtered["columns"][5]["format"], "duration");
    }
    assert_eq!(list[parent]["level"], 0);
    assert_eq!(list[child]["level"], 1);
    assert_eq!(list[child]["tones"]["state"], "warn");
    assert!(found[0]["statement"].to_string().contains("UPDATE"));
    let limited = connection(env.secure.port, "limited", PASSWORD, "preferred");
    let denied = env.plugin.ok("locks", json!({}), &limited)?;
    assert_eq!(denied["metrics"][0]["value"], "未知");
    assert!(denied["notes"].to_string().contains("PROCESS"), "{denied}");
    holder.query_drop("ROLLBACK").await?;
    task.await??;

    // 未提交的读事务阻塞表结构变更。
    holder.query_drop("BEGIN").await?;
    holder.query_drop("SELECT * FROM shop.orders").await?;
    let mut waiter = connect(env.secure.port, "ops", PASSWORD).await?;
    let waiting = waiter.id();
    let task = tokio::spawn(async move {
        waiter
            .query_drop("ALTER TABLE shop.orders ADD COLUMN extra INT")
            .await
    });
    until(
        &mut env.admin,
        "SELECT COUNT(*) FROM information_schema.processlist WHERE state='Waiting for table metadata lock'",
    )
    .await?;
    let out = env.plugin.ok("locks", json!({}), &c)?;
    if env.version.starts_with("5.7") {
        assert!(out["notes"].to_string().contains("不支持"), "{out}");
    } else {
        assert!(
            rows(&out).iter().any(|r| r["kind"] == "元数据锁"
                && r["waiting_id"] == waiting
                && r["blocking_id"] == blocking),
            "{out}"
        );
    }
    holder.query_drop("ROLLBACK").await?;
    task.await??;
    holder.disconnect().await?;
    Ok(())
}

async fn kill(env: &mut Env) -> Result {
    let c = connection(env.secure.port, "ops", PASSWORD, "preferred");
    let mut victim = connect(env.secure.port, "ops", PASSWORD).await?;
    victim.query_drop("BEGIN").await?;
    victim
        .query_drop("UPDATE shop.orders SET n=9 WHERE id=2")
        .await?;
    let id = victim.id();
    let out = env.plugin.ok("sessions", json!({}), &c)?;
    let list = rows(&out);
    let row = list.iter().find(|r| r["id"] == id).ok_or("victim")?;
    let host = row["host"].clone();
    let input =
        |id: u32, user: &str, host: &Value| json!({"session_id":id,"user":user,"host":host});
    let good = input(id, "ops", &host);
    // 会话列表的行可直接进入终止会话，参数须与核对规则一致。
    assert_eq!(row["actions"], json!([{"id":"kill_session","input":good}]));
    for action in ["kill_session_preview", "kill_session"] {
        for (bad, reason) in [
            (input(id, "root", &host), "session_changed"),
            (input(id, "ops", &json!("127.0.0.1:1")), "session_changed"),
            (input(4_000_000_000, "ops", &host), "session_missing"),
        ] {
            env.plugin.fail(action, bad, &c, reason)?;
        }
    }
    let daemon: Option<u32> = env
        .admin
        .query_first("SELECT id FROM information_schema.processlist WHERE user='event_scheduler'")
        .await?;
    if let Some(daemon) = daemon {
        let bad = input(daemon, "event_scheduler", &json!("localhost"));
        env.plugin
            .fail("kill_session", bad, &c, "session_protected")?;
    }
    let out = env.plugin.ok("kill_session_preview", good.clone(), &c)?;
    assert_eq!(field(&out, "会话编号"), id.to_string());
    assert_eq!(out["command"], format!("KILL CONNECTION {id};"));
    assert!(
        field(&out, "未提交的事务").contains("已修改约 1 行"),
        "{out}"
    );
    // 预览与各种拒绝都没有影响该会话。
    victim.query_drop("SELECT 1").await?;

    // 能看到会话但没有终止权限。
    env.admin
        .query_drop("GRANT PROCESS ON *.* TO limited@'%'")
        .await?;
    let limited = connection(env.secure.port, "limited", PASSWORD, "preferred");
    env.plugin
        .fail("kill_session", good.clone(), &limited, "permission_denied")?;
    victim.query_drop("SELECT 1").await?;

    let out = env.plugin.ok("kill_session", good.clone(), &c)?;
    assert_eq!(field(&out, "结果"), "已终止");
    assert!(victim.query_drop("SELECT 1").await.is_err());
    let n: Option<u32> = env
        .admin
        .query_first("SELECT n FROM shop.orders WHERE id=2")
        .await?;
    assert_eq!(n, Some(0));
    env.plugin.fail("kill_session", good, &c, "session_missing")
}

async fn cancel(env: &mut Env) -> Result {
    env.plugin.live = true;
    let saved = connection(env.secure.port, "ops", PASSWORD, "preferred");
    env.plugin.ok("sessions", json!({}), &saved)?;
    // 取消正在等待的登录，须立即结束；插件仍可继续使用。
    let silent = std::net::TcpListener::bind("127.0.0.1:0")?;
    let c = connection(silent.local_addr()?.port(), "ops", PASSWORD, "preferred");
    env.plugin.begin("overview", json!({}), &c)?;
    let (_socket, _) = silent.accept()?;
    let start = Instant::now();
    let id = env.plugin.task_id();
    env.plugin
        .send(json!({"method":"action.cancel","params":{"task_id":id}}))?;
    let error = env.plugin.end()?.0.err().ok_or("not cancelled")?;
    assert_eq!(error["code"], -32001);
    assert!(start.elapsed() < Duration::from_secs(5));
    let c = connection(env.secure.port, "ops", PASSWORD, "preferred");
    env.plugin.ok("test_connection", json!({}), &c)?;
    // 同一编号换了配置并取消，旧连接和登录中的连接都不能保留。
    until(
        &mut env.admin,
        "SELECT COUNT(*)=1 FROM information_schema.processlist WHERE user IN ('ops','limited','sha2')",
    )
    .await
}

// 限制并发登录，让单独的统计连接失败。解除限制后仍应复用失败记录。
async fn unavailable_sizes(env: &mut Env) -> Result {
    let c = connection(env.plain.port, "limited", PASSWORD, "disabled");
    let mut admin = connect(env.plain.port, "root", "").await?;
    admin
        .query_drop("ALTER USER limited@'%' WITH MAX_USER_CONNECTIONS 1")
        .await?;
    let p = &mut env.plugin;
    p.live = true;
    let out = p.ok("overview", json!({}), &c)?;
    assert_eq!(field(&out, "数据库大小"), "统计中");
    let deadline = Instant::now() + LIMIT;
    let mut poll = tokio::time::interval(Duration::from_millis(100));
    loop {
        poll.tick().await;
        let out = p.ok("overview", json!({}), &c)?;
        assert!(field(&out, "连接数").contains(" / "));
        if field(&out, "数据库大小").contains("统计失败") {
            break;
        }
        assert!(Instant::now() < deadline, "{out}");
    }
    admin
        .query_drop("ALTER USER limited@'%' WITH MAX_USER_CONNECTIONS 0")
        .await?;
    let cached = p.ok("overview", json!({}), &c)?;
    assert!(field(&cached, "数据库大小").contains("统计失败"));
    Ok(())
}

async fn retained(env: &mut Env) -> Result {
    let c = connection(env.secure.port, "ops", PASSWORD, "preferred");
    let p = &mut env.plugin;
    let sql = format!(
        "SELECT id FROM information_schema.processlist WHERE user='ops' AND id<>{}",
        env.admin.id()
    );
    p.live = true;
    let pending = p.ok("overview", json!({}), &c)?;
    assert_eq!(field(&pending, "数据库大小"), "统计中");
    assert!(!field(&pending, "连接数").is_empty());
    let mut poll = tokio::time::interval(Duration::from_millis(100));
    let deadline = Instant::now() + LIMIT;
    loop {
        poll.tick().await;
        let out = p.ok("overview", json!({}), &c)?;
        if !field(&out, "大小统计时间").is_empty() {
            assert!(field(&out, "数据库 shop").contains("1 张表"));
            break;
        }
        assert!(Instant::now() < deadline, "{out}");
    }
    env.admin
        .query_drop("CREATE TABLE shop.extra(n int)")
        .await?;
    p.live = false;
    let fresh = p.ok("overview", json!({}), &c)?;
    assert!(field(&fresh, "数据库 shop").contains("2 张表"));
    p.live = true;
    let cached = p.ok("overview", json!({}), &c)?;
    assert!(field(&cached, "数据库 shop").contains("1 张表"));
    for first in [true, false] {
        p.begin("sessions", json!({}), &c)?;
        let (out, logs) = p.end()?;
        assert!(out.is_ok());
        assert_eq!(logs.contains("user_privileges"), first);
        assert_eq!(logs.contains("setup_instruments"), first);
        assert!(!logs.contains("JOIN information_schema.innodb_trx"));
        assert!(!logs.contains("JOIN performance_schema.metadata_locks"));
    }
    let first: u32 = env.admin.query_first(&sql).await?.ok_or("not retained")?;
    let mut another = c.clone();
    another["id"] = json!(2);
    p.ok("locks", json!({}), &another)?;
    let out = p.ok("sessions", json!({"user":"ops"}), &c)?;
    assert_eq!(rows(&out).len(), 1);
    assert_eq!(rows(&out)[0]["id"], env.admin.id());
    p.live = false;
    let out = p.ok("sessions", json!({"user":"ops"}), &c)?;
    assert_eq!(rows(&out).len(), 1);
    assert_eq!(rows(&out)[0]["id"], env.admin.id());
    p.live = true;
    let ids: Vec<u32> = env.admin.query(&sql).await?;
    assert!(ids.len() == 2 && ids.contains(&first));
    env.admin
        .query_drop(format!("KILL CONNECTION {first}"))
        .await?;
    p.ok("sessions", json!({}), &c)?;
    let new: Vec<u32> = env.admin.query(&sql).await?;
    assert!(new.len() == 2 && !new.contains(&first));
    let mut wrong = c.clone();
    wrong["secrets"]["password"] = json!(WRONG);
    p.fail("overview", json!({}), &wrong, "auth_failed")?;
    p.ok("overview", json!({}), &c)?;
    let start = Instant::now();
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    loop {
        poll.tick().await;
        if env.admin.query_first::<u32, _>(&sql).await?.is_none() {
            break;
        }
        if start.elapsed() > Duration::from_secs(45) {
            return Err("idle connections leaked".into());
        }
    }
    assert!(start.elapsed() >= Duration::from_secs(29));
    Ok(())
}
