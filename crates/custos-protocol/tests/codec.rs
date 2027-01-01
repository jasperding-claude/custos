use custos_protocol::*;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

type Test = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn cancelled_read_and_multiple_lines() -> Test {
    let (mut tx, rx) = duplex(512);
    let mut reader = MessageReader::new(rx);
    tx.write_all(br#"{"jsonrpc":"2."#).await?;
    tokio::select! {
        biased;
        _ = reader.read()=> return Err("premature completion".into()),
        _ = std::future::ready(())=>{}
    }
    tx.write_all(
        b"0\",\"method\":\"shutdown\",\"id\":1}\n{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":null}\n",
    )
    .await?;
    drop(tx);
    assert!(matches!(
        reader.read().await?,
        Some(Message::Request { .. })
    ));
    assert!(matches!(
        reader.read().await?,
        Some(Message::Response { .. })
    ));
    assert_eq!(reader.read().await?, None);
    Ok(())
}

#[tokio::test]
async fn malformed_lines() {
    assert!(matches!(
        MessageReader::new(&b"{\"jsonrpc\":\"2.0\",\"method\":\"\xff\"}\n"[..])
            .read()
            .await,
        Err(Error::InvalidMessage)
    ));
    assert!(matches!(
        MessageReader::new(&b"{}"[..]).read().await,
        Err(Error::Truncated)
    ));
}

#[tokio::test]
async fn byte_limit() -> Test {
    const LIMIT: usize = 4 * 1024 * 1024;
    let response = |s: String| Message::Response {
        id: Id::Null,
        outcome: Ok(json!(s)),
    };
    let overhead = serde_json::to_vec(&response(String::new()))?.len();
    let mut payload = "a".repeat(LIMIT - overhead);
    let msg = response(payload.clone());
    let mut bytes = Vec::new();
    write_message(&mut bytes, &msg).await?;
    assert_eq!(bytes.len(), LIMIT + 1);
    assert_eq!(bytes.pop(), Some(b'\n'));
    bytes.push(b'\n');
    assert_eq!(MessageReader::new(&bytes[..]).read().await?, Some(msg));
    payload.push('a');
    let mut out = Vec::new();
    assert!(matches!(
        write_message(&mut out, &response(payload)).await,
        Err(Error::TooLong)
    ));
    assert!(out.is_empty());
    bytes.insert(LIMIT - 2, b'a');
    assert!(matches!(
        MessageReader::new(&bytes[..]).read().await,
        Err(Error::TooLong)
    ));
    bytes.pop();
    let (_tx, rx) = duplex(1);
    let mut reader = MessageReader::new(bytes.as_slice().chain(rx));
    tokio::select! {
        biased;
        result=reader.read()=>assert!(matches!(result,Err(Error::TooLong))),
        _=std::future::ready(())=>return Err("waiting for newline".into())
    }
    Ok(())
}

#[tokio::test]
async fn closed_peer_and_scalar_params() {
    let shutdown = |params| Message::Request {
        id: Id::Null,
        method: "shutdown".into(),
        params,
    };
    let (mut tx, rx) = duplex(16);
    let error = write_message(&mut tx, &shutdown(Some(json!(1)))).await;
    assert!(matches!(error, Err(Error::InvalidMessage)));
    drop(rx);
    let error = write_message(&mut tx, &shutdown(None)).await;
    assert!(matches!(
        error,
        Err(Error::Io(std::io::ErrorKind::BrokenPipe))
    ));
}
