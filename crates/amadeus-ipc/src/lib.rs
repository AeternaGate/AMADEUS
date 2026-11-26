pub mod auth;
pub mod lock;
pub mod protocol;

pub const IPC_PROTOCOL_VERSION: u8 = 1;

#[derive(Debug, thiserror::Error)]
pub enum IpcError {
    #[error("unsupported IPC protocol version: expected {expected}, got {actual}")]
    UnsupportedVersion { expected: u8, actual: u8 },
    #[error("empty field `{0}` in IPC envelope")]
    EmptyField(&'static str),
    #[error("unknown IPC event_type: `{0}`")]
    UnknownEventType(String),
    #[error("invalid JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("invalid daemon.lock: {0}")]
    InvalidDaemonLock(&'static str),
    #[error("OS CSPRNG failure: {0}")]
    RngFailure(String),
}

pub use auth::{
    AuthReject, generate_ephemeral_token, is_valid_hex_token, validate_upgrade_headers,
};
pub use lock::DaemonLock;
pub use protocol::{
    Channel, ChatCancelPayload, ChatDeltaPayload, ChatDonePayload, ChatSendPayload,
    ConfigReloadPayload, IpcEnvelope, IpcEvent, MessageRole, ProviderHealthStatus,
    ProviderStatusPayload, SessionResetPayload, SessionSnapshotMessage, SessionSnapshotPayload,
    SystemErrorPayload, SystemPingPayload, SystemPongPayload, SystemRestartPayload,
    SystemRestartingPayload,
};
