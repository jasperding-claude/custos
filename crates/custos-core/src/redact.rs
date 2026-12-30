use custos_protocol::{Connection, Secret};
use serde_json::Value;

/// 仅在发送 action.invoke 时将敏感字段转换为协议规定的明文。
pub(crate) fn wire(c: &Connection) -> Value {
    fn expose(fields: &custos_protocol::Secrets) -> Value {
        Value::Object(
            fields
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.expose().clone())))
                .collect(),
        )
    }
    let mut value = serde_json::json!({"id":c.id,"name":c.name,"config":c.config});
    value["secrets"] = expose(&c.secrets);
    value["staged"] = c.staged.as_ref().map_or(Value::Null, expose);
    value
}

pub(crate) struct Redactor(Vec<Secret>);
impl Redactor {
    pub fn new(connection: &Value) -> Self {
        let mut patterns = Vec::new();
        for part in ["secrets", "staged"] {
            if let Some(fields) = connection[part].as_object() {
                for s in fields
                    .values()
                    .filter_map(Value::as_str)
                    .filter(|s| s.chars().count() >= 6)
                {
                    patterns.push(Secret::new(s.to_owned()));
                    // 日志内容还可能是插件自行编码过的一段 JSON。
                    let mut escaped = Value::String(s.into()).to_string();
                    escaped.remove(0);
                    escaped.pop();
                    if escaped != s {
                        patterns.push(Secret::new(escaped));
                    }
                }
            }
        }
        patterns.sort_by_key(|s| std::cmp::Reverse(s.expose().len()));
        Self(patterns)
    }
    pub fn path(&mut self, path: &str) {
        self.0.push(Secret::new(path.replace('\\', "\\\\")));
        self.0.push(Secret::new(path.into()));
    }
    pub fn text(&self, s: &mut String) {
        for pattern in &self.0 {
            if s.contains(pattern.expose()) {
                *s = s.replace(pattern.expose(), "***");
            }
        }
    }
    pub fn value(&self, value: &mut Value) {
        if self.0.is_empty() {
            return;
        }
        match value {
            Value::String(s) => self.text(s),
            Value::Array(a) => {
                for item in a {
                    self.value(item)
                }
            }
            Value::Object(o) => {
                for (mut key, mut v) in std::mem::take(o) {
                    self.text(&mut key);
                    self.value(&mut v);
                    o.insert(key, v);
                }
            }
            _ => (),
        }
    }
}

pub fn clear(connection: &mut Value) {
    for part in ["secrets", "staged"] {
        if let Some(fields) = connection.get_mut(part).and_then(Value::as_object_mut) {
            for value in fields.values_mut() {
                if let Value::String(s) = value.take() {
                    drop(Secret::new(s));
                }
            }
        }
    }
}
