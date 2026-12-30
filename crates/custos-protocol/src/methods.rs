use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod method {
    pub const INITIALIZE: &str = "initialize";
    pub const ACTION_INVOKE: &str = "action.invoke";
    pub const ACTION_CANCEL: &str = "action.cancel";
    pub const SHUTDOWN: &str = "shutdown";
    pub const TASK_PROGRESS: &str = "task.progress";
    pub const TASK_LOG: &str = "task.log";
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InitializeParams {
    pub protocol_versions: Vec<u32>,
    pub core_version: String,
    pub data_dir: String,
    pub locale: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InitializeResult {
    pub protocol_version: u32,
    pub plugin: PluginInfo,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub id: String,
    pub version: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InvokeParams {
    pub task_id: String,
    pub action: String,
    pub input: Value,
    pub connection: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<Artifact>,
    /// 执行前自动备份的编号与摘要。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_before: Option<BackupBefore>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct BackupBefore {
    pub id: i64,
    pub summary: Value,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub summary: Value,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct InvokeResult {
    pub output: Value,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct CancelParams {
    pub task_id: String,
}

/// shutdown 无参数，单元类型编码为 JSON null。
pub type ShutdownResult = ();

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressParams {
    pub task_id: String,
    #[serde(with = "percent")]
    pub percent: Option<u8>,
    pub message: String,
}

mod percent {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    fn check(value: Option<u8>) -> Result<Option<u8>, &'static str> {
        if value.is_some_and(|p| p > 100) {
            Err("invalid percent")
        } else {
            Ok(value)
        }
    }
    pub fn serialize<S: Serializer>(value: &Option<u8>, s: S) -> Result<S::Ok, S::Error> {
        check(*value)
            .map_err(serde::ser::Error::custom)?
            .serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
        check(Option::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct LogParams {
    pub task_id: String,
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

crate::redacted_debug!(
    Artifact,
    BackupBefore,
    InitializeParams,
    InvokeParams,
    InvokeResult,
    CancelParams,
    ProgressParams,
    LogParams
);
