use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum TuiError {
    #[error("storage error: {0}")]
    Storage(#[from] amadeus_storage::StorageError),
    #[error("IPC error: {0}")]
    Ipc(#[from] amadeus_ipc::IpcError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("WebSocket error: {0}")]
    WebSocket(#[from] tokio_tungstenite::tungstenite::Error),
    #[error("failed to start daemon from {0}: {1}")]
    DaemonStart(PathBuf, String),
    #[error("timed out waiting for daemon.lock at {0}")]
    DaemonWaitTimeout(PathBuf),
    #[error("wizard aborted by user")]
    WizardCancelled,
    #[error("invalid wizard input: {0}")]
    WizardInput(String),
}
