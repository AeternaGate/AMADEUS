use std::future::Future;
use std::pin::Pin;
use std::sync::RwLock;

use amadeus_ipc::{
    Channel, MessageRole, ProviderHealthStatus, SessionSnapshotMessage, SessionSnapshotPayload,
};
use amadeus_storage::{
    AmadeusConfig, ProfilePaths, SessionRecord, SessionRole, SessionStore, session_token_totals,
};
use chrono::Utc;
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

pub struct PlaceholderBackend {
    paths: ProfilePaths,
    session: SessionStore,
    config: RwLock<AmadeusConfig>,
}

impl PlaceholderBackend {
    pub fn new(paths: ProfilePaths, session: SessionStore, config: AmadeusConfig) -> Self {
        Self {
            paths,
            session,
            config: RwLock::new(config),
        }
    }
}

fn map_role(role: SessionRole) -> MessageRole {
    match role {
        SessionRole::User => MessageRole::User,
        SessionRole::Assistant => MessageRole::Assistant,
        SessionRole::SystemReset => MessageRole::System,
    }
}

fn map_channel(raw: &str) -> Channel {
    match raw {
        "system" => Channel::System,
        "voice" => Channel::Voice,
        "minecraft:owner" => Channel::MinecraftOwner,
        "minecraft:guest" => Channel::MinecraftGuest,
        _ => Channel::Tui,
    }
}

impl DialogueBackend for PlaceholderBackend {
    fn snapshot(&self) -> BoxFuture<'_, SessionSnapshotPayload> {
        Box::pin(async move {
            let records = match self.session.load_active_session() {
                Ok(recs) => recs,
                Err(err) => {
                    tracing::warn!(error = %err, "failed to load active session for snapshot");
                    Vec::new()
                }
            };
            let (session_tokens_in, session_tokens_out) = session_token_totals(&records);
            let messages = records
                .into_iter()
                .map(|r| SessionSnapshotMessage {
                    id: r.id,
                    ts: r.ts,
                    role: map_role(r.role),
                    channel: map_channel(&r.channel),
                    content: r.content,
                    model: r.model,
                    tokens_in: r.tokens_in,
                    tokens_out: r.tokens_out,
                })
                .collect();

            let cfg = self.config.read().unwrap_or_else(|p| p.into_inner());
            SessionSnapshotPayload {
                messages,
                session_tokens_in,
                session_tokens_out,
                active_model: cfg.providers.roles.fast.clone(),
                active_provider: cfg.providers.active_profile.clone(),
            }
        })
    }

    fn handle_message<'a>(
        &'a self,
        request_id: &'a str,
        channel: Channel,
        text: &'a str,
        events: mpsc::Sender<BackendEvent>,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<(), BackendError>> {
        let req_id = request_id.to_owned();
        let text = text.to_owned();
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(BackendError::Cancelled);
            }

            let (provider, model) = {
                let cfg = self.config.read().unwrap_or_else(|p| p.into_inner());
                (
                    cfg.providers.active_profile.clone(),
                    cfg.providers.roles.fast.clone(),
                )
            };

            let user_record = SessionRecord {
                id: format!("{req_id}_u"),
                ts: Utc::now(),
                role: SessionRole::User,
                channel: channel.as_str().to_owned(),
                content: text.clone(),
                model: None,
                tokens_in: 0,
                tokens_out: 0,
            };
            self.session.append_record(&user_record)?;

            if cancel.is_cancelled() {
                return Err(BackendError::Cancelled);
            }

            let _ = events
                .send(BackendEvent::ProviderStatus {
                    status: ProviderHealthStatus::Ok,
                    provider,
                    model: model.clone(),
                    detail: Some("placeholder backend".to_string()),
                })
                .await;

            let reply = format!("[AMADEUS placeholder] {text}");
            let _ = events.send(BackendEvent::Delta(reply.clone())).await;

            if cancel.is_cancelled() {
                return Err(BackendError::Cancelled);
            }

            let assistant_record = SessionRecord {
                id: format!("{req_id}_a"),
                ts: Utc::now(),
                role: SessionRole::Assistant,
                channel: channel.as_str().to_owned(),
                content: reply.clone(),
                model: Some(model.clone()),
                tokens_in: 0,
                tokens_out: 0,
            };
            self.session.append_record(&assistant_record)?;

            let _ = events
                .send(BackendEvent::Done {
                    content: reply,
                    tokens_in: 0,
                    tokens_out: 0,
                    model,
                    fallback_used: false,
                })
                .await;

            Ok(())
        })
    }

    fn reset_session(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            self.session.append_reset_marker("system")?;
            Ok(())
        })
    }

    fn reload_config(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            let cfg_path = self.paths.amadeus_toml();
            if cfg_path.exists() {
                let reloaded = AmadeusConfig::load(&cfg_path)?;
                *self.config.write().unwrap_or_else(|p| p.into_inner()) = reloaded;
            }
            Ok(())
        })
    }

    fn flush(&self) -> BoxFuture<'_, Result<(), BackendError>> {
        Box::pin(async move {
            self.session.flush()?;
            Ok(())
        })
    }
}
