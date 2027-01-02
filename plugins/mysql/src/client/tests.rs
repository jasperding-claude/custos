use super::*;

#[test]
fn error_categories() {
    for (n, reason) in [
        (1130, "host_denied"),
        (1129, "host_blocked"),
        (1040, "too_many_connections"),
        (1820, "password_expired"),
        (3118, "account_locked"),
        (1251, "auth_unsupported"),
        (3159, "tls_required"),
        (1094, "session_missing"),
        (1095, "permission_denied"),
        (1007, "database_exists"),
        (1273, "charset_unsupported"),
        (1053, "disconnected"),
        (3024, "timeout"),
    ] {
        assert_eq!(server(n, "HY000").reason, reason);
    }
    for (kind, reason) in [
        (ErrorKind::HostUnreachable, "unreachable"),
        (ErrorKind::TimedOut, "connect_timeout"),
        (ErrorKind::BrokenPipe, "disconnected"),
        (ErrorKind::Other, "disconnected"),
    ] {
        assert_eq!(io(&kind.into()).reason, reason);
    }
    use rustls::{CertificateError as C, Error as E};
    for (err, reason) in [
        (E::InvalidCertificate(C::NotValidForName), "cert_name"),
        (E::InvalidCertificate(C::Expired), "cert_expired"),
        (E::InvalidCertificate(C::UnknownIssuer), "cert_untrusted"),
        (E::General("private".into()), "tls_failed"),
    ] {
        let fault = Fault::from(Error::from(mysql_async::TlsError::Tls(err.clone())));
        assert_eq!(fault.reason, reason);
        assert!(!fault.message.contains("private"));
        assert_eq!(io(&std::io::Error::other(err)).reason, reason);
    }
    let bad = rustls::pki_types::DnsName::try_from(" ").unwrap_err();
    assert_eq!(
        Fault::from(Error::from(mysql_async::TlsError::InvalidDnsName(bad))).reason,
        "cert_name"
    );
    for (driver, reason) in [
        (DriverError::ConnectionClosed, "disconnected"),
        (DriverError::CleartextPluginDisabled, "auth_unsupported"),
        (DriverError::NoClientSslFlagFromServer, "tls_unsupported"),
    ] {
        assert_eq!(Fault::from(Error::Driver(driver)).reason, reason);
    }
}

#[tokio::test]
async fn ca_limits() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ca");
    let path = file.to_str().unwrap();
    assert_eq!(
        ca(dir.path().to_str().unwrap()).await.unwrap_err().reason,
        "ca_invalid"
    );
    tokio::fs::write(path, b"private").await.unwrap();
    let err = ca(path).await.unwrap_err();
    assert!(err.message.contains("PEM") && !err.message.contains("private"));
}

#[tokio::test]
async fn invalid_settings() {
    let mut ctx = Context::new(1);
    ctx.config()["tls"] = "maybe".into();
    assert_eq!(Db::open(&ctx).await.err().unwrap().reason, "invalid_input");
    *ctx.config() = serde_json::json!({"host":"[::1]"});
    assert_eq!(address(ctx.connection().unwrap()).unwrap(), ("::1", 3306));
    ctx.config()["port"] = 65536.into();
    assert!(
        address(ctx.connection().unwrap())
            .unwrap_err()
            .message
            .contains("端口")
    );
    ctx.config()["host"] = "".into();
    assert!(
        address(ctx.connection().unwrap())
            .unwrap_err()
            .message
            .contains("主机")
    );
    ctx.connection = None;
    assert!(!Db::same(&ctx, &ctx));
    assert_eq!(Db::open(&ctx).await.err().unwrap().reason, "invalid_input");
    let pem = rustls::pki_types::pem::Error::Base64Decode("private".into());
    assert_eq!(
        Fault::from(Error::from(mysql_async::TlsError::Pem(pem))).reason,
        "ca_invalid"
    );
}

#[tokio::test(start_paused = true)]
async fn deadline_and_values() {
    use mysql_async::Value;
    for (value, want) in [
        (Value::UInt(u64::MAX), Some(u64::MAX.to_string())),
        (Value::Float(1.25), Some("1.25".into())),
        (Value::Double(0.5), Some("0.5".into())),
        (Value::Time(false, 0, 0, 0, 0, 0), None),
    ] {
        assert_eq!(value_text(&value), want);
    }
    assert!(
        validate_ca(Err(ErrorKind::PermissionDenied.into()))
            .unwrap_err()
            .message
            .contains("权限")
    );
    let elapsed = || timeout(QUERY, std::future::pending::<()>());
    assert_eq!(
        query_timeout(elapsed().await.unwrap_err()).reason,
        "timeout"
    );
    assert_eq!(
        login_timeout(elapsed().await.unwrap_err()).reason,
        "connect_timeout"
    );
}

pub(crate) async fn lost_sessions(port: u16) {
    let mut ctx = Context::new(port);
    let mut db = ctx.db().await;
    db.close().await;
    assert_eq!(db.one("SELECT 1").await.unwrap_err().reason, "disconnected");
    db.reopen().await.unwrap();
    assert_eq!(
        db.verify_password("wrong-private", "root")
            .await
            .unwrap_err()
            .reason,
        "verification"
    );
    assert_eq!(
        db.verify_password("", "other").await.unwrap_err().reason,
        "verification"
    );
    assert!(!ctx.messages().contains("wrong-private"));
    ctx.replace("SELECT VERSION()", "SELECT NULL");
    assert_eq!(Db::open(&ctx).await.err().unwrap().reason, "protocol");
    tokio::time::pause();
    let (result, ()) = tokio::join!(biased;db.rows("SELECT 1",(),QUERY),tokio::time::advance(QUERY+GRACE+Duration::from_secs(1)));
    tokio::time::resume();
    assert_eq!(result.unwrap_err().reason, "timeout");
    assert!(db.timed_out() && db.session().is_none());
    db.close().await;
    assert_eq!(
        db.rows("SELECT 1", (), QUERY).await.unwrap_err().reason,
        "timeout"
    );
}
