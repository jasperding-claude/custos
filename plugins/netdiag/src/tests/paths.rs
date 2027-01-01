use super::*;

#[test]
fn incomplete_path() {
    let mut g = Graph::new(None);
    g.node(LOCAL, Value::Null);
    g.path(Ipv4Addr::LOCALHOST, &[]);
    let v = g.finish();
    assert_eq!(v["nodes"][0]["label"], "本机");
    assert_eq!(v["edges"][0]["message"], "路由追踪未到达目标");
    assert_eq!(
        hop_metrics(&icmp::Hop {
            n: 1,
            address: None,
            times: vec![None]
        })["status"],
        "unverified"
    );
}
