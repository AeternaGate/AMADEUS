use std::future::Future;
use std::pin::Pin;

use amadeus_ipc::{Channel, ProviderHealthStatus, SessionSnapshotPayload};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendEvent {
    Delta(String),
    Done {
        content: String,
        tokens_in: u64,
        tokens_out: u64,
        model: String,
        fallback_used: bool,
    },
    ProviderStatus {
        status: ProviderHealthStatus,
        provider: String,
        model: String,
        detail: Option<String>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("generation cancelled")]
    Cancelled,
    #[error("storage error: {0}")]
    Storage(#[from] amadeus_storage::StorageError),
    #[error("{0}")]
    ProviderUnavailable(String),
    #[error("backend error: {0}")]
    Other(String),
}

pub trait DialogueBackend: Send + Sync {
    fn snapshot(&self) -> BoxFuture<'_, SessionSnapshotPayload>;

    fn handle_message<'a>(
        &'a self,
        request_id: &'a str,
        channel: Channel,
        text: &'a str,
        events: mpsc::Sender<BackendEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), BackendError>>;

    fn reset_session(&self) -> BoxFuture<'_, Result<(), BackendError>>;

    fn reload_config(&self) -> BoxFuture<'_, Result<(), BackendError>>;

    fn flush(&self) -> BoxFuture<'_, Result<(), BackendError>>;
}
