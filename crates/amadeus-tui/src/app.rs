use amadeus_ipc::{Channel, IpcEvent, MessageRole, ProviderHealthStatus, SessionSnapshotMessage};
use amadeus_storage::{AmadeusConfig, Language, LimitsConfig, LimitsPreset, TuiPalette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusArea {
    Input,
    Feed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedEntry {
    User {
        content: String,
    },
    Assistant {
        content: String,
        model: Option<String>,
        streaming: bool,
    },
    TechBlock {
        channel: Channel,
        summary: String,
        detail: String,
        collapsed: bool,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone)]
pub struct SettingsModalState {
    pub open: bool,
    pub selected_field: usize,
    pub language: Language,
    pub palette: TuiPalette,
    pub preset: LimitsPreset,
    pub collapse_tech_blocks: bool,
    pub active_profile: String,
    pub assistant_name: String,
    pub fast_model: String,
    pub strong_model: String,
    pub custom_endpoint: String,
    pub local_endpoint: String,
    pub local_model: String,
}

impl SettingsModalState {
    pub const MAX_FIELD_INDEX: usize = 10;

    pub fn from_config(cfg: &AmadeusConfig) -> Self {
        Self {
            open: false,
            selected_field: 0,
            language: cfg.language,
            palette: cfg.tui.palette,
            preset: cfg.limits.preset,
            collapse_tech_blocks: cfg.tui.collapse_tech_blocks,
            active_profile: cfg.providers.active_profile.clone(),
            assistant_name: cfg.assistant_name.clone(),
            fast_model: cfg.providers.roles.fast.clone(),
            strong_model: cfg.providers.roles.strong.clone(),
            custom_endpoint: cfg.providers.custom_endpoint.clone(),
            local_endpoint: cfg.providers.local_endpoint.clone(),
            local_model: cfg.providers.local_model.clone(),
        }
    }

    pub fn apply_to_config(&self, cfg: &mut AmadeusConfig) {
        cfg.language = self.language;
        cfg.tui.palette = self.palette;
        cfg.tui.collapse_tech_blocks = self.collapse_tech_blocks;
        cfg.providers.active_profile = self.active_profile.clone();
        cfg.limits = LimitsConfig::for_preset(self.preset);
        if !self.assistant_name.trim().is_empty() {
            cfg.assistant_name = self.assistant_name.trim().to_owned();
        }
        if !self.fast_model.trim().is_empty() {
            cfg.providers.roles.fast = self.fast_model.trim().to_owned();
        }
        if !self.strong_model.trim().is_empty() {
            cfg.providers.roles.strong = self.strong_model.trim().to_owned();
        }
        cfg.providers.custom_endpoint = self.custom_endpoint.trim().to_owned();
        if !self.local_endpoint.trim().is_empty() {
            cfg.providers.local_endpoint = self.local_endpoint.trim().to_owned();
        }
        cfg.providers.local_model = self.local_model.trim().to_owned();
    }

    pub fn cycle_selected(&mut self, forward: bool) {
        match self.selected_field {
            0 => {
                self.language = match self.language {
                    Language::Ru => Language::En,
                    Language::En => Language::Ru,
                };
            }
            1 => {
                let order = [
                    TuiPalette::Crimson,
                    TuiPalette::Amber,
                    TuiPalette::Monochrome,
                    TuiPalette::Obsidian,
                ];
                let idx = order.iter().position(|&p| p == self.palette).unwrap_or(0);
                let next = if forward {
                    (idx + 1) % order.len()
                } else {
                    (idx + order.len() - 1) % order.len()
                };
                self.palette = order[next];
            }
            2 => {
                let order = [
                    LimitsPreset::UltraEco,
                    LimitsPreset::Balanced,
                    LimitsPreset::Deep,
                ];
                let idx = order.iter().position(|&p| p == self.preset).unwrap_or(1);
                let next = if forward {
                    (idx + 1) % order.len()
                } else {
                    (idx + order.len() - 1) % order.len()
                };
                self.preset = order[next];
            }
            3 => {
                self.collapse_tech_blocks = !self.collapse_tech_blocks;
            }
            4 => {
                let order = ["openrouter_free", "openrouter", "custom", "local"];
                let idx = order
                    .iter()
                    .position(|&p| p == self.active_profile.as_str())
                    .unwrap_or(0);
                let next = if forward {
                    (idx + 1) % order.len()
                } else {
                    (idx + order.len() - 1) % order.len()
                };
                self.active_profile = order[next].to_owned();
            }
            _ => {}
        }
    }
}

pub struct AppState {
    pub config: AmadeusConfig,
    pub feed: Vec<FeedEntry>,
    pub input: String,
    pub focus: FocusArea,
    pub selected_feed_idx: Option<usize>,
    pub active_provider: String,
    pub active_model: String,
    pub provider_status: ProviderHealthStatus,
    pub reconnecting: bool,
    pub generating: bool,
    pub last_tokens_in: u64,
    pub last_tokens_out: u64,
    pub session_tokens_in: u64,
    pub session_tokens_out: u64,
    pub active_request_id: Option<String>,
    pub settings: SettingsModalState,
    pub should_quit: bool,
    pub notice: Option<String>,
}

impl AppState {
    pub fn new(config: AmadeusConfig) -> Self {
        let active_provider = config.providers.active_profile.clone();
        let active_model = config.providers.roles.fast.clone();
        let settings = SettingsModalState::from_config(&config);
        Self {
            config,
            feed: Vec::new(),
            input: String::new(),
            focus: FocusArea::Input,
            selected_feed_idx: None,
            active_provider,
            active_model,
            provider_status: ProviderHealthStatus::Ok,
            reconnecting: false,
            generating: false,
            last_tokens_in: 0,
            last_tokens_out: 0,
            session_tokens_in: 0,
            session_tokens_out: 0,
            active_request_id: None,
            settings,
            should_quit: false,
            notice: None,
        }
    }

    pub fn push_user_message(&mut self, content: impl Into<String>) {
        self.feed.push(FeedEntry::User {
            content: content.into(),
        });
        self.sync_selected_feed();
    }

    pub fn push_assistant_message(&mut self, content: impl Into<String>) {
        self.feed.push(FeedEntry::Assistant {
            content: content.into(),
            model: Some(self.active_model.clone()),
            streaming: false,
        });
        self.sync_selected_feed();
    }

    pub fn push_tech_block(
        &mut self,
        channel: Channel,
        summary: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.feed.push(FeedEntry::TechBlock {
            channel,
            summary: summary.into(),
            detail: detail.into(),
            collapsed: self.config.tui.collapse_tech_blocks,
        });
        self.sync_selected_feed();
    }

    pub fn toggle_focus(&mut self) {
        self.focus = match self.focus {
            FocusArea::Input => FocusArea::Feed,
            FocusArea::Feed => FocusArea::Input,
        };
        if self.focus == FocusArea::Feed {
            self.sync_selected_feed();
        }
    }

    pub fn toggle_all_tech_blocks(&mut self) {
        let any_collapsed = self.feed.iter().any(|e| {
            matches!(
                e,
                FeedEntry::TechBlock {
                    collapsed: true,
                    ..
                }
            )
        });
        let target_collapsed = !any_collapsed;
        for entry in &mut self.feed {
            if let FeedEntry::TechBlock { collapsed, .. } = entry {
                *collapsed = target_collapsed;
            }
        }
    }

    pub fn toggle_selected_tech_block(&mut self) {
        if let Some(idx) = self.selected_feed_idx
            && let Some(FeedEntry::TechBlock { collapsed, .. }) = self.feed.get_mut(idx)
        {
            *collapsed = !*collapsed;
            return;
        }
        if let Some(FeedEntry::TechBlock { collapsed, .. }) = self
            .feed
            .iter_mut()
            .rev()
            .find(|e| matches!(e, FeedEntry::TechBlock { .. }))
        {
            *collapsed = !*collapsed;
        }
    }

    pub fn move_feed_selection(&mut self, delta: isize) {
        let tech_indices: Vec<usize> = self
            .feed
            .iter()
            .enumerate()
            .filter_map(|(i, e)| matches!(e, FeedEntry::TechBlock { .. }).then_some(i))
            .collect();
        if tech_indices.is_empty() {
            self.selected_feed_idx = None;
            return;
        }
        let cur_pos = self
            .selected_feed_idx
            .and_then(|idx| tech_indices.iter().position(|&i| i == idx))
            .unwrap_or(tech_indices.len() - 1);
        let next_pos = if delta < 0 {
            cur_pos.saturating_sub(delta.unsigned_abs())
        } else {
            (cur_pos + delta as usize).min(tech_indices.len() - 1)
        };
        self.selected_feed_idx = Some(tech_indices[next_pos]);
    }

    fn sync_selected_feed(&mut self) {
        if self.selected_feed_idx.is_none() {
            self.selected_feed_idx = self
                .feed
                .iter()
                .rposition(|e| matches!(e, FeedEntry::TechBlock { .. }));
        }
    }

    pub fn apply_ipc_event(&mut self, event: IpcEvent) {
        match event {
            IpcEvent::SessionSnapshot(snap) => {
                self.reconnecting = false;
                self.generating = false;
                self.active_request_id = None;
                self.active_model = snap.active_model;
                self.active_provider = snap.active_provider;
                self.session_tokens_in = snap.session_tokens_in;
                self.session_tokens_out = snap.session_tokens_out;
                self.feed = snap
                    .messages
                    .into_iter()
                    .map(|m| snapshot_msg_to_entry(m, self.config.tui.collapse_tech_blocks))
                    .collect();
                self.selected_feed_idx = None;
                self.sync_selected_feed();
            }
            IpcEvent::ChatDelta(delta) => {
                self.generating = true;
                self.active_request_id = Some(delta.request_id);
                match self.feed.last_mut() {
                    Some(FeedEntry::Assistant {
                        content,
                        streaming: true,
                        ..
                    }) => {
                        content.push_str(&delta.delta);
                    }
                    _ => {
                        self.feed.push(FeedEntry::Assistant {
                            content: delta.delta,
                            model: Some(self.active_model.clone()),
                            streaming: true,
                        });
                    }
                }
            }
            IpcEvent::ChatDone(done) => {
                self.generating = false;
                self.active_request_id = None;
                self.active_model = done.model.clone();
                self.last_tokens_in = done.tokens_in;
                self.last_tokens_out = done.tokens_out;
                self.session_tokens_in = self.session_tokens_in.saturating_add(done.tokens_in);
                self.session_tokens_out = self.session_tokens_out.saturating_add(done.tokens_out);
                if done.fallback_used {
                    self.provider_status = ProviderHealthStatus::Fallback;
                }
                match self.feed.last_mut() {
                    Some(FeedEntry::Assistant {
                        content,
                        model,
                        streaming: true,
                    }) => {
                        *content = done.content;
                        *model = Some(done.model);
                        // Finish streaming marker
                        if let Some(FeedEntry::Assistant { streaming, .. }) = self.feed.last_mut() {
                            *streaming = false;
                        }
                    }
                    _ => {
                        self.feed.push(FeedEntry::Assistant {
                            content: done.content,
                            model: Some(done.model),
                            streaming: false,
                        });
                    }
                }
            }
            IpcEvent::ProviderStatus(st) => {
                self.provider_status = st.status;
                self.active_provider = st.provider.clone();
                self.active_model = st.model.clone();
                let summary = format!(
                    "provider.status: {} ({}/{})",
                    status_label(st.status),
                    st.provider,
                    st.model
                );
                let detail = st.detail.unwrap_or_else(|| summary.clone());
                self.push_tech_block(Channel::System, summary, detail);
            }
            IpcEvent::SystemRestarting(r) => {
                self.reconnecting = true;
                self.generating = false;
                self.push_tech_block(Channel::System, "system.restarting", r.reason);
            }
            IpcEvent::SystemError(err) => {
                self.generating = false;
                self.active_request_id = None;
                self.feed.push(FeedEntry::Error {
                    message: format!("[{}] {}", err.code, err.message),
                });
            }
            IpcEvent::SystemPong(pong) => {
                self.push_tech_block(
                    Channel::System,
                    format!("system.pong (pid {})", pong.pid),
                    format!("daemon version {}", pong.version),
                );
            }
            _ => {}
        }
    }
}

fn snapshot_msg_to_entry(m: SessionSnapshotMessage, default_collapsed: bool) -> FeedEntry {
    match m.role {
        MessageRole::User => FeedEntry::User { content: m.content },
        MessageRole::Assistant => FeedEntry::Assistant {
            content: m.content,
            model: m.model,
            streaming: false,
        },
        MessageRole::System => FeedEntry::TechBlock {
            channel: m.channel,
            summary: format!("system ({})", m.channel.as_str()),
            detail: m.content,
            collapsed: default_collapsed,
        },
    }
}

fn status_label(status: ProviderHealthStatus) -> &'static str {
    match status {
        ProviderHealthStatus::Ok => "ok",
        ProviderHealthStatus::RateLimited => "rate_limited",
        ProviderHealthStatus::Fallback => "fallback",
        ProviderHealthStatus::Offline => "offline",
    }
}
