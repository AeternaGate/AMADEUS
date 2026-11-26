use std::path::PathBuf;

use thiserror::Error;

use crate::backend::BackendError;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("IPC error: {0}")]
    Ipc(#[from] amadeus_ipc::IpcError),
    #[error("storage error: {0}")]
    Storage(#[from] amadeus_storage::StorageError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("daemon is already running (pid {pid}, port {port})")]
    AlreadyRunning { pid: u32, port: u16 },
    #[error("amadeus-home is not configured; run `amadeus` wizard first")]
    HomeNotConfigured,
    #[error("failed to acquire startup lock at {0}")]
    StartLockFailed(PathBuf),
    #[error("failed to restart daemon: {0}")]
    RestartFailed(String),
    #[error("daemon channel closed")]
    ChannelClosed,
    #[error("backend error: {0}")]
    Backend(#[from] BackendError),
}
