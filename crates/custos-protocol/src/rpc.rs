use crate::Error;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;

pub mod code {
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;
    pub const CANCELLED: i32 = -32001;
    pub const ACTION_NOT_FOUND: i32 = -32002;
    pub const CONNECTION_FAILED: i32 = -32003;
    pub const AUTH_FAILED: i32 = -32004;
    pub const TOOL_MISSING: i32 = -32005;
    pub const EXECUTION_FAILED: i32 = -32006;
}

#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    String(String),
    Number(serde_json::Number),
    Null,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub data: Option<Value>,
}

#[derive(Clone, PartialEq, Deserialize)]
#[serde(try_from = "Envelope")]
pub enum Message {
    Request {
        id: Id,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Response {
        id: Id,
        outcome: Result<Value, RpcError>,
    },
}

crate::redacted_debug!(Id, Message, RpcError);

impl Message {
    pub fn params_mut(&mut self) -> Option<&mut Value> {
        match self {
            Self::Request { params, .. } | Self::Notification { params, .. } => params.as_mut(),
            Self::Response { .. } => None,
        }
    }
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct Envelope {
    jsonrpc: String,
    #[serde(default, deserialize_with = "present")]
    id: Option<Id>,
    #[serde(default, deserialize_with = "present")]
    method: Option<String>,
    #[serde(default, deserialize_with = "present")]
    params: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    error: Option<Value>,
    #[serde(flatten)]
    _extra: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

impl TryFrom<Envelope> for Message {
    type Error = Error;
    fn try_from(e: Envelope) -> Result<Self, Error> {
        if e.jsonrpc != "2.0" || !valid_params(&e.params) {
            return Err(Error::InvalidMessage);
        }
        let params = e.params;
        match (e.id, e.method, e.result, e.error) {
            (Some(id), Some(method), None, None) => Ok(Self::Request { id, method, params }),
            (None, Some(method), None, None) => Ok(Self::Notification { method, params }),
            (Some(id), None, Some(value), None) if params.is_none() => Ok(Self::Response {
                id,
                outcome: Ok(value),
            }),
            (Some(id), None, None, Some(value)) if params.is_none() && value.is_object() => {
                let error = serde_json::from_value(value).map_err(|_| Error::InvalidMessage)?;
                Ok(Self::Response {
                    id,
                    outcome: Err(error),
                })
            }
            _ => Err(Error::InvalidMessage),
        }
    }
}

fn valid_params(params: &Option<Value>) -> bool {
    matches!(params, None | Some(Value::Object(_) | Value::Array(_)))
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("jsonrpc", "2.0")?;
        match self {
            Self::Request { method, params, .. } | Self::Notification { method, params } => {
                if !valid_params(params) {
                    return Err(serde::ser::Error::custom(Error::InvalidMessage));
                }
                if let Self::Request { id, .. } = self {
                    map.serialize_entry("id", id)?;
                }
                map.serialize_entry("method", method)?;
                if let Some(params) = params {
                    map.serialize_entry("params", params)?;
                }
            }
            Self::Response { id, outcome } => {
                map.serialize_entry("id", id)?;
                match outcome {
                    Ok(value) => map.serialize_entry("result", value)?,
                    Err(error) => map.serialize_entry("error", error)?,
                }
            }
        }
        map.end()
    }
}
