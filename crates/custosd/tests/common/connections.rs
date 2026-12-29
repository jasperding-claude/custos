use super::*;

const PASSWORD: &str = "T014-unique-原值\"\n\\one";
const REPLACEMENT: &str = "T014-unique-更新\t\\\"two";
const TOKEN: &str = "T014-unique-optional-token";

fn scan(bytes: &[u8]) -> Result {
    for secret in [PASSWORD, REPLACEMENT, TOKEN] {
        let encoded = serde_json::to_string(secret)?;
        for needle in [secret.as_bytes(), &encoded.as_bytes()[1..encoded.len() - 1]] {
            if bytes.windows(needle.len()).any(|w| w == needle) {
                return Err("credential leak".into());
            }
        }
    }
    Ok(())
}

impl Server {
    // 直接读取 HTTP/1.0 的完整响应，先扫描原始字节，再解析 JSON。
    async fn checked(&self, method: &str, path: &str, body: Value, status: u16) -> Result<Value> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await?;
        let data = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let request = format!(
            "{method} /api/{path} HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            self.port,
            self.token,
            data.len()
        );
        stream.write_all(request.as_bytes()).await?;
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await?;
        scan(&bytes)?;
        let raw = std::str::from_utf8(&bytes)?;
        let (headers, body) = raw.split_once("\r\n\r\n").ok_or("invalid HTTP")?;
        assert_eq!(
            headers.split_whitespace().nth(1),
            Some(status.to_string().as_str()),
            "{method} {path}"
        );
        Ok(if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(body)?
        })
    }

    async fn wait_task(&self, id: i64, state: &str) -> Result<Value> {
        loop {
            let t = self
                .checked("GET", &format!("tasks/{id}"), Value::Null, 200)
                .await?;
            if !matches!(t["state"].as_str(), Some("queued" | "running")) {
                assert_eq!(t["state"], state);
                self.checked("GET", &format!("tasks/{id}/events"), Value::Null, 200)
                    .await?;
                return Ok(t);
            }
            tokio::task::yield_now().await;
        }
    }
}

#[tokio::test]
async fn credentials_through_http() -> Result {
    // 正对照：若故意泄漏，明文和带转义的 JSON 都必须触发扫描器。
    assert!(scan(PASSWORD.as_bytes()).is_err());
    assert!(scan(&serde_json::to_vec(&json!({"message":PASSWORD}))?).is_err());
    let tmp = tempfile::tempdir()?;
    let data = tmp.path();
    common::install(&data.join("plugins"), &build_echo()?)?;
    timeout(Duration::from_secs(60), exercise(data)).await?
}

async fn exercise(data: &Path) -> Result {
    let log = tokio::fs::File::create(data.join("daemon.log"))
        .await?
        .into_std()
        .await;
    let child = daemon(data).stdout(log.try_clone()?).stderr(log).spawn()?;
    let mut s = Server::wait_ready(data, child).await?;
    let new = json!({"plugin":"custos.echo","name":"local","config":{"host":"first"},"secrets":{"password":PASSWORD,"token":TOKEN}});
    let task = |mode: &str| json!({"plugin":"custos.echo","action":"test_connection","connection_id":1,"input":{"mode":mode}});
    let edit = |version: i64, secrets: Value| json!({"version":version,"name":"updated","config":{"host":"second"},"secrets":secrets});
    let plugin = s.checked("GET", "plugins", Value::Null, 200).await?;
    assert_eq!(
        plugin["plugins"][0]["connection"]["schema"]["properties"]["password"]["writeOnly"],
        true
    );
    for (field, value, status) in [
        ("config", json!({"host":"ok","password":PASSWORD}), 422),
        ("config", json!({}), 422),
        ("secrets", json!({"host":PASSWORD,"password":PASSWORD}), 422),
        ("secrets", json!({"password":[PASSWORD]}), 422),
        ("secrets", json!({}), 422),
        ("plugin", json!("absent"), 404),
    ] {
        let mut invalid = new.clone();
        invalid[field] = value;
        s.checked("POST", "connections", invalid, status).await?;
    }
    s.checked("POST", "connections/test", new.clone(), 201)
        .await?;
    assert_eq!(s.wait_task(1, "succeeded").await?["input"], json!({}));
    assert!(!data.join("master.key").exists());
    let saved = s.checked("POST", "connections", new.clone(), 201).await?;
    let mut another = new.clone();
    another["name"] = json!("  local  ");
    let conflict = s
        .checked("POST", "connections", another.clone(), 409)
        .await?;
    assert_eq!(conflict["error"]["code"], "connection_exists");
    another["name"] = json!("updated");
    s.checked("POST", "connections", another, 201).await?;
    let conflict = s
        .checked("PUT", "connections/1", edit(1, json!({})), 409)
        .await?;
    assert_eq!(conflict["error"]["code"], "connection_exists");
    s.checked("DELETE", "connections/2?version=1", Value::Null, 204)
        .await?;
    assert_eq!(saved["secrets"], json!(["password", "token"]));
    s.checked("GET", "connections", Value::Null, 200).await?;
    s.checked(
        "PUT",
        "connections/1",
        edit(1, json!({"password":null})),
        422,
    )
    .await?;
    s.checked("PUT", "connections/1", edit(1, json!({"token":null})), 200)
        .await?;
    s.checked("PUT", "connections/1", edit(1, json!({})), 409)
        .await?;
    s.checked("DELETE", "connections/1?version=1", Value::Null, 409)
        .await?;
    let c = s.checked("GET", "connections/1", Value::Null, 200).await?;
    assert_eq!(c["secrets"], json!(["password"]));
    s.checked(
        "PUT",
        "connections/1",
        edit(2, json!({"password":REPLACEMENT})),
        200,
    )
    .await?;
    s.checked("POST", "connections/1/test", json!({}), 201)
        .await?;
    assert_eq!(
        s.wait_task(2, "succeeded").await?["result"]["text"],
        "second"
    );
    s.checked("POST", "tasks", task("fail"), 201).await?;
    assert_eq!(s.wait_task(3, "failed").await?["error_code"], "-32003");
    s.checked("POST", "tasks", task("wait"), 201).await?;
    loop {
        let events = s.checked("GET", "tasks/4/events", Value::Null, 200).await?;
        if events["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|v| v["kind"] == "progress"))
        {
            break;
        }
    }
    let blocked = s
        .checked("DELETE", "connections/1?version=3", Value::Null, 409)
        .await?;
    assert_eq!(blocked["error"]["tasks"], json!([4]));
    s.checked("POST", "tasks/4/cancel", json!({}), 202).await?;
    s.wait_task(4, "cancelled").await?;
    s.checked("GET", "tasks", Value::Null, 200).await?;
    let mut preset =
        json!({"name":"p","plugin":"custos.echo","action":"test_connection","input":{}});
    s.checked("POST", "presets", preset.clone(), 201).await?;
    s.checked("POST", "presets/1/run", json!({}), 422).await?;
    preset["connection_id"] = json!(1);
    preset["version"] = json!(1);
    s.checked("PUT", "presets/1", preset, 200).await?;
    let mut change = json!({"version":2,"name":"renamed","input":{}});
    let kept = s.checked("PUT", "presets/1", change.clone(), 200).await?;
    assert_eq!(kept["connection_id"], 1);
    s.checked("GET", "presets", Value::Null, 200).await?;
    s.checked("GET", "presets/1", Value::Null, 200).await?;
    s.checked("POST", "presets/1/run", json!({}), 201).await?;
    assert_eq!(s.wait_task(5, "succeeded").await?["connection_id"], 1);
    let blocked = s
        .checked("DELETE", "connections/1?version=3", Value::Null, 409)
        .await?;
    assert_eq!(blocked["error"]["presets"], json!([1]));
    change["connection_id"] = Value::Null;
    change["version"] = json!(3);
    let unbound = s.checked("PUT", "presets/1", change, 200).await?;
    assert!(unbound["connection_id"].is_null());
    s.checked("POST", "presets/1/run", json!({}), 422).await?;
    let mut draft = json!({"id":1,"name":"draft","plugin":"custos.echo","config":{"host":"preview"},"secrets":{"token":TOKEN}});
    s.checked("POST", "connections/test", draft.clone(), 201)
        .await?;
    let result = s.wait_task(6, "succeeded").await?;
    assert_eq!(result["result"]["text"], "preview");
    assert!(result["connection_id"].is_null());
    draft["secrets"]["password"] = Value::Null;
    s.checked("POST", "connections/test", draft, 422).await?;
    let unchanged = s.checked("GET", "connections/1", Value::Null, 200).await?;
    assert_eq!(unchanged["config"]["host"], "second");
    assert_eq!(unchanged["secrets"], json!(["password"]));
    s.checked("DELETE", "presets/1?version=4", Value::Null, 204)
        .await?;
    s.checked("DELETE", "connections/1?version=3", Value::Null, 204)
        .await?;
    s.checked("GET", "connections/1", Value::Null, 404).await?;
    let mut socket = TcpStream::connect(("127.0.0.1", s.port)).await?;
    let req = format!(
        "GET /api/events HTTP/1.0\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nLast-Event-ID: 0\r\n\r\n",
        s.port, s.token
    );
    socket.write_all(req.as_bytes()).await?;
    let mut events = BufReader::new(socket);
    let mut history = Vec::new();
    loop {
        let mut line = Vec::new();
        if events.read_until(b'\n', &mut line).await? == 0 {
            return Err("missing events".into());
        }
        history.extend_from_slice(&line);
        if let Some(data) = line.strip_prefix(b"data:") {
            let v: Value = serde_json::from_slice(data)?;
            if v["task_id"] == 6 && v["payload"]["state"] == "succeeded" {
                break;
            }
        }
    }
    scan(&history)?;
    assert!(history.starts_with(b"HTTP/1.0 200") || history.starts_with(b"HTTP/1.1 200"));
    drop(events);
    for file in ["tasks.db", "tasks.db-wal", "tasks.db-shm", "daemon.log"] {
        scan(&tokio::fs::read(data.join(file)).await?)?;
    }
    s.checked("POST", "shutdown", json!({}), 202).await?;
    assert!(s.child.wait().await?.success());
    let logs = tokio::fs::read(data.join("daemon.log")).await?;
    assert!(!logs.is_empty());
    scan(&logs)?;
    scan(&tokio::fs::read(data.join("tasks.db")).await?)?;
    Result::Ok(())
}
