use serde::{Deserialize, Deserializer, Serialize};

use crate::{IPC_PROTOCOL_VERSION, IpcError, is_valid_hex_token};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonLock {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    #[serde(deserialize_with = "deserialize_protocol_v1")]
    pub v: u8,
}

fn deserialize_protocol_v1<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: Deserializer<'de>,
{
    let v = u8::deserialize(deserializer)?;
    if v != IPC_PROTOCOL_VERSION {
        return Err(serde::de::Error::custom(format!(
            "unsupported daemon.lock version: expected {IPC_PROTOCOL_VERSION}, got {v}"
        )));
    }
    Ok(v)
}

impl DaemonLock {
    pub fn new(pid: u32, port: u16, token: String) -> Result<Self, IpcError> {
        let lock = Self {
            pid,
            port,
            token,
            v: IPC_PROTOCOL_VERSION,
        };
        lock.validate()?;
        Ok(lock)
    }

    pub fn validate(&self) -> Result<(), IpcError> {
        if self.v != IPC_PROTOCOL_VERSION {
            return Err(IpcError::UnsupportedVersion {
                expected: IPC_PROTOCOL_VERSION,
                actual: self.v,
            });
        }
        if self.pid == 0 {
            return Err(IpcError::InvalidDaemonLock("pid must be > 0"));
        }
        if self.port == 0 {
            return Err(IpcError::InvalidDaemonLock("port must be > 0"));
        }
        if !is_valid_hex_token(&self.token) {
            return Err(IpcError::InvalidDaemonLock(
                "token must be 64 lowercase hex characters",
            ));
        }
        Ok(())
    }

    pub fn from_json_str(raw: &str) -> Result<Self, IpcError> {
        let lock: Self = serde_json::from_str(raw)?;
        lock.validate()?;
        Ok(lock)
    }

    pub fn to_json_pretty(&self) -> Result<String, IpcError> {
        self.validate()?;
        Ok(serde_json::to_string_pretty(self)?)
    }
}
