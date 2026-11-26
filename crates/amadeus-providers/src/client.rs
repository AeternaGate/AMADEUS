use std::time::Duration;

use amadeus_ipc::ProviderHealthStatus;
use amadeus_storage::{Language, ProvidersConfig, SecretsConfig, TextKey, tr};
use eventsource_stream::Eventsource;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;

use crate::ProviderError;

pub const DEFAULT_OPENROUTER_ENDPOINT: &str = "https://openrouter.ai/api/v1";
pub const OPENROUTER_HTTP_REFERER: &str = "https://github.com/AeternaGate/AMADEUS";
pub const OPENROUTER_X_TITLE: &str = "AMADEUS";
pub const DEFAULT_MODELS_TIMEOUT: Duration = Duration::from_secs(3);
pub const DEFAULT_LOCAL_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
pub const DEFAULT_CHAT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_owned(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_owned(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelRoute {
    Fast,
    Strong,
}

#[derive(Debug, Clone)]
pub struct ProviderEndpointConfig {
    pub openrouter_endpoint: String,
    pub custom_endpoint: Option<String>,
    pub http_referer: String,
    pub x_title: String,
    pub models_timeout: Duration,
    pub local_probe_timeout: Duration,
    pub request_timeout: Duration,
}

impl Default for ProviderEndpointConfig {
    fn default() -> Self {
        Self {
            openrouter_endpoint: DEFAULT_OPENROUTER_ENDPOINT.to_owned(),
            custom_endpoint: None,
            http_referer: OPENROUTER_HTTP_REFERER.to_owned(),
            x_title: OPENROUTER_X_TITLE.to_owned(),
            models_timeout: DEFAULT_MODELS_TIMEOUT,
            local_probe_timeout: DEFAULT_LOCAL_PROBE_TIMEOUT,
            request_timeout: DEFAULT_CHAT_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderEvent {
    Status {
        status: ProviderHealthStatus,
        provider: String,
        model: String,
        detail: Option<String>,
    },
    Delta(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionResult {
    pub content: String,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub provider: String,
    pub model: String,
    pub fallback_used: bool,
}

#[derive(Debug, Serialize)]
struct ChatCompletionRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    max_tokens: u32,
    stream: bool,
    stream_options: StreamOptions,
}

#[derive(Debug, Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Debug, Deserialize)]
struct ModelsListResponse {
    #[serde(default)]
    data: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
struct ModelEntry {
    id: String,
}

#[derive(Debug, Deserialize)]
struct SseChunk {
    #[serde(default)]
    choices: Vec<SseChoice>,
    #[serde(default)]
    usage: Option<SseUsage>,
}

#[derive(Debug, Deserialize)]
struct SseChoice {
    #[serde(default)]
    delta: SseDelta,
}

#[derive(Debug, Default, Deserialize)]
struct SseDelta {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SseUsage {
    #[serde(default)]
    prompt_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens: Option<u64>,
}

#[derive(Clone)]
pub struct OpenAiCompatibleClient {
    http: reqwest::Client,
}

impl OpenAiCompatibleClient {
    pub fn new() -> Result<Self, ProviderError> {
        let http = reqwest::Client::builder()
            .use_rustls_tls()
            .build()
            .map_err(|e| ProviderError::ClientInit(e.to_string()))?;
        Ok(Self { http })
    }

    pub async fn fetch_models(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        is_openrouter: bool,
        timeout_dur: Duration,
    ) -> Result<Vec<String>, ProviderError> {
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let provider_label = if is_openrouter {
            "openrouter"
        } else {
            "openai_compatible"
        };
        let headers = build_headers(
            api_key,
            is_openrouter,
            OPENROUTER_HTTP_REFERER,
            OPENROUTER_X_TITLE,
        );

        let fut = async {
            let resp = self
                .http
                .get(&url)
                .headers(headers)
                .send()
                .await
                .map_err(|e| ProviderError::Transport {
                    provider: provider_label.to_owned(),
                    model: "models".to_owned(),
                    detail: e.to_string(),
                })?;

            let status = resp.status().as_u16();
            if !resp.status().is_success() {
                let body = resp.text().await.unwrap_or_default();
                return Err(ProviderError::HttpStatus {
                    status,
                    provider: provider_label.to_owned(),
                    model: "models".to_owned(),
                    body,
                });
            }

            let parsed: ModelsListResponse = resp
                .json()
                .await
                .map_err(|e| ProviderError::InvalidStream(e.to_string()))?;
            Ok(parsed.data.into_iter().map(|m| m.id).collect())
        };

        tokio::time::timeout(timeout_dur, fut)
            .await
            .map_err(|_| ProviderError::Timeout {
                provider: provider_label.to_owned(),
                model: "models".to_owned(),
            })?
    }

    pub async fn probe_local_models(
        &self,
        local_endpoint: &str,
        timeout_dur: Duration,
    ) -> Result<Vec<String>, ProviderError> {
        self.fetch_models(local_endpoint, None, false, timeout_dur)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn stream_chat_single(
        &self,
        base_url: &str,
        api_key: Option<&str>,
        is_openrouter: bool,
        http_referer: &str,
        x_title: &str,
        provider_name: &str,
        model: &str,
        messages: &[ChatMessage],
        max_tokens: u32,
        request_timeout: Duration,
        events: &mpsc::Sender<ProviderEvent>,
        cancel: &CancellationToken,
    ) -> Result<CompletionResult, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
        let headers = build_headers(api_key, is_openrouter, http_referer, x_title);
        let payload = ChatCompletionRequest {
            model,
            messages,
            max_tokens,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
        };

        let send_fut = self.http.post(&url).headers(headers).json(&payload).send();
        let resp = tokio::select! {
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            res = tokio::time::timeout(request_timeout, send_fut) => {
                match res {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => {
                        return Err(ProviderError::Transport {
                            provider: provider_name.to_owned(),
                            model: model.to_owned(),
                            detail: e.to_string(),
                        });
                    }
                    Err(_) => {
                        return Err(ProviderError::Timeout {
                            provider: provider_name.to_owned(),
                            model: model.to_owned(),
                        });
                    }
                }
            }
        };

        let status = resp.status();
        if status.as_u16() == 429 {
            return Err(ProviderError::RateLimited {
                provider: provider_name.to_owned(),
                model: model.to_owned(),
            });
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(ProviderError::HttpStatus {
                status: status.as_u16(),
                provider: provider_name.to_owned(),
                model: model.to_owned(),
                body,
            });
        }

        let mut sse = resp.bytes_stream().eventsource();
        let mut content = String::new();
        let mut tokens_in = 0u64;
        let mut tokens_out = 0u64;
        let mut status_sent = false;

        loop {
            let next_ev = tokio::select! {
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                ev = tokio::time::timeout(request_timeout, sse.next()) => {
                    match ev {
                        Ok(item) => item,
                        Err(_) => {
                            return Err(ProviderError::Timeout {
                                provider: provider_name.to_owned(),
                                model: model.to_owned(),
                            });
                        }
                    }
                }
            };

            let Some(ev_res) = next_ev else {
                break;
            };
            let ev = ev_res.map_err(|e| ProviderError::InvalidStream(e.to_string()))?;
            let data = ev.data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                break;
            }

            let chunk: SseChunk = serde_json::from_str(data)
                .map_err(|e| ProviderError::InvalidStream(format!("{e}: {data}")))?;

            if !status_sent {
                status_sent = true;
                let _ = events
                    .send(ProviderEvent::Status {
                        status: ProviderHealthStatus::Ok,
                        provider: provider_name.to_owned(),
                        model: model.to_owned(),
                        detail: None,
                    })
                    .await;
            }

            if let Some(usage) = chunk.usage {
                if let Some(p) = usage.prompt_tokens {
                    tokens_in = p;
                }
                if let Some(c) = usage.completion_tokens {
                    tokens_out = c;
                }
            }

            for choice in chunk.choices {
                if let Some(delta) = choice.delta.content
                    && !delta.is_empty()
                {
                    content.push_str(&delta);
                    let _ = events.send(ProviderEvent::Delta(delta)).await;
                }
            }
        }

        if !status_sent {
            let _ = events
                .send(ProviderEvent::Status {
                    status: ProviderHealthStatus::Ok,
                    provider: provider_name.to_owned(),
                    model: model.to_owned(),
                    detail: None,
                })
                .await;
        }

        Ok(CompletionResult {
            content,
            tokens_in,
            tokens_out,
            provider: provider_name.to_owned(),
            model: model.to_owned(),
            fallback_used: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn complete_with_fallback(
        &self,
        providers: &ProvidersConfig,
        secrets: &SecretsConfig,
        endpoints: &ProviderEndpointConfig,
        route: ModelRoute,
        messages: &[ChatMessage],
        max_tokens: u32,
        language: Language,
        events: &mpsc::Sender<ProviderEvent>,
        cancel: &CancellationToken,
    ) -> Result<CompletionResult, ProviderError> {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }

        let is_local_only = providers.active_profile == "local";
        let mut candidates = Vec::new();
        if !is_local_only {
            let primary = match route {
                ModelRoute::Fast => &providers.roles.fast,
                ModelRoute::Strong => &providers.roles.strong,
            };
            if !primary.trim().is_empty() {
                candidates.push(primary.clone());
            }
            for model in &providers.roles.fallback_chain {
                if !model.trim().is_empty() && !candidates.contains(model) {
                    candidates.push(model.clone());
                }
            }
        }

        let (cloud_base, cloud_key, is_openrouter, cloud_name) =
            if providers.active_profile == "custom" {
                let base = endpoints
                    .custom_endpoint
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        let configured = providers.custom_endpoint.trim();
                        (!configured.is_empty()).then_some(configured)
                    })
                    .unwrap_or(&endpoints.openrouter_endpoint);
                let key = (!secrets.keys.custom_api.is_empty())
                    .then_some(secrets.keys.custom_api.as_str());
                (base, key, false, "custom")
            } else {
                let key = (!secrets.keys.openrouter.is_empty())
                    .then_some(secrets.keys.openrouter.as_str());
                (
                    endpoints.openrouter_endpoint.as_str(),
                    key,
                    true,
                    "openrouter",
                )
            };

        let mut any_fallback = false;
        for (idx, model) in candidates.iter().enumerate() {
            if idx > 0 {
                any_fallback = true;
                let _ = events
                    .send(ProviderEvent::Status {
                        status: ProviderHealthStatus::Fallback,
                        provider: cloud_name.to_owned(),
                        model: model.clone(),
                        detail: Some("switching to fallback model".to_owned()),
                    })
                    .await;
            }

            match self
                .stream_chat_single(
                    cloud_base,
                    cloud_key,
                    is_openrouter,
                    &endpoints.http_referer,
                    &endpoints.x_title,
                    cloud_name,
                    model,
                    messages,
                    max_tokens,
                    endpoints.request_timeout,
                    events,
                    cancel,
                )
                .await
            {
                Ok(mut res) => {
                    res.fallback_used = any_fallback;
                    return Ok(res);
                }
                Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
                Err(ProviderError::RateLimited { provider, model }) => {
                    tracing::warn!(provider = %provider, model = %model, "provider rate limited (429)");
                    let _ = events
                        .send(ProviderEvent::Status {
                            status: ProviderHealthStatus::RateLimited,
                            provider,
                            model,
                            detail: Some("HTTP 429".to_owned()),
                        })
                        .await;
                }
                Err(err) => {
                    tracing::warn!(error = %err, model = %model, "cloud provider attempt failed");
                }
            }
        }

        if (providers.offline_fallback_local || is_local_only)
            && !providers.local_endpoint.trim().is_empty()
        {
            match self
                .probe_local_models(&providers.local_endpoint, endpoints.local_probe_timeout)
                .await
            {
                Ok(local_models) => {
                    let chosen_model = if !providers.local_model.trim().is_empty() {
                        providers.local_model.clone()
                    } else {
                        local_models
                            .into_iter()
                            .next()
                            .unwrap_or_else(|| "local".to_owned())
                    };
                    let fallback_used = !is_local_only;
                    if fallback_used {
                        let _ = events
                            .send(ProviderEvent::Status {
                                status: ProviderHealthStatus::Fallback,
                                provider: "local".to_owned(),
                                model: chosen_model.clone(),
                                detail: Some("offline local fallback".to_owned()),
                            })
                            .await;
                    }
                    match self
                        .stream_chat_single(
                            &providers.local_endpoint,
                            None,
                            false,
                            &endpoints.http_referer,
                            &endpoints.x_title,
                            "local",
                            &chosen_model,
                            messages,
                            max_tokens,
                            endpoints.request_timeout,
                            events,
                            cancel,
                        )
                        .await
                    {
                        Ok(mut res) => {
                            res.fallback_used = fallback_used;
                            return Ok(res);
                        }
                        Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
                        Err(err) => {
                            tracing::warn!(error = %err, "local model stream failed");
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "local endpoint probe failed");
                }
            }
        }

        let localized = tr(language, TextKey::NoAiModelAvailable).to_owned();
        let _ = events
            .send(ProviderEvent::Status {
                status: ProviderHealthStatus::Offline,
                provider: cloud_name.to_owned(),
                model: providers.roles.fast.clone(),
                detail: Some(localized.clone()),
            })
            .await;

        Err(ProviderError::AllProvidersUnavailable(localized))
    }
}

fn build_headers(
    api_key: Option<&str>,
    is_openrouter: bool,
    http_referer: &str,
    x_title: &str,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty())
        && let Ok(val) = HeaderValue::from_str(&format!("Bearer {key}"))
    {
        headers.insert(AUTHORIZATION, val);
    }
    if is_openrouter {
        if let Ok(referer) = HeaderValue::from_str(http_referer) {
            headers.insert("HTTP-Referer", referer);
        }
        if let Ok(title) = HeaderValue::from_str(x_title) {
            headers.insert("X-Title", title);
        }
    }
    headers
}
