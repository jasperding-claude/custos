use super::*;
use custos_protocol::Secret;

fn rejected(result: Result<connections::SavedConnection>, field: &str, reason: &str) {
    let expected = TaskError::InvalidInput {
        path: field.into(),
        rule: reason.into(),
    };
    assert_eq!(result.err(), Some(expected));
}

fn secret(name: &str, value: Option<&str>) -> ConnectionInput {
    let mut c = input("local");
    let value = value.map(|v| Secret::new(v.to_owned()));
    c.secrets.insert(name.into(), value);
    c
}

#[tokio::test]
async fn invalid_connections_name_the_field() -> Test {
    let dir = tempfile::tempdir()?;
    let (host, rx) = connected()?;
    let e = with_file(&dir.path().join("db"), host, None).await?;
    for (config, path, rule) in [
        (json!("text"), "/config", "object"),
        (json!({"host":"a","extra":1}), "", "additionalProperties"),
        (
            json!({"host":"a","password":"b"}),
            "/config/password",
            "writeOnly",
        ),
        (json!({}), "/config/host", "required"),
    ] {
        let mut c = input("local");
        c.config = config;
        rejected(e.create_connection("test", c).await, path, rule);
    }
    let huge: Value = serde_json::from_str(r#"{"host":"a","n":1e999}"#)?;
    let mut c = input("local");
    c.config = huge;
    rejected(
        e.create_connection("test", c).await,
        "/config/n",
        crate::NUMBER_RANGE,
    );
    for name in ["  ".to_owned(), "a\u{7}".into(), "x".repeat(101)] {
        rejected(
            e.create_connection("test", input(&name)).await,
            "/name",
            "name",
        );
    }
    let c = secret("other", Some("value"));
    rejected(
        e.create_connection("test", c).await,
        "/secrets",
        "writeOnly",
    );
    let c = secret("password", None);
    rejected(e.create_connection("test", c).await, "/secrets", "string");
    let c = secret("password", Some(""));
    rejected(
        e.create_connection("test", c).await,
        "/secrets/password",
        "minLength",
    );
    assert!(e.connections().await?.is_empty());

    let saved = e.create_connection("test", input("local")).await?;
    let empty = e.rotate(saved.id, Default::default(), json!({}), None);
    assert!(
        matches!(empty.await,Err(TaskError::InvalidInput{path,rule}) if path=="/secrets"&&rule=="writeOnly")
    );
    let values = [("password".into(), Secret::new("next".into()))].into();
    let unsupported = e.rotate(saved.id, values, json!({}), None).await;
    assert_eq!(unsupported.err(), Some(TaskError::Unknown));
    let probe = e.probe(saved.id, true).await;
    assert_eq!(probe.err(), Some(TaskError::ConnectionConflict));
    let id = Some(saved.id);
    let bound = e.create_bound_preset("bound", "test", "run", json!("x"), id);
    assert_eq!(bound.await.err(), Some(TaskError::ConnectionInvalid));
    let preset = e.create_preset("free", "test", "run", json!("x")).await?;
    let patched = e.patch_preset(preset.summary.id, 1, "free", json!("x"), Some(id));
    assert_eq!(patched.await.err(), Some(TaskError::ConnectionInvalid));
    drop(rx);
    e.shutdown().await?;
    Ok(())
}
