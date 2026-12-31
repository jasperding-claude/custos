mod common;
use common::*;
use custos_test_mysql::{Certs, Result, Template, find};
use mysql_async::prelude::Queryable;
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn password_rotation() -> Result {
    let Some(program) = find(1) else {
        return Ok(());
    };
    let certs = Certs::new()?;
    let server = Template::new(program)?.start(
        Some(&certs),
        &[
            "--loose-mysql-native-password=ON",
            "--log-output=TABLE",
            "--general-log=ON",
        ],
    )?;
    let mut admin = connect(server.port, "root", "").await?;
    let version: String = admin
        .query_first("SELECT VERSION()")
        .await?
        .ok_or("version")?;
    eprintln!("testing against {version}");
    let dual = !version.starts_with("5.7");
    let mut p = Plugin::start()?;
    for user in ["ops", "limited"] {
        let auth = if native(&version) {
            "mysql_native_password"
        } else {
            plugin_for(&version)
        };
        let escaped = PASSWORD.replace('\\', "\\\\").replace('\'', "\\'");
        admin
            .query_drop(format!(
                "CREATE USER {user}@'%' IDENTIFIED WITH {auth} BY '{escaped}'"
            ))
            .await?;
    }
    admin.query_drop("CREATE USER ops@'192.0.2.1'").await?;
    admin.query_drop("GRANT ALL ON *.* TO ops@'%'").await?;
    let old = connection(server.port, "ops", PASSWORD, "required");
    let limited = connection(server.port, "limited", PASSWORD, "required");
    let mut request = old.clone();
    request["staged"] = json!({"password":WRONG});
    let _other = connect(server.port, "ops", PASSWORD).await?;
    let preview = p.ok("change_password_preview", json!({}), &old)?;
    assert!(field(&preview, "目标").starts_with("ops@%"));
    assert!(field(&preview, "同名账号").contains("ops@192.0.2.1"));
    assert!(field(&preview, "同名会话及来源").contains(" · "));
    limited_rotation(&mut admin, &mut p, limited, &request, dual, server.port).await?;
    admin.query_drop("SET GLOBAL read_only=ON").await?;
    p.fail("change_password", json!({}), &request, "read_only")?;
    admin.query_drop("SET GLOBAL read_only=OFF").await?;
    if !dual {
        p.fail(
            "change_password",
            json!({"retain":true}),
            &request,
            "unsupported",
        )?;
    }
    p.begin("change_password", json!({}), &request)?;
    let (out, logs) = p.end()?;
    assert!(!logs.contains("ALTER USER"));
    out.map_err(|e| format!("rotation: {e}"))?;
    let new = connection(server.port, "ops", WRONG, "required");
    p.fail("test_connection", json!({}), &old, "auth_failed")?;
    p.ok("test_connection", json!({}), &new)?;
    let users:Vec<(String,String,u64)>=admin.query(
        "SELECT Host,plugin,LENGTH(authentication_string) FROM mysql.user WHERE User='ops' ORDER BY Host"
    ).await?;
    assert_eq!(
        users[0].1,
        if native(&version) {
            "mysql_native_password"
        } else {
            plugin_for(&version)
        }
    );
    assert_eq!(users[1].2, 0);
    if dual {
        let mut back = new.clone();
        back["staged"] = old["secrets"].clone();
        p.ok("change_password", json!({"retain":true}), &back)?;
        p.ok("test_connection", json!({}), &old)?;
        p.ok("test_connection", json!({}), &new)?;
        assert_eq!(
            p.ok("discard_password_preview", json!({}), &old)?["command"],
            "ALTER USER CURRENT_USER() DISCARD OLD PASSWORD;"
        );
        p.ok("discard_password", json!({}), &old)?;
        p.fail("test_connection", json!({}), &new, "auth_failed")?;
        p.ok("test_connection", json!({}), &old)?;
        admin.query_drop("SET GLOBAL password_history=3").await?;
        p.ok("change_password", json!({}), &request)?;
        let mut same = new.clone();
        same["staged"] = new["secrets"].clone();
        let rejection = p
            .call("change_password", json!({}), &same)?
            .err()
            .ok_or("policy")?;
        assert_eq!(rejection["data"]["reason"], "password_policy");
        assert!(
            rejection["message"]
                .as_str()
                .is_some_and(|m| m.contains("password_history=3") && m.contains("请先测试原密码"))
        );
        secure_rotation(&mut admin, &mut p, &certs, &new, server.port).await?;
    }
    let logged: Vec<String> = admin
        .query("SELECT argument FROM mysql.general_log WHERE argument LIKE 'ALTER USER %'")
        .await?;
    assert!(!logged.is_empty());
    assert!(
        logged
            .iter()
            .all(|s| !s.contains(WRONG) && !s.contains("T016-私密"))
    );
    Ok(())
}

async fn secure_rotation(
    admin: &mut mysql_async::Conn,
    p: &mut Plugin,
    certs: &Certs,
    new: &serde_json::Value,
    port: u16,
) -> Result {
    admin
        .query_drop("CREATE USER secure_ops@'%' IDENTIFIED WITH caching_sha2_password")
        .await?;
    admin
        .query_drop("GRANT ALL ON *.* TO secure_ops@'%'")
        .await?;
    let mut secure = connection(port, "secure_ops", "", "verify");
    secure["config"]["ca_file"] = json!(certs.path("ca.pem"));
    secure["staged"] = new["secrets"].clone();
    p.ok("change_password", json!({}), &secure)?;
    let auth: Option<String> = admin
        .query_first("SELECT plugin FROM mysql.user WHERE User='secure_ops'")
        .await?;
    assert_eq!(auth.as_deref(), Some("caching_sha2_password"));

    Ok(())
}

async fn limited_rotation(
    admin: &mut mysql_async::Conn,
    p: &mut Plugin,
    limited: serde_json::Value,
    request: &serde_json::Value,
    dual: bool,
    port: u16,
) -> Result {
    admin.query_drop("CREATE DATABASE shop").await?;
    admin
        .query_drop("GRANT SELECT ON shop.* TO limited@'%'")
        .await?;
    let hash: String = admin
        .query_first("SELECT authentication_string FROM mysql.user WHERE User='limited'")
        .await?
        .ok_or("hash")?;
    p.begin("change_password_preview", json!({}), &limited)?;
    let (result, logs) = p.end()?;
    let result = result.map_err(|_| "limited preview")?;
    assert!(!hash.is_empty() && !result.to_string().contains(&hash) && !logs.contains(&hash));
    assert_eq!(field(&result, "同名账号"), "无权查看");
    assert!(
        result["command"]
            .as_str()
            .is_some_and(|s| s.ends_with("BY '<新密码>';"))
    );
    let mut change = limited.clone();
    change["staged"] = request["staged"].clone();
    if dual {
        let preview = p.ok("change_password_preview", json!({"retain":true}), &limited)?;
        assert_eq!(
            preview["command"],
            "ALTER USER CURRENT_USER() IDENTIFIED BY '<新密码>' RETAIN CURRENT PASSWORD;"
        );
        let error = p
            .call("change_password", json!({"retain":true}), &change)?
            .err()
            .ok_or("permission")?;
        assert_eq!(error["data"]["reason"], "permission_denied");
        assert!(!error.to_string().contains(&hash));
        assert!(
            error["message"]
                .as_str()
                .is_some_and(|s| s.contains("请先测试原密码"))
        );
        admin
            .query_drop("SET GLOBAL password_require_current=ON")
            .await?;
    }
    p.begin("change_password", json!({}), &change)?;
    let (result, logs) = p.end()?;
    assert!(!logs.contains(&hash) && !logs.contains("ALTER USER"));
    result.map_err(|e| format!("limited rotation: {e}"))?;
    p.fail("test_connection", json!({}), &limited, "auth_failed")?;
    p.ok(
        "test_connection",
        json!({}),
        &connection(port, "limited", WRONG, "required"),
    )?;
    if dual {
        admin
            .query_drop("SET GLOBAL password_require_current=OFF")
            .await?;
    }

    Ok(())
}
