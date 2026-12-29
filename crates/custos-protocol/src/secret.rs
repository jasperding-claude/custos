use serde::{Deserialize, Serialize, Serializer};
use zeroize::Zeroize;

/// 仅在调用驱动、加解密和构造专用协议消息时显式取值。
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct Secret<T: Zeroize = String>(T);

impl<T: Zeroize> Secret<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }
    pub fn expose(&self) -> &T {
        &self.0
    }
    pub fn expose_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
impl<T: Zeroize> Drop for Secret<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}
impl<T: Zeroize> std::fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}
impl<T: Zeroize> Serialize for Secret<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("***")
    }
}

pub type Secrets = std::collections::BTreeMap<String, Secret>;

/// 连接没有通用序列化实现，只有核心可以显式构造调用消息。
#[derive(Deserialize)]
pub struct Connection {
    pub id: Option<i64>,
    pub name: String,
    pub config: serde_json::Value,
    pub secrets: Secrets,
    pub staged: Option<Secrets>,
}
crate::redacted_debug!(Connection);

#[test]
fn no_implicit_disclosure() {
    let s = Secret::new(String::from("private-value"));
    assert_eq!(format!("{s:?}"), "***");
    assert_eq!(serde_json::json!(s), "***");
}
