//! 网络图的构造。节点与连线结构见 docs/protocol.md。
use super::*;
use std::{collections::HashMap, net::Ipv4Addr};

pub const LOCAL: &str = "local";

/// 按 ID 去重并保持插入顺序。
#[derive(Default)]
pub struct Graph {
    nodes: Vec<Value>,
    edges: Vec<Value>,
    index: HashMap<String, usize>,
    links: HashMap<String, usize>,
}

impl Graph {
    pub fn new(address: Option<Ipv4Addr>) -> Self {
        let mut graph = Self::default();
        graph.node(
            LOCAL,
            json!({"label":"本机","address":address,"kind":"local"}),
        );
        graph
    }

    /// 节点已存在时只补充字段，但不把主机或网关降级为普通路由跳。
    pub fn node(&mut self, id: &str, fields: Value) {
        let i = *self.index.entry(id.into()).or_insert_with(|| {
            self.nodes.push(json!({"id":id}));
            self.nodes.len() - 1
        });
        merge(&mut self.nodes[i], fields);
    }

    /// 同一 ID 的连线保留先写入的字段。
    pub fn edge(&mut self, id: &str, source: &str, target: &str, fields: Value) {
        let i = *self.links.entry(id.into()).or_insert_with(|| {
            self.edges
                .push(json!({"id":id,"source":source,"target":target}));
            self.edges.len() - 1
        });
        merge(&mut self.edges[i], fields);
    }

    fn link(&mut self, source: &str, target: &str, fields: Value) {
        self.edge(&format!("{source}>{target}"), source, target, fields);
    }

    /// 与本机同网段，无需经过路由。
    pub fn direct(&mut self, host: Ipv4Addr) {
        let fields = json!({"protocol":"route","status":"ok","message":"与本机同网段"});
        self.link(LOCAL, &host.to_string(), fields);
    }

    /// 合并一条到 `host` 的路径，返回 `host` 之前最后一个已知节点。
    pub fn path(&mut self, host: Ipv4Addr, hops: &[icmp::Hop]) -> String {
        let mut last = LOCAL.to_string();
        let mut silent: Vec<u64> = vec![];
        let end = hops
            .iter()
            .position(|h| h.ip() == Some(host.into()))
            .unwrap_or(hops.len());
        for hop in &hops[..end] {
            let Some(ip) = hop.ip() else {
                silent.push(hop.n);
                continue;
            };
            let id = ip.to_string();
            self.node(&id, json!({"label":id,"address":id,"kind":"hop"}));
            self.span(&last, &id, &silent, hop_metrics(hop));
            silent.clear();
            last = id;
        }
        let target = host.to_string();
        if let Some(hop) = hops.get(end) {
            self.span(&last, &target, &silent, hop_metrics(hop));
        } else {
            // 目标由其他方式确认存活，只是路由追踪没有到达。
            let message = match silent.first() {
                Some(n) => format!("路由追踪从第 {n} 跳起无响应"),
                None => "路由追踪未到达目标".into(),
            };
            let fields = json!({"protocol":"route","status":"unverified","message":message});
            self.link(&last, &target, fields);
        }
        last
    }

    // 不响应的跳没有地址。以前后两个已知节点和跳数共同标识，
    // 位置不同的未知跳不会合并，两端相同的才视为同一个。
    fn span(&mut self, from: &str, to: &str, silent: &[u64], fields: Value) {
        let mut last = from.to_string();
        for n in silent {
            let id = format!("unknown:{from}>{to}:{n}");
            self.node(
                &id,
                json!({"label":format!("第 {n} 跳（无响应）"),"kind":"hop"}),
            );
            let gap = json!({"protocol":"route","status":"unverified","message":"该跳未响应"});
            self.link(&last, &id, gap);
            last = id;
        }
        self.link(&last, to, fields);
    }

    /// 未单独追踪的主机。只根据同网段代表主机推测，不能当作事实。
    pub fn assumed(&mut self, from: &str, host: Ipv4Addr, message: &str) {
        let fields = json!({"protocol":"route","status":"unverified","message":message});
        self.link(from, &host.to_string(), fields);
    }

    pub fn finish(self) -> Value {
        json!({"nodes":self.nodes,"edges":self.edges})
    }
}

/// 从质量指标中取出连线所需的部分，省略没有数值的项。
pub fn metrics(row: &Value) -> Value {
    let mut out = json!({});
    let keys = [
        "loss_percent",
        "avg_ms",
        "p95_ms",
        "jitter_ms",
        "up_mbps",
        "down_mbps",
    ];
    for key in keys {
        if let Some(n) = row[key].as_f64() {
            out[key] = json!(rounded(n));
        }
    }
    out
}

fn merge(target: &mut Value, fields: Value) {
    let (Some(target), Value::Object(fields)) = (target.as_object_mut(), fields) else {
        return;
    };
    for (key, value) in fields {
        target.entry(key).or_insert(value);
    }
}

fn hop_metrics(hop: &icmp::Hop) -> Value {
    let times: Vec<_> = hop.times.iter().flatten().copied().collect();
    if times.is_empty() {
        return json!({"protocol":"route","status":"unverified"});
    }
    let avg = rounded(times.iter().sum::<f64>() / times.len() as f64);
    json!({"protocol":"route","status":"ok","metrics":{"avg_ms":avg}})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn hops(path: &[&str]) -> Vec<icmp::Hop> {
        path.iter()
            .enumerate()
            .map(|(i, ip)| icmp::Hop {
                n: i as u64 + 1,
                address: (*ip != "*").then(|| ip.to_string()),
                times: vec![(*ip != "*").then_some(1.5)],
            })
            .collect()
    }

    fn ids(graph: &Value, kind: &str) -> Vec<String> {
        graph[kind]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v["id"].as_str().map(str::to_owned))
            .collect()
    }

    #[test]
    fn merges_paths() {
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap_or(Ipv4Addr::UNSPECIFIED);
        let mut g = Graph::new(Some(ip("10.0.0.5")));
        for host in ["10.0.0.9", "10.1.0.8", "10.2.0.8", "10.3.0.8"] {
            g.node(host, json!({"label":host,"address":host,"kind":"host"}));
        }
        g.direct(ip("10.0.0.9"));
        // 共享首跳，且同一未知跳两端相同时合并。
        for _ in 0..2 {
            let last = g.path(
                ip("10.1.0.8"),
                &hops(&["10.0.0.1", "*", "10.1.0.1", "10.1.0.8"]),
            );
            assert_eq!(last, "10.1.0.1");
        }
        assert_eq!(
            g.path(ip("10.2.0.8"), &hops(&["10.0.0.1", "*", "10.2.0.8"])),
            "10.0.0.1"
        );
        // 未到达目标，尾部未知跳不产生节点。
        assert_eq!(
            g.path(ip("10.3.0.8"), &hops(&["10.0.0.1", "*", "*"])),
            "10.0.0.1"
        );
        g.assumed("10.1.0.1", ip("10.1.0.8"), "不应覆盖已证实的连线");
        let out = g.finish();
        let nodes = ids(&out, "nodes").into_iter().collect::<BTreeSet<_>>();
        assert!(
            nodes.iter().map(String::as_str).eq([
                "10.0.0.1",
                "10.0.0.9",
                "10.1.0.1",
                "10.1.0.8",
                "10.2.0.8",
                "10.3.0.8",
                "local",
                "unknown:10.0.0.1>10.1.0.1:2",
                "unknown:10.0.0.1>10.2.0.8:2",
            ]),
            "{nodes:?}"
        );
        let edges = out["edges"].as_array().cloned().unwrap_or_default();
        assert_eq!(edges.len(), 8);
        let find = |s: &str, t: &str| {
            edges
                .iter()
                .find(|e| e["source"] == s && e["target"] == t)
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(find("local", "10.0.0.1")["metrics"]["avg_ms"], 1.5);
        assert_eq!(find("10.1.0.1", "10.1.0.8")["status"], "ok");
        let lost = find("10.0.0.1", "10.3.0.8");
        assert_eq!(lost["status"], "unverified");
        assert!(
            lost["message"]
                .as_str()
                .is_some_and(|m| m.contains("第 2 跳"))
        );
        // 所有连线的端点都存在。
        for e in &edges {
            for end in ["source", "target"] {
                assert!(nodes.iter().any(|n| e[end] == n.as_str()), "{e}");
            }
        }
    }
}
