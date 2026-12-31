#![allow(
    dead_code,
    reason = "Each integration test binary uses a different subset of shared helpers"
)]
use custos_test_mysql::Result;
use mysql_async::{Conn, OptsBuilder, Row, prelude::Queryable};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

pub const PASSWORD: &str = "T016-私密'\"\\pass";
pub const WRONG: &str = "T016-wrong-secret";
pub const LIMIT: Duration = Duration::from_secs(30);

pub struct Plugin {
    pub child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    next: u64,
    pub live: bool,
}

impl Drop for Plugin {
    fn drop(&mut self) {
        let _ = self.send(json!({"id":0,"method":"shutdown","params":{}}));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub type Outcome = std::result::Result<Value, Value>;

impl Plugin {
    pub fn start() -> Result<Self> {
        Self::start_in(&std::env::temp_dir(), &[])
    }
    pub fn start_in(data: &Path, env: &[(&str, &str)]) -> Result<Self> {
        let mut child = Command::new(env!("CARGO_BIN_EXE_custos-mysql"))
            .envs(env.iter().copied())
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
        p.send(json!({"id":1,"method":"initialize","params":{"protocol_versions":[0],"core_version":"0","data_dir":data,"locale":"zh-CN"}}))?;
        assert_eq!(p.read()?["result"]["plugin"]["id"], "custos.mysql");
        Ok(p)
    }
    pub fn send(&mut self, mut m: Value) -> Result {
        m["jsonrpc"] = json!("2.0");
        Ok(writeln!(self.stdin, "{m}")?)
    }
    pub fn read(&self) -> Result<Value> {
        let line = self.lines.recv_timeout(LIMIT)?;
        for secret in [PASSWORD, WRONG] {
            let encoded = serde_json::to_string(secret)?;
            assert!(!line.contains(encoded.trim_matches('"')), "密码泄漏");
        }
        let value: Value = serde_json::from_str(&line)?;
        assert!(value["stderr"].is_null(), "{line}");
        Ok(value)
    }
    pub fn task_id(&self) -> String {
        if self.live {
            format!("view-{}", self.next)
        } else {
            self.next.to_string()
        }
    }
    pub fn begin(&mut self, action: &str, input: Value, connection: &Value) -> Result {
        self.begin_in(action, input, connection, None)
    }
    pub fn begin_in(
        &mut self,
        action: &str,
        input: Value,
        connection: &Value,
        workspace: Option<&Path>,
    ) -> Result {
        self.begin_with(action, input, connection, json!({"workspace":workspace}))
    }
    pub fn begin_with(
        &mut self,
        action: &str,
        input: Value,
        connection: &Value,
        extra: Value,
    ) -> Result {
        self.next += 1;
        let id = self.next;
        let mut params =
            json!({"action":action,"input":input,"task_id":self.task_id(),"connection":connection});
        for (k, v) in extra.as_object().into_iter().flatten() {
            params[k] = v.clone();
        }
        self.send(json!({"id":id,"method":"action.invoke","params":params}))
    }
    pub fn cancel(&mut self) -> Result {
        let id = self.task_id();
        self.send(json!({"method":"action.cancel","params":{"task_id":id}}))
    }
    pub fn end(&mut self) -> Result<(Outcome, String)> {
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
    pub fn call(&mut self, action: &str, input: Value, connection: &Value) -> Result<Outcome> {
        self.begin(action, input, connection)?;
        Ok(self.end()?.0)
    }
    pub fn ok(&mut self, action: &str, input: Value, connection: &Value) -> Result<Value> {
        self.call(action, input, connection)?
            .map_err(|e| format!("{action}: {e}").into())
    }
    pub fn fail(&mut self, action: &str, input: Value, connection: &Value, reason: &str) -> Result {
        match self.call(action, input, connection)? {
            Err(e) if e["data"]["reason"] == reason => Ok(()),
            other => Err(format!("{action}: expected {reason}, got {other:?}").into()),
        }
    }
}

pub fn connection(port: u16, user: &str, password: &str, tls: &str) -> Value {
    json!({"id":1,"name":"t","config":{"host":"127.0.0.1","port":port,"user":user,"tls":tls},
        "secrets":{"password":password},"staged":null})
}

pub fn field(output: &Value, label: &str) -> String {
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

pub async fn connect(port: u16, user: &str, password: &str) -> Result<Conn> {
    let opts = OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(port)
        .prefer_socket(false)
        .user(Some(user))
        .pass(Some(password));
    Ok(Conn::new(opts).await?)
}

pub fn native(version: &str) -> bool {
    let major = version
        .split('.')
        .next()
        .and_then(|v| v.parse::<u32>().ok());
    major.is_some_and(|v| v < 9)
}

pub fn plugin_for(version: &str) -> &'static str {
    if version.starts_with("5.7") {
        "mysql_native_password"
    } else {
        "caching_sha2_password"
    }
}

pub async fn snapshot(conn: &mut Conn, database: &str) -> Result<Vec<String>> {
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
        show.extend(names.iter().map(|n| format!("SHOW CREATE {kind} `{n}`")));
    }
    for sql in show {
        let rows: Vec<Row> = conn.query(&sql).await?;
        for row in rows {
            let trigger = sql.contains("TRIGGER");
            let values: Vec<_> = row
                .unwrap()
                .into_iter()
                .take(if trigger { 6 } else { 99 })
                .map(|v| v.as_sql(true))
                .collect();
            all.push(
                format!("{sql} => {values:?}")
                    .replace("text CHARACTER SET utf8mb4 ", "text ")
                    .replace("NO_AUTO_CREATE_USER,", ""),
            );
        }
    }
    Ok(all)
}

pub fn same(left: &[String], right: &[String]) -> Result {
    assert_eq!(left.len(), right.len());
    let differ: Vec<_> = left.iter().zip(right).filter(|(a, b)| a != b).collect();
    if differ.is_empty() {
        return Ok(());
    }
    Err(format!("{differ:#?}").into())
}

pub fn processes() -> Result<String> {
    if cfg!(windows) {
        return Ok(String::new());
    }
    let out = Command::new("ps")
        .args(["-axww", "-o", "pid=,command="])
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let found = text.lines().filter(|l| l.contains("--defaults-file="));
    Ok(found.collect::<Vec<_>>().join("\n"))
}
