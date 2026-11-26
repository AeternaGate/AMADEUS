use std::sync::{Arc, RwLock};

use amadeus_ipc::{Channel, MessageRole, SessionSnapshotMessage, SessionSnapshotPayload};
use amadeus_providers::{
    ChatMessage, ModelRoute, OpenAiCompatibleClient, ProviderEndpointConfig, ProviderError,
    ProviderEvent,
};
use amadeus_storage::{
    AmadeusConfig, Language, ProfilePaths, SecretsConfig, SessionRecord, SessionRole, SessionStore,
    TextKey, session_token_totals, tr,
};
use chrono::Utc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{BackendError, BackendEvent, BoxFuture, DialogueBackend};

pub type HookCallback = Arc<dyn Fn() + Send + Sync>;

#[derive(Default, Clone)]
pub struct CoreHooks {
    pub on_restart: Option<HookCallback>,
    pub on_quit: Option<HookCallback>,
}

pub struct CoreBackend {
    paths: ProfilePaths,
    session: SessionStore,
    config: RwLock<AmadeusConfig>,
    secrets: RwLock<SecretsConfig>,
    endpoints: RwLock<ProviderEndpointConfig>,
    client: OpenAiCompatibleClient,
    hooks: RwLock<CoreHooks>,
}

impl CoreBackend {
    pub fn new(
        paths: ProfilePaths,
        session: SessionStore,
        config: AmadeusConfig,
        secrets: SecretsConfig,
    ) -> Result<Self, BackendError> {
        Self::with_endpoints(
            paths,
            session,
            config,
            secrets,
            ProviderEndpointConfig::default(),
        )
    }

    pub fn with_endpoints(
        paths: ProfilePaths,
        session: SessionStore,
        config: AmadeusConfig,
        secrets: SecretsConfig,
        endpoints: ProviderEndpointConfig,
    ) -> Result<Self, BackendError> {
        let client =
            OpenAiCompatibleClient::new().map_err(|e| BackendError::Other(e.to_string()))?;
        Ok(Self {
            paths,
            session,
            config: RwLock::new(config),
            secrets: RwLock::new(secrets),
            endpoints: RwLock::new(endpoints),
            client,
            hooks: RwLock::new(CoreHooks::default()),
        })
    }

    pub fn with_hooks(self, hooks: CoreHooks) -> Self {
        *self.hooks.write().unwrap_or_else(|p| p.into_inner()) = hooks;
        self
    }

    pub fn set_hooks(&self, hooks: CoreHooks) {
        *self.hooks.write().unwrap_or_else(|p| p.into_inner()) = hooks;
    }

    pub fn active_config(&self) -> AmadeusConfig {
        self.config
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    async fn try_handle_slash_command(
        &self,
        channel: Channel,
        text: &str,
        events: &mpsc::Sender<BackendEvent>,
    ) -> Result<bool, BackendError> {
        let trimmed = text.trim();
        if !trimmed.starts_with('/') {
            return Ok(false);
        }

        let (cmd, arg) = match trimmed.split_once(char::is_whitespace) {
            Some((c, rest)) => (c, rest.trim()),
            None => (trimmed, ""),
        };

        let (lang, active_model) = {
            let cfg = self.config.read().unwrap_or_else(|p| p.into_inner());
            (cfg.language, cfg.providers.roles.fast.clone())
        };

        let reply = match cmd {
            "/help" => tr(lang, TextKey::CmdHelpText).to_owned(),
            "/clear" => {
                self.session.append_reset_marker(channel.as_str())?;
                tr(lang, TextKey::CmdClearDone).to_owned()
            }
            "/status" => {
                let records = self.session.load_active_session()?;
                let (tok_in, tok_out) = session_token_totals(&records);
                let cfg = self.config.read().unwrap_or_else(|p| p.into_inner());
                let endpoint_note = match cfg.providers.active_profile.as_str() {
                    "custom" if !cfg.providers.custom_endpoint.trim().is_empty() => {
                        format!(" ({})", cfg.providers.custom_endpoint)
                    }
                    "local" if !cfg.providers.local_endpoint.trim().is_empty() => {
                        format!(" ({})", cfg.providers.local_endpoint)
                    }
                    _ => String::new(),
                };
                match lang {
                    Language::Ru => format!(
                        "Профиль: {}{} | fast: {} | strong: {} | пресет: {:?} | токены сессии: in={} out={}",
                        cfg.providers.active_profile,
                        endpoint_note,
                        cfg.providers.roles.fast,
                        cfg.providers.roles.strong,
                        cfg.limits.preset,
                        tok_in,
                        tok_out
                    ),
                    Language::En => format!(
                        "Profile: {}{} | fast: {} | strong: {} | preset: {:?} | session tokens: in={} out={}",
                        cfg.providers.active_profile,
                        endpoint_note,
                        cfg.providers.roles.fast,
                        cfg.providers.roles.strong,
                        cfg.limits.preset,
                        tok_in,
                        tok_out
                    ),
                }
            }
            "/model" => {
                if arg.is_empty() {
                    let cfg = self.config.read().unwrap_or_else(|p| p.into_inner());
                    match lang {
                        Language::Ru => format!(
                            "Текущая модель: fast={}, strong={}",
                            cfg.providers.roles.fast, cfg.providers.roles.strong
                        ),
                        Language::En => format!(
                            "Active model: fast={}, strong={}",
                            cfg.providers.roles.fast, cfg.providers.roles.strong
                        ),
                    }
                } else {
                    let new_model = arg.to_owned();
                    let updated_cfg = {
                        let mut cfg = self.config.write().unwrap_or_else(|p| p.into_inner());
                        cfg.providers.roles.fast = new_model.clone();
                        cfg.providers.roles.strong = new_model.clone();
                        cfg.clone()
                    };
                    if self.paths.config_dir().exists() {
                        updated_cfg.save(&self.paths.amadeus_toml())?;
                    }
                    match lang {
                        Language::Ru => format!("Активная модель переключена на: {new_model}"),
                        Language::En => format!("Active model switched to: {new_model}"),
                    }
                }
            }
            "/restart" => {
                let hook = self
                    .hooks
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .on_restart
                    .clone();
                if let Some(cb) = hook {
                    cb();
                }
                tr(lang, TextKey::CmdRestarting).to_owned()
            }
            "/quit" => {
                let hook = self
                    .hooks
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .on_quit
                    .clone();
                if let Some(cb) = hook {
                    cb();
                }
                tr(lang, TextKey::CmdQuit).to_owned()
            }
            _ => match lang {
                Language::Ru => format!(
                    "Неизвестная команда '{cmd}'. {}",
                    tr(lang, TextKey::CmdHelpText)
                ),
                Language::En => format!(
                    "Unknown command '{cmd}'. {}",
                    tr(lang, TextKey::CmdHelpText)
                ),
            },
        };

        let _ = events.send(BackendEvent::Delta(reply.clone())).await;
        let _ = events
            .send(BackendEvent::Done {
                content: reply,
                tokens_in: 0,
                tokens_out: 0,
                model: active_model,
                fallback_used: false,
            })
            .await;
        Ok(true)
    }
}

pub fn build_system_prompt(cfg: &AmadeusConfig, last_user_text: &str) -> String {
    let lang_hint = detect_turn_language_hint(last_user_text);
    format!(
        "You are {}, a concise, capable local AI assistant. Reply concisely (1-3 sentences for ordinary conversation, detailed only when asked for code or analysis). Always reply in the language of the user's latest message{}.",
        cfg.assistant_name, lang_hint
    )
}

fn detect_turn_language_hint(text: &str) -> &'static str {
    let has_cyrillic = text.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
    if has_cyrillic {
        " (Russian)"
    } else if text.chars().any(|c| c.is_ascii_alphabetic()) {
        " (English)"
    } else {
        ""
    }
}

pub fn windowed_history(records: &[SessionRecord], max_turns: usize) -> Vec<ChatMessage> {
    if max_turns == 0 {
        return Vec::new();
    }
    let chat_only: Vec<ChatMessage> = records
        .iter()
        .filter_map(|r| match r.role {
            SessionRole::User => Some(ChatMessage::user(r.content.clone())),
            SessionRole::Assistant => Some(ChatMessage::assistant(r.content.clone())),
            SessionRole::SystemReset => None,
        })
        .collect();
    let max_messages = max_turns.saturating_mul(2);
    let skip = chat_only.len().saturating_sub(max_messages);
    chat_only.into_iter().skip(skip).collect()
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

impl DialogueBackend for CoreBackend {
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

            if self
                .try_handle_slash_command(channel, &text, &events)
                .await?
            {
                return Ok(());
            }

            let cfg = self
                .config
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let secrets = self
                .secrets
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let endpoints = self
                .endpoints
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .clone();

            let prior_records = self.session.load_active_session()?;
            let mut prompt_messages = Vec::with_capacity(prior_records.len() + 2);
            prompt_messages.push(ChatMessage::system(build_system_prompt(&cfg, &text)));
            prompt_messages.extend(windowed_history(
                &prior_records,
                cfg.limits.history_window_turns,
            ));
            prompt_messages.push(ChatMessage::user(text.clone()));

            let user_record = SessionRecord {
                id: format!("{req_id}_u"),
                ts: Utc::now(),
                role: SessionRole::User,
                channel: channel.as_str().to_owned(),
                content: text,
                model: None,
                tokens_in: 0,
                tokens_out: 0,
            };
            self.session.append_record(&user_record)?;

            let (prov_tx, mut prov_rx) = mpsc::channel::<ProviderEvent>(64);
            let fwd_events = events.clone();
            let forward_task = tokio::spawn(async move {
                while let Some(ev) = prov_rx.recv().await {
                    let mapped = match ev {
                        ProviderEvent::Delta(d) => BackendEvent::Delta(d),
                        ProviderEvent::Status {
                            status,
                            provider,
                            model,
                            detail,
                        } => BackendEvent::ProviderStatus {
                            status,
                            provider,
                            model,
                            detail,
                        },
                    };
                    let _ = fwd_events.send(mapped).await;
                }
            });

            let result = self
                .client
                .complete_with_fallback(
                    &cfg.providers,
                    &secrets,
                    &endpoints,
                    ModelRoute::Fast,
                    &prompt_messages,
                    cfg.limits.max_response_tokens,
                    cfg.language,
                    &prov_tx,
                    &cancel,
                )
                .await;
            drop(prov_tx);
            let _ = forward_task.await;

            match result {
                Ok(done) => {
                    let assistant_record = SessionRecord {
                        id: format!("{req_id}_a"),
                        ts: Utc::now(),
                        role: SessionRole::Assistant,
                        channel: channel.as_str().to_owned(),
                        content: done.content.clone(),
                        model: Some(done.model.clone()),
                        tokens_in: done.tokens_in,
                        tokens_out: done.tokens_out,
                    };
                    self.session.append_record(&assistant_record)?;

                    let _ = events
                        .send(BackendEvent::Done {
                            content: done.content,
                            tokens_in: done.tokens_in,
                            tokens_out: done.tokens_out,
                            model: done.model,
                            fallback_used: done.fallback_used,
                        })
                        .await;
                    Ok(())
                }
                Err(ProviderError::Cancelled) => Err(BackendError::Cancelled),
                Err(ProviderError::AllProvidersUnavailable(msg)) => {
                    Err(BackendError::ProviderUnavailable(msg))
                }
                Err(err) => Err(BackendError::Other(err.to_string())),
            }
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
            let secrets_path = self.paths.secrets_toml();
            if secrets_path.exists() {
                let reloaded_secrets = SecretsConfig::load(&secrets_path)?;
                *self.secrets.write().unwrap_or_else(|p| p.into_inner()) = reloaded_secrets;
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
