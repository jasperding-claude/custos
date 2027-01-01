use super::*;
use hickory_resolver::{
    TokioResolver,
    config::{NameServerConfig, ResolverConfig},
    net::{DnsError, NetError, runtime::TokioRuntimeProvider},
    proto::op::ResponseCode,
    proto::rr::RecordType,
    system_conf::read_system_conf,
};

pub async fn system() -> Result<ResolverConfig> {
    read_config(read_system_conf).await
}
async fn read_config<T: Send + 'static, E: Send + 'static>(
    read: impl FnOnce() -> std::result::Result<(ResolverConfig, T), E> + Send + 'static,
) -> Result<ResolverConfig> {
    tokio::task::spawn_blocking(read)
        .await
        .ok()
        .and_then(|r| r.ok())
        .map(|(c, _)| c)
        .ok_or_else(|| failed("无法读取系统 DNS 配置"))
}

pub async fn lookup(task: &Task, v: &Value) -> Result {
    lookup_with(task, v, system()).await
}

async fn lookup_with(
    task: &Task,
    v: &Value,
    system_config: impl Future<Output = Result<ResolverConfig>>,
) -> Result {
    let domain = v["domain"]
        .as_str()
        .filter(|s| probe::valid_domain(s, true))
        .ok_or_else(invalid)?;
    let kind = match v.get("record_type").map(Value::as_str).unwrap_or(Some("A")) {
        Some(t @ ("A" | "AAAA" | "CNAME" | "MX" | "NS" | "TXT" | "SOA" | "PTR" | "SRV")) => {
            t.parse::<RecordType>().ok().ok_or_else(invalid)?
        }
        _ => return Err(invalid()),
    };
    let config = match v.get("server") {
        Some(s) => ResolverConfig::from_name_servers(vec![NameServerConfig::udp_and_tcp(
            s.as_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(invalid)?,
        )]),
        None => system_config.await?,
    };
    let start = Instant::now();
    let result = query(config, domain, kind, Duration::from_secs(8)).await;
    let delay = probe::ms(start);
    let msg = result
        .as_ref()
        .map(|_| "解析成功")
        .unwrap_or_else(|e| &e.message);
    task.log(
        result.is_ok(),
        format!("{domain} {kind} 端口 53 第 1 次：{msg} {delay:.3} 毫秒"),
    )
    .await;
    result
}

async fn query(config: ResolverConfig, domain: &str, kind: RecordType, limit: Duration) -> Result {
    let mut builder = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default());
    builder.options_mut().attempts = 1;
    let resolver = builder.build().ok().ok_or(failed("DNS 配置无效"))?;
    let start = Instant::now();
    let answer = timeout(
        limit,
        resolver.lookup(format!("{}.", domain.trim_end_matches('.')), kind),
    )
    .await;
    let delay = probe::ms(start);
    let records = answer
        .map_err(|_| failed("DNS 服务器无响应"))?
        .map_err(query_error)?;
    let rows = records
        .answers()
        .iter()
        .map(|r| {
            json!({
                "name": r.name.to_string(),
                "type": r.record_type().to_string(),
                "value": r.data.to_string(),
                "ttl": r.ttl,
                "ms": delay
            })
        })
        .collect();
    Ok(table(
        &[
            ("name", "名称"),
            ("type", "类型"),
            ("value", "记录"),
            ("ttl", "有效期（秒）"),
            ("ms", "耗时（毫秒）"),
        ],
        rows,
    ))
}

fn query_error(e: NetError) -> RpcError {
    failed(match e {
        NetError::Dns(DnsError::NoRecordsFound(n)) => match n.response_code {
            ResponseCode::NXDomain => "域名不存在",
            ResponseCode::NoError => "域名存在但无此类型记录",
            _ => "DNS 服务器返回错误",
        },
        NetError::Dns(DnsError::ResponseCode(ResponseCode::Refused)) => "DNS 服务器拒绝请求",
        NetError::Timeout => "DNS 服务器无响应",
        _ => "DNS 服务器返回错误",
    })
}

#[tokio::test]
async fn local_record() -> std::result::Result<(), Box<dyn std::error::Error>> {
    use hickory_resolver::proto::{
        op::{Message, MessageType},
        rr::{RData, Record, rdata::A},
    };
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let addr = socket.local_addr()?;
    for (code, expected) in [
        (ResponseCode::NXDomain, "域名不存在"),
        (ResponseCode::NoError, "域名存在但无此类型记录"),
        (ResponseCode::Refused, "DNS 服务器拒绝请求"),
        (ResponseCode::ServFail, "DNS 服务器返回错误"),
        (ResponseCode::NoError, ""),
    ] {
        let mut ns = NameServerConfig::udp(addr.ip());
        ns.connections[0].port = addr.port();
        let config = ResolverConfig::from_name_servers(vec![ns]);
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let server = async {
            loop {
                let mut buf = [0; 2048];
                let (size, peer) = tokio::select! {
                    _=&mut stopped=>break,
                    packet=socket.recv_from(&mut buf)=>packet?,
                };
                let mut answer = Message::from_vec(&buf[..size])?;
                let name = answer.queries[0].name().clone();
                answer.metadata.message_type = MessageType::Response;
                answer.metadata.recursion_available = true;
                answer.metadata.response_code = code;
                if expected.is_empty() {
                    answer.add_answer(Record::from_rdata(name, 42, RData::A(A::new(192, 0, 2, 1))));
                }
                socket.send_to(&answer.to_vec()?, peer).await?;
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let lookup = query(
            config,
            "a.example.com",
            RecordType::A,
            Duration::from_secs(1),
        );
        let (result, served) = tokio::join!(
            async {
                let result = lookup.await;
                let _ = stop.send(());
                result
            },
            server
        );
        served?;
        if !expected.is_empty() {
            assert_eq!(result.err().map(|e| e.message).as_deref(), Some(expected));
            continue;
        }
        let output = result.map_err(|e| e.message)?;
        assert_eq!(output["rows"][0]["ttl"], 42);
        assert_eq!(output["rows"][0]["value"], "192.0.2.1");
    }
    let mut ns = NameServerConfig::udp(addr.ip());
    ns.connections[0].port = addr.port();
    let config = ResolverConfig::from_name_servers(vec![ns]);
    let silent = query(
        config,
        "a.example.com",
        RecordType::A,
        Duration::from_millis(100),
    )
    .await;
    assert_eq!(
        silent.err().map(|e| e.message).as_deref(),
        Some("DNS 服务器无响应")
    );
    Ok(())
}

#[cfg(test)]
#[path = "tests/resolver.rs"]
mod resolver;
