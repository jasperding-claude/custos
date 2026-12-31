use super::*;

#[tokio::test]
async fn forwarding_ends_with_its_senders_and_marks_private_calls() {
    let private = std::sync::atomic::AtomicBool::new(false);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let bytes = |text: &str| custos_protocol::Secret::new(text.as_bytes().to_vec());
    let _ = tx.send(Outbound::Invoke(bytes("one"), false));
    let _ = tx.send(Outbound::Invoke(bytes("two"), true));
    let _ = tx.send(Outbound::Invoke(bytes("three"), false));
    drop(tx);
    let mut written = Vec::new();
    let result = forward(&mut written, &mut rx, &private).await;
    assert!(result.is_ok());
    assert_eq!(written, b"onetwothree");
    assert!(private.load(std::sync::atomic::Ordering::Acquire));
}
