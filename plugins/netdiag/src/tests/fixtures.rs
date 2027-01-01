use super::*;

impl Task {
    pub fn recording() -> Self {
        Self {
            ctx: Events::Recorded(Default::default()),
            commands: Default::default(),
            summary: Default::default(),
        }
    }
    pub fn logs(&self) -> Vec<(LogLevel, String)> {
        let Events::Recorded(entries) = &self.ctx else {
            panic!()
        };
        entries.lock().unwrap().clone()
    }

    pub fn output(&self, text: &str) {
        self.commands
            .1
            .lock()
            .unwrap()
            .push_back((text.into(), Ok(Some(text.into()))));
    }
    pub fn timed_out(&self) {
        self.commands
            .1
            .lock()
            .unwrap()
            .push_back((String::new(), Ok(None)));
    }
}
pub const IPERF: &str = r#"{"intervals":[{"sum":{"bytes":1000000,"seconds":1}},{"sum":{"bytes":1000000,"seconds":1}}]}"#;

#[tokio::test]
async fn dispatch_errors() {
    let task = Task::recording();
    for (name, input) in [
        ("other", json!({})),
        ("tcp_check", Value::Null),
        ("dns_lookup", json!({"domain":"test","record_type":"ANY"})),
        ("bandwidth_iperf3", json!({})),
    ] {
        assert_eq!(
            dispatch(&task, name, input).await.unwrap_err().code,
            code::INVALID_PARAMS
        );
    }
    let local = dispatch(&task, "local_network", json!({})).await.unwrap();
    assert!(
        local["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["label"] == "网关")
    );
    assert_eq!(table(&[], vec![Value::Null])["rows"], json!([null]));
    task.note(&"a".repeat(256 * 1024));
    task.note("ignored");
    assert!(!task.summary.findings.lock().unwrap().contains("ignored"));
}
