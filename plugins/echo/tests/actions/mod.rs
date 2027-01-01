use super::*;
use custos_protocol::code;
use std::{fs, path::PathBuf};

struct Workspace(PathBuf);
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Process {
    fn call(&mut self, action: &str, input: Value, mut params: Value) -> Result<Value> {
        params["action"] = json!(action);
        params["input"] = input;
        params["task_id"] = json!("t");
        if params.get("connection").is_none() {
            params["connection"] = Value::Null;
        }
        self.send(json!({"id":2,"method":"action.invoke","params":params}))?;
        loop {
            let v = self.read()?;
            if v["id"] == 2 {
                return Ok(v);
            }
            if v["params"]["message"] == "Waiting"
                || (action == "test_connection" && v["method"] == "task.progress")
            {
                self.send(json!({"method":"action.cancel","params":{"task_id":"t"}}))?;
            }
        }
    }
}

#[test]
fn previews_and_count() -> Result {
    let mut p = Process::start()?;
    for (action, word) in [
        ("rotate_preview", "轮换"),
        ("hang_preview", "挂起"),
        ("crash_preview", "退出"),
    ] {
        let v = p.call(action, json!({}), json!({}))?;
        assert!(
            v["result"]["output"]["text"]
                .as_str()
                .unwrap()
                .contains(word)
        );
    }
    assert_eq!(
        p.call("count", json!({"count":2,"interval_ms":0}), json!({}))?["result"]["output"]["text"],
        "2"
    );
    drop(p.0.stdin.take());
    p.wait()
}

#[test]
fn credentials() -> Result {
    let mut p = Process::start()?;
    let mut params = json!({"connection":{"name":"local","config":{"host":"localhost"},"secrets":{"password":""}}});
    assert_eq!(
        p.call("test_connection", json!({}), params.clone())?["error"]["code"],
        code::INVALID_PARAMS
    );
    params["connection"]["secrets"]["password"] = json!("current");
    assert_eq!(
        p.call("rotate", json!({}), params.clone())?["error"]["code"],
        code::INVALID_PARAMS
    );
    params["connection"]["staged"] = json!({"password":"next"});
    for (action, mode, expected) in [
        ("test_connection", "wait", code::CANCELLED),
        ("rotate", "fail", code::CONNECTION_FAILED),
    ] {
        assert_eq!(
            p.call(action, json!({"mode":mode}), params.clone())?["error"]["code"],
            expected
        );
    }
    assert_eq!(
        p.call("rotate", json!({}), params)?["result"]["output"]["text"],
        "localhost"
    );
    drop(p.0.stdin.take());
    p.wait()
}

#[test]
fn backup_modes() -> Result {
    let path = std::env::temp_dir().join(format!(
        "custos-echo-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir(&path)?;
    let dir = Workspace(path);
    let mut p = Process::start()?;
    let work = json!({"workspace":dir.0});
    for (mode, expected) in [
        ("fail", code::INVALID_PARAMS),
        ("disk_full", code::EXECUTION_FAILED),
        ("wait", code::CANCELLED),
    ] {
        let v = p.call("backup", json!({"mode":mode}), work.clone())?;
        assert_eq!(v["error"]["code"], expected);
        assert_eq!(fs::read(dir.0.join("echo.txt"))?, b"Custos echo backup");
    }
    let v = p.call(
        "backup",
        json!({}),
        json!({"workspace":dir.0.join("missing")}),
    )?;
    assert_eq!(v["error"]["message"], "Backup I/O failed");
    for mode in [
        "extra", "hardlink", "escape", "mismatch", "success", "symlink",
    ] {
        let v = p.call("backup", json!({"mode":mode}), work.clone())?;
        let a = &v["result"]["output"]["artifacts"][0];
        match mode {
            "extra" => assert_eq!(fs::read(dir.0.join("extra"))?, b"Custos echo backup"),
            "hardlink" => assert_eq!(fs::read(dir.0.join("copy"))?, b"Custos echo backup"),
            "escape" => assert_eq!(a["path"], "../echo.txt"),
            "mismatch" => assert_eq!(a["sha256"], "0".repeat(64)),
            "symlink" if cfg!(windows) && v.get("error").is_some() => {
                assert_eq!(v["error"]["message"], "Backup I/O failed")
            }
            "symlink" => assert!(dir.0.join("echo.txt").is_symlink()),
            _ => restores(&mut p, &dir, a.clone())?,
        }
    }
    drop(p.0.stdin.take());
    p.wait()
}

fn restores(p: &mut Process, dir: &Workspace, mut a: Value) -> Result {
    assert_eq!(
        p.call("restore", json!({}), json!({}))?["error"]["code"],
        code::INVALID_PARAMS
    );
    a["path"] = json!(dir.0.join("echo.txt"));
    a["summary"] = json!({"kind":"echo"});
    let params = json!({"artifacts":[a],"backup_before":{"id":7,"summary":{"kind":"echo"}}});
    for mode in ["none", "skip", "invalid", "success"] {
        let v = p.call("restore_preview", json!({"before":mode}), params.clone())?;
        let out = &v["result"]["output"];
        assert_eq!(out["before"], json!([7, true]));
        match mode {
            "none" => assert!(out.get("backup_before").is_none()),
            "skip" => assert_eq!(out.get("backup_before"), Some(&Value::Null)),
            "invalid" => assert_eq!(out["backup_before"]["action"], "count"),
            _ => assert_eq!(out["backup_before"]["input"]["mode"], mode),
        }
    }
    fs::write(dir.0.join("echo.txt"), b"changed")?;
    assert_eq!(
        p.call("restore", json!({}), params)?["error"]["code"],
        code::INVALID_PARAMS
    );
    Ok(())
}
