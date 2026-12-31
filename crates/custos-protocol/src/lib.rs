mod secret;
pub use secret::{Connection, Secret, Secrets};
mod codec;
mod manifest;
mod methods;
mod rpc;

pub use codec::{MessageReader, write_message};
pub use manifest::{Action, ConnectionSpec, Manifest, ResultView, Risk, View};
pub use methods::*;
pub use rpc::{Id, Message, RpcError, code};

pub const PROTOCOL_VERSION: u32 = 0;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("protocol I/O failed: {0:?}")]
    Io(std::io::ErrorKind),
    #[error("message exceeds 4 MiB")]
    TooLong,
    #[error("unterminated message")]
    Truncated,
    #[error("invalid JSON-RPC message")]
    InvalidMessage,
    #[error("invalid plugin manifest: {0}")]
    InvalidManifest(String),
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind())
    }
}

macro_rules! redacted_debug {
    ($($ty:ty),+) => {$(
        impl std::fmt::Debug for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($ty), " { .. }"))
            }
        }
    )+};
}
use redacted_debug;

pub const VIEW_PREFIX: &str = "view-";
