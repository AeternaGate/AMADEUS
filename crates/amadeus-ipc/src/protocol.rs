use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use crate::{IPC_PROTOCOL_VERSION, IpcError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Channel {
    #[serde(rename = "tui")]
    Tui,
    #[serde(rename = "system")]
    System,
    #[serde(rename = "voice")]
    Voice,
    #[serde(rename = "minecraft:owner")]
    MinecraftOwner,
    #[serde(rename = "minecraft:guest")]
    MinecraftGuest,
}

impl Channel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tui => "tui",
            Self::System => "system",
            Self::Voice => "voice",
            Self::MinecraftOwner => "minecraft:owner",
            Self::MinecraftGuest => "minecraft:guest",
        }
    }

    pub const fn is_stage1_active(self) -> bool {
        matches!(self, Self::Tui | Self::System)
    }
}

fn deserialize_protocol_v1<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: Deserializer<'de>,
{
    let v = u8::deserialize(deserializer)?;
    if v != IPC_PROTOCOL_VERSION {
        return Err(serde::de::Error::custom(format!(
            "unsupported IPC protocol version: expected {IPC_PROTOCOL_VERSION}, got {v}"
        )));
    }
    Ok(v)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcEnvelope {
    #[serde(deserialize_with = "deserialize_protocol_v1")]
    pub v: u8,
    pub request_id: String,
    pub channel: Channel,
    pub event_type: String,
    pub payload: serde_json::Value,
    pub timestamp: DateTime<Utc>,
}

impl IpcEnvelope {
    pub fn new(
        request_id: impl Into<String>,
        channel: Channel,
        event: &IpcEvent,
    ) -> Result<Self, IpcError> {
        let env = Self {
            v: IPC_PROTOCOL_VERSION,
            request_id: request_id.into(),
            channel,
            event_type: event.event_type().to_owned(),
            payload: event.to_payload_value()?,
            timestamp: Utc::now(),
        };
        env.validate()?;
        Ok(env)
    }

    pub fn validate(&self) -> Result<(), IpcError> {
        if self.v != IPC_PROTOCOL_VERSION {
            return Err(IpcError::UnsupportedVersion {
                expected: IPC_PROTOCOL_VERSION,
                actual: self.v,
            });
        }
        if self.request_id.trim().is_empty() {
            return Err(IpcError::EmptyField("request_id"));
        }
        if self.event_type.trim().is_empty() {
            return Err(IpcError::EmptyField("event_type"));
        }
        Ok(())
    }

    pub fn from_json_str(raw: &str) -> Result<Self, IpcError> {
        let env: Self = serde_json::from_str(raw)?;
        env.validate()?;
        Ok(env)
    }

    pub fn to_json_string(&self) -> Result<String, IpcError> {
        self.validate()?;
        Ok(serde_json::to_string(self)?)
    }

    pub fn decode_event(&self) -> Result<IpcEvent, IpcError> {
        self.validate()?;
        let p = self.payload.clone();
        match self.event_type.as_str() {
            "system.ping" => Ok(IpcEvent::SystemPing(serde_json::from_value(p)?)),
            "system.restart" => Ok(IpcEvent::SystemRestart(serde_json::from_value(p)?)),
            "chat.send" => Ok(IpcEvent::ChatSend(serde_json::from_value(p)?)),
            "chat.cancel" => Ok(IpcEvent::ChatCancel(serde_json::from_value(p)?)),
            "session.reset" => Ok(IpcEvent::SessionReset(serde_json::from_value(p)?)),
            "config.reload" => Ok(IpcEvent::ConfigReload(serde_json::from_value(p)?)),
            "system.pong" => Ok(IpcEvent::SystemPong(serde_json::from_value(p)?)),
            "system.restarting" => Ok(IpcEvent::SystemRestarting(serde_json::from_value(p)?)),
            "system.error" => Ok(IpcEvent::SystemError(serde_json::from_value(p)?)),
            "chat.delta" => Ok(IpcEvent::ChatDelta(serde_json::from_value(p)?)),
            "chat.done" => Ok(IpcEvent::ChatDone(serde_json::from_value(p)?)),
            "provider.status" => Ok(IpcEvent::ProviderStatus(serde_json::from_value(p)?)),
            "session.snapshot" => Ok(IpcEvent::SessionSnapshot(serde_json::from_value(p)?)),
            other => Err(IpcError::UnknownEventType(other.to_owned())),
        }
    }
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPingPayload {}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemRestartPayload {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSendPayload {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCancelPayload {
    #[serde(default)]
    pub target_request_id: Option<String>,
}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResetPayload {}

#[derive(Default, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigReloadPayload {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPongPayload {
    pub pid: u32,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemRestartingPayload {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemErrorPayload {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatDeltaPayload {
    pub request_id: String,
    pub delta: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatDonePayload {
    pub request_id: String,
    pub content: String,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub model: String,
    pub fallback_used: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderHealthStatus {
    Ok,
    RateLimited,
    Fallback,
    Offline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatusPayload {
    pub status: ProviderHealthStatus,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    User,
    Assistant,
    System,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshotMessage {
    pub id: String,
    pub ts: DateTime<Utc>,
    pub role: MessageRole,
    pub channel: Channel,
    pub content: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshotPayload {
    pub messages: Vec<SessionSnapshotMessage>,
    pub session_tokens_in: u64,
    pub session_tokens_out: u64,
    pub active_model: String,
    pub active_provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcEvent {
    SystemPing(SystemPingPayload),
    SystemRestart(SystemRestartPayload),
    ChatSend(ChatSendPayload),
    ChatCancel(ChatCancelPayload),
    SessionReset(SessionResetPayload),
    ConfigReload(ConfigReloadPayload),
    SystemPong(SystemPongPayload),
    SystemRestarting(SystemRestartingPayload),
    SystemError(SystemErrorPayload),
    ChatDelta(ChatDeltaPayload),
    ChatDone(ChatDonePayload),
    ProviderStatus(ProviderStatusPayload),
    SessionSnapshot(SessionSnapshotPayload),
}

impl IpcEvent {
    pub const fn event_type(&self) -> &'static str {
        match self {
            Self::SystemPing(_) => "system.ping",
            Self::SystemRestart(_) => "system.restart",
            Self::ChatSend(_) => "chat.send",
            Self::ChatCancel(_) => "chat.cancel",
            Self::SessionReset(_) => "session.reset",
            Self::ConfigReload(_) => "config.reload",
            Self::SystemPong(_) => "system.pong",
            Self::SystemRestarting(_) => "system.restarting",
            Self::SystemError(_) => "system.error",
            Self::ChatDelta(_) => "chat.delta",
            Self::ChatDone(_) => "chat.done",
            Self::ProviderStatus(_) => "provider.status",
            Self::SessionSnapshot(_) => "session.snapshot",
        }
    }

    pub fn to_payload_value(&self) -> Result<serde_json::Value, IpcError> {
        let val = match self {
            Self::SystemPing(p) => serde_json::to_value(p)?,
            Self::SystemRestart(p) => serde_json::to_value(p)?,
            Self::ChatSend(p) => serde_json::to_value(p)?,
            Self::ChatCancel(p) => serde_json::to_value(p)?,
            Self::SessionReset(p) => serde_json::to_value(p)?,
            Self::ConfigReload(p) => serde_json::to_value(p)?,
            Self::SystemPong(p) => serde_json::to_value(p)?,
            Self::SystemRestarting(p) => serde_json::to_value(p)?,
            Self::SystemError(p) => serde_json::to_value(p)?,
            Self::ChatDelta(p) => serde_json::to_value(p)?,
            Self::ChatDone(p) => serde_json::to_value(p)?,
            Self::ProviderStatus(p) => serde_json::to_value(p)?,
            Self::SessionSnapshot(p) => serde_json::to_value(p)?,
        };
        Ok(val)
    }
}
