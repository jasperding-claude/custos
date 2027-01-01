use super::*;

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, date_time_ymd};

#[allow(deprecated, reason = "Use the same provider as the diagnostic client")]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

fn name() -> ServerName<'static> {
    ServerName::try_from("localhost").unwrap()
}

#[test]
fn certificates() {
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut roots = RootCertStore::empty();
    assert_eq!(
        configuration(roots.clone(), provider().into())
            .unwrap_err()
            .message,
        "根证书加载失败"
    );
    roots.add(issuer.der().clone()).unwrap();
    let mut bad = provider();
    bad.cipher_suites.clear();
    assert_eq!(
        configuration(roots.clone(), bad.into())
            .unwrap_err()
            .message,
        "无法启用 TLS"
    );
    let (_, verifier) = configuration(roots, provider().into()).unwrap();
    assert_eq!(
        report(&[], &name(), &verifier).unwrap_err().message,
        "服务端未提供证书"
    );
    assert_eq!(
        report(&[CertificateDer::from(vec![0])], &name(), &verifier)
            .unwrap_err()
            .message,
        "无法读取证书"
    );
    for future in [false, true] {
        let mut params = CertificateParams::new(vec!["localhost".into()]).unwrap();
        if future {
            params.not_before = date_time_ymd(3000, 1, 1);
        }
        let cert = params
            .signed_by(&KeyPair::generate().unwrap(), &issuer)
            .unwrap();
        let items = report(
            &[cert.der().clone(), issuer.der().clone()],
            &name(),
            &verifier,
        )
        .unwrap();
        let conclusion = items.last().unwrap()["value"].as_str().unwrap();
        if future {
            assert!(conclusion.contains("尚未生效") && conclusion.contains("校验未通过"));
        } else {
            assert_eq!(conclusion, "通过");
        }
    }
    assert_eq!(version(None), "未知");
}

#[tokio::test(start_paused = true)]
async fn failures() {
    let task = Task::recording();
    let addr: SocketAddr = ([127, 0, 0, 1], 1).into();
    let invalid_name = json!({"host":"127.0.0.1","port":1,"sni":"a.123"});
    assert_eq!(
        inspect(&task, &invalid_name).await.unwrap_err().code,
        code::INVALID_PARAMS
    );
    for (addresses, why) in [(Err("dns"), "dns"), (Ok(vec![addr.ip(); 51]), "地址过多")] {
        assert!(
            inspect_addresses(&task, "local", 1, name(), Instant::now(), addresses)
                .await
                .unwrap_err()
                .message
                .contains(why)
        );
    }
    for silent in [false, true] {
        let (socket, peer) = tokio::io::duplex(8192);
        let (config, verifier) = configuration(
            RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
            provider().into(),
        )
        .unwrap();
        let _peer = silent.then_some(peer);
        let e = negotiate(socket, name(), addr, config, verifier)
            .await
            .unwrap_err();
        assert!(e.message.contains(if silent {
            "握手超时"
        } else {
            "握手失败"
        }));
    }
}

#[tokio::test]
async fn fallback() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec!["localhost".into()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider().into())
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let server = async {
        let (socket, _) = listener.accept().await.unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(config))
            .accept(socket)
            .await
            .unwrap()
    };
    let task = Task::recording();
    let client = inspect_addresses(
        &task,
        "localhost",
        addr.port(),
        name(),
        Instant::now(),
        Ok(vec![std::net::Ipv6Addr::LOCALHOST.into(), addr.ip()]),
    );
    let (output, _) = tokio::join!(client, server);
    let text = output.unwrap().to_string();
    assert!(text.contains("未连通地址") && text.contains("TLS 1.2"));
}
