//! 直接驱动插件进程。每个测试文件只使用其中一部分。
#![allow(dead_code)]
use custos_test_mysql::Result;
use mysql_async::{Conn, OptsBuilder};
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
        self.next += 1;
        let id = self.next;
        self.send(json!({"id":id,"method":"action.invoke","params":{"action":action,"input":input,"task_id":self.task_id(),"connection":connection,"workspace":workspace}}))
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

/// 键值结果中某一项的内容。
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

/// 9.0 起移除了 mysql_native_password。
pub fn native(version: &str) -> bool {
    let major = version
        .split('.')
        .next()
        .and_then(|v| v.parse::<u32>().ok());
    major.is_some_and(|v| v < 9)
}

/// 8.0 起的默认认证方式，5.7 没有。
pub fn plugin_for(version: &str) -> &'static str {
    if version.starts_with("5.7") {
        "mysql_native_password"
    } else {
        "caching_sha2_password"
    }
}
