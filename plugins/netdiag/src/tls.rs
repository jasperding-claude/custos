use super::*;
use std::{net::SocketAddr, sync::Arc};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        self, ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
        client::{
            WebPkiServerVerifier,
            danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
            verify_server_name,
        },
        pki_types::{CertificateDer, ServerName, UnixTime},
        server::ParsedCertificate,
    },
};
use x509_parser::prelude::*;

#[derive(Debug)]
struct Inspection(Arc<WebPkiServerVerifier>);
impl ServerCertVerifier for Inspection {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls12_signature(msg, cert, sig)
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls13_signature(msg, cert, sig)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

fn report(
    chain: &[CertificateDer<'_>],
    name: &ServerName<'_>,
    verifier: &WebPkiServerVerifier,
) -> Result<Vec<Value>> {
    let (leaf, rest) = chain
        .split_first()
        .ok_or_else(|| failed("服务端未提供证书"))?;
    let check = verifier.verify_server_cert(leaf, rest, name, &[], UnixTime::now());
    let mut issues = vec![];
    let mut items = vec![
        item("根证书来源", "内置 Mozilla 根证书（webpki-roots）"),
        item("受信任", check.is_ok()),
    ];
    if let Ok(parsed) = ParsedCertificate::try_from(leaf)
        && verify_server_name(&parsed, name).is_err()
    {
        issues.push("域名或 IP 不匹配");
    }
    for (i, der) in chain.iter().enumerate() {
        let (_, cert) = X509Certificate::from_der(der).map_err(|_| failed("无法读取证书"))?;
        let v = cert.validity();
        let validity = if v.not_after < ASN1Time::now() {
            "已过期"
        } else if v.not_before > ASN1Time::now() {
            "尚未生效"
        } else {
            "有效期内"
        };
        let self_signed = cert.subject() == cert.issuer() && cert.verify_signature(None).is_ok();
        if i == 0 {
            if self_signed {
                issues.push("自签名证书")
            }
            if validity != "有效期内" {
                issues.push(validity)
            }
        }
        items.push(item(
            &format!("证书链第 {} 项", i + 1),
            format!(
                "主题 {}，签发者 {}，序列号 {}，有效期 {} 至 {}，{validity}{}",
                cert.subject(),
                cert.issuer(),
                cert.raw_serial_as_string(),
                v.not_before,
                v.not_after,
                if self_signed { "，自签名" } else { "" }
            ),
        ));
    }
    if let Err(e) = check {
        issues.push(match e {
            Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer) => "签发者不受信任",
            Error::InvalidCertificate(rustls::CertificateError::ExpiredContext { .. }) => {
                "证书链中存在过期证书"
            }
            _ => "证书校验未通过",
        });
    }
    items.push(item(
        "校验结论",
        if issues.is_empty() {
            "通过".into()
        } else {
            issues.join("、")
        },
    ));
    Ok(items)
}

async fn handshake(addr: SocketAddr, name: ServerName<'static>) -> Result<Vec<Value>> {
    let socket = probe::connect(addr, Duration::from_secs(5))
        .await
        .map_err(failed)?;
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[allow(
        deprecated,
        reason = "Diagnostic handshakes use the ring provider without post-quantum algorithms"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let (config, verifier) = configuration(roots, provider)?;
    negotiate(socket, name, addr, config, verifier).await
}

fn configuration(
    roots: RootCertStore,
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> Result<(ClientConfig, Arc<WebPkiServerVerifier>)> {
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|_| failed("根证书加载失败"))?;
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| failed("无法启用 TLS"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Inspection(verifier.clone())))
        .with_no_client_auth();
    Ok((config, verifier))
}

async fn negotiate(
    socket: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    name: ServerName<'static>,
    addr: SocketAddr,
    config: ClientConfig,
    verifier: Arc<WebPkiServerVerifier>,
) -> Result<Vec<Value>> {
    let stream = timeout(
        Duration::from_secs(8),
        TlsConnector::from(Arc::new(config)).connect(name.clone(), socket),
    )
    .await
    .map_err(|_| failed("TLS 握手超时"))?
    .map_err(
        |e| match e.get_ref().and_then(|e| e.downcast_ref::<Error>()) {
            Some(
                Error::AlertReceived(rustls::AlertDescription::ProtocolVersion)
                | Error::PeerIncompatible(_),
            ) => failed("TLS 协议不兼容，本工具仅支持 TLS 1.2/1.3，服务端可能仅支持 TLS 1.0/1.1"),
            _ => {
                failed("TLS 握手失败，请检查服务类型及协议版本（不支持仅启用 TLS 1.0/1.1 的服务）")
            }
        },
    )?;
    let conn = stream.get_ref().1;
    let mut items = report(
        conn.peer_certificates().unwrap_or_default(),
        &name,
        &verifier,
    )?;
    items.push(item("协议版本", version(conn.protocol_version())));
    items.push(item("校验名称", name.to_str().into_owned()));
    items.push(item("实际地址", addr.to_string()));
    Ok(items)
}

fn version(protocol: Option<rustls::ProtocolVersion>) -> &'static str {
    match protocol {
        Some(rustls::ProtocolVersion::TLSv1_3) => "TLS 1.3",
        Some(rustls::ProtocolVersion::TLSv1_2) => "TLS 1.2",
        _ => "未知",
    }
}

pub async fn inspect(task: &Task, v: &Value) -> Result {
    let host = probe::host(&v["host"])?;
    let port = integer(v, "port", 1, 65535, 0)? as u16;
    let name = ServerName::try_from(probe::host(v.get("sni").unwrap_or(&v["host"]))?.to_owned())
        .map_err(|_| invalid())?;
    let start = Instant::now();
    inspect_addresses(task, host, port, name, start, probe::addresses(host).await).await
}

async fn inspect_addresses(
    task: &Task,
    host: &str,
    port: u16,
    name: ServerName<'static>,
    start: Instant,
    addresses: std::result::Result<Vec<std::net::IpAddr>, &str>,
) -> Result {
    let ips = match addresses {
        Ok(ips) => ips,
        Err(e) => {
            task.log(false, format!("{host}:{port} 第 1 次：{e}")).await;
            return Err(failed(e));
        }
    };
    let dns = rounded(probe::ms(start));
    if ips.len() * 13 + 5 > LIMIT.as_secs() as usize {
        return Err(error(
            code::INVALID_PARAMS,
            "地址过多，请指定单个 IP 和 SNI",
        ));
    }
    let (success, errors) = probe::choose(&ips, |ip| {
        let name = name.clone();
        async move {
            let addr = SocketAddr::new(ip, port);
            let start = Instant::now();
            let result = handshake(addr, name).await;
            let msg = match &result {
                Ok(_) => format!("握手完成 {:.3} 毫秒", probe::ms(start)),
                Err(e) => e.message.clone(),
            };
            task.log(result.is_ok(), format!("{host} {addr} 第 1 次：{msg}"))
                .await;
            result
        }
    })
    .await;
    let (_, mut items) = success.ok_or_else(|| failed(&errors.join("、")))?;
    items.push(item("解析耗时（毫秒）", dns));
    if !errors.is_empty() {
        items.push(item("未连通地址", errors.join("、")));
    }
    Ok(json!({"items":items}))
}

#[cfg(test)]
#[path = "tests/certificates.rs"]
mod certificates;
