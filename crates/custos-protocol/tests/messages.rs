use custos_protocol::*;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

type Test = Result<(), Box<dyn std::error::Error>>;

fn check<T: Serialize + DeserializeOwned>(v: Value) -> Test {
    let decoded: T = serde_json::from_value(v.clone())?;
    assert_eq!(serde_json::to_value(decoded)?, v);
    Ok(())
}

#[test]
fn examples() -> Test {
    let init =
        json!({"protocol_versions":[0],"core_version":"0.1.0","data_dir":"/…","locale":"zh-CN"});
    let plugin = json!({"protocol_version":0,"plugin":{"id":"custos.netdiag","version":"0.1.0"}});
    let invoke = json!({"task_id":"…","action":"tcp_check","input":{},"connection":null});
    let output = json!({"output":{"text":"ok"}});
    let cancel = json!({"task_id":"…"});
    let progress = json!({"task_id":"…","percent":null,"message":"checking"});
    let log = json!({"task_id":"…","level":"info","message":"done"});
    check::<InitializeParams>(init.clone())?;
    check::<InitializeResult>(plugin.clone())?;
    check::<InvokeParams>(invoke.clone())?;
    check::<InvokeResult>(output.clone())?;
    check::<CancelParams>(cancel.clone())?;
    check::<ProgressParams>(progress.clone())?;
    check::<LogParams>(log.clone())?;
    check::<ShutdownResult>(Value::Null)?;
    for (method, params, result) in [
        ("initialize", init, plugin),
        ("action.invoke", invoke, output),
    ] {
        check::<Message>(json!({"jsonrpc":"2.0","method":method,"id":1,"params":params}))?;
        check::<Message>(json!({"jsonrpc":"2.0","id":1,"result":result}))?;
    }
    for (method, params) in [
        ("action.cancel", cancel),
        ("task.progress", progress),
        ("task.log", log),
    ] {
        check::<Message>(json!({"jsonrpc":"2.0","method":method,"params":params}))?;
    }
    check::<Message>(json!({"jsonrpc":"2.0","id":"s","method":"shutdown"}))?;
    let shutdown = json!({"jsonrpc":"2.0","id":"s","result":null});
    check::<Message>(shutdown.clone())?;
    assert!(matches!(
        serde_json::from_value::<Message>(shutdown)?,
        Message::Response {
            outcome: Ok(Value::Null),
            ..
        }
    ));
    check::<Message>(
        json!({"jsonrpc":"2.0","id":2,"error":{"code":-32001,"message":"cancelled","data":{"detail":true}}}),
    )
}

#[test]
fn envelope_validation() -> Test {
    for invalid in [
        json!([]),
        json!([{"jsonrpc":"2.0","method":"shutdown","id":1}]),
        json!(["2.0", 1, "shutdown"]),
        json!({"method":"x"}),
        json!({"jsonrpc":"1.0","method":"x"}),
        json!({"jsonrpc":2,"id":1,"result":null}),
        json!({"jsonrpc":"2.0","id":1}),
        json!({"jsonrpc":"2.0","id":1,"result":null,"error":{"code":1,"message":"x"}}),
        json!({"jsonrpc":"2.0","id":1,"result":null,"error":null}),
        json!({"jsonrpc":"2.0","result":null}),
        json!({"jsonrpc":"2.0","id":1,"method":"x","result":null}),
        json!({"jsonrpc":"2.0","method":"x","id":true}),
    ] {
        assert!(serde_json::from_value::<Message>(invalid).is_err());
    }
    let mut v = json!({"jsonrpc":"2.0","method":"future","extra":true});
    assert!(matches!(
        serde_json::from_value::<Message>(v.clone())?,
        Message::Notification { .. }
    ));
    for id in [json!(1), json!("s"), Value::Null] {
        v["id"] = id;
        assert!(matches!(
            serde_json::from_value::<Message>(v.clone())?,
            Message::Request { .. }
        ));
    }
    let p: CancelParams = serde_json::from_value(json!({"task_id":"x","extra":1}))?;
    assert_eq!(p.task_id, "x");
    Ok(())
}

#[test]
fn progress_range() -> Test {
    for percent in [0, 100, 101, -1] {
        let p = json!({"task_id":"t","percent":percent,"message":""});
        assert_eq!(
            serde_json::from_value::<ProgressParams>(p).is_ok(),
            (0..=100).contains(&percent)
        );
    }
    Ok(())
}

#[tokio::test]
async fn secrets() -> Test {
    let secret = "secret-123";
    let params =
        json!({"task_id":"t","action":"x","input":[secret],"connection":{"password":secret}});
    let invoke: InvokeParams = serde_json::from_value(params.clone())?;
    let result = InvokeResult {
        output: json!(secret),
    };
    let error = RpcError {
        code: code::EXECUTION_FAILED,
        message: secret.into(),
        data: Some(json!(secret)),
    };
    let request = Message::Request {
        id: Id::Null,
        method: "action.invoke".into(),
        params: Some(params),
    };
    let success = Message::Response {
        id: Id::Null,
        outcome: Ok(json!(secret)),
    };
    let failure = Message::Response {
        id: Id::Null,
        outcome: Err(error.clone()),
    };
    assert!(
        !format!("{invoke:?}{result:?}{error:?}{request:?}{success:?}{failure:?}").contains(secret)
    );
    let bad =
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":\"secret-123\",\"message\":\"x\"}}\n";
    let Err(err) = MessageReader::new(&bad[..]).read().await else {
        return Err("accepted invalid message".into());
    };
    assert!(!format!("{err:?}{err}").contains(secret));
    Ok(())
}

#[test]
fn wire_ids_and_unknown_fields_round_trip() -> Test {
    for id in ["null", r#""42""#, "-1", "18446744073709551615", "1.25"] {
        let wire = format!(
            r#"{{"jsonrpc":"2.0","extra":{{"n":[1.25,42]}},"id":{id},"method":"future","params":{{"items":[3.5]}}}}"#
        );
        let message: Message = serde_json::from_str(&wire)?;
        let encoded = serde_json::to_value(&message)?;
        assert_eq!(encoded["id"], serde_json::from_str::<Value>(id)?);
        assert_eq!(encoded["params"], json!({"items":[3.5]}));
        assert!(encoded.get("extra").is_none());
        assert!(serde_json::from_slice::<Message>(&serde_json::to_vec(&message)?)? == message);
    }
    Ok(())
}

#[test]
fn parameters_can_be_changed_in_place() -> Test {
    for text in [
        json!({"jsonrpc":"2.0","id":1,"method":"m","params":{"a":1}}),
        json!({"jsonrpc":"2.0","method":"m","params":{"a":1}}),
    ] {
        let mut message: Message = serde_json::from_str(&text.to_string())?;
        *message.params_mut().ok_or("params")? = json!({});
        assert!(!serde_json::to_string(&message)?.contains("\"a\""));
    }
    let mut reply: Message = serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#)?;
    assert!(reply.params_mut().is_none());
    Ok(())
}
