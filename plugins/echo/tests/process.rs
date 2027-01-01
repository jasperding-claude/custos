use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const LIMIT: Duration = Duration::from_secs(15);

struct Process(Child, mpsc::Receiver<String>, Instant);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Process {
    fn start() -> Result<Self> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut child = Command::new(env!("CARGO_BIN_EXE_custos-echo"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().ok_or("missing stdout")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                if !matches!(reader.read_line(&mut line),Ok(n) if n>0) || tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut plugin = Self(child, rx, deadline);
        plugin.send(json!({"id":1,"method":"initialize","params":{"protocol_versions":[0],"core_version":"0.1.0","data_dir":".","locale":"zh-CN"}}))?;
        assert_eq!(plugin.read()?["result"]["plugin"]["id"], "custos.echo");
        Ok(plugin)
    }
    fn send(&mut self, mut request: Value) -> Result {
        request["jsonrpc"] = json!("2.0");
        writeln!(self.0.stdin.as_mut().ok_or("missing stdin")?, "{request}")?;
        Ok(())
    }
    fn read(&self) -> Result<Value> {
        let line = self
            .1
            .recv_timeout(LIMIT.min(self.2.saturating_duration_since(Instant::now())))?;
        assert!(line.ends_with('\n'));
        Ok(serde_json::from_str(&line)?)
    }
    fn wait(&mut self) -> Result {
        let deadline = self.2.min(Instant::now() + LIMIT);
        loop {
            if let Some(status) = self.0.try_wait()? {
                assert!(status.success());
                return Ok(());
            }
            assert!(Instant::now() < deadline, "plugin did not exit");
            std::thread::yield_now();
        }
    }
    fn invoke(&mut self, action: &str, input: Value) -> Result {
        self.send(json!({"id":2,"method":"action.invoke","params":{"action":action,"input":input,"task_id":"t","connection":null}}))
    }
}

#[test]
fn shutdown_flushes_with_open_stdin() -> Result {
    let mut p = Process::start()?;
    p.invoke("echo", json!({"text":"你好\n"}))?;
    assert_eq!(p.read()?["result"]["output"]["text"], "你好\n");
    p.send(json!({"id":3,"method":"shutdown"}))?;
    assert_eq!(p.read()?, json!({"jsonrpc":"2.0","id":3,"result":null}));
    p.wait()
}

#[test]
fn eof_stops_hanging_call() -> Result {
    let mut p = Process::start()?;
    p.invoke("hang", json!({}))?;
    assert_eq!(p.read()?["method"], "task.progress");
    drop(p.0.stdin.take());
    p.wait()
}

#[test]
fn count_can_be_cancelled() -> Result {
    let mut p = Process::start()?;
    p.invoke("count", json!({"count":2,"interval_ms":60000}))?;
    assert_eq!(p.read()?["params"]["percent"], 0);
    p.send(json!({"method":"action.cancel","params":{"task_id":"t"}}))?;
    assert_eq!(p.read()?["error"]["code"], -32001);
    drop(p.0.stdin.take());
    p.wait()
}

mod actions;
