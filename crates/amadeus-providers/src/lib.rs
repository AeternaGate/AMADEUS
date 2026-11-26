pub mod client;
pub mod error;

pub use client::{
    ChatMessage, CompletionResult, DEFAULT_CHAT_TIMEOUT, DEFAULT_LOCAL_PROBE_TIMEOUT,
    DEFAULT_MODELS_TIMEOUT, DEFAULT_OPENROUTER_ENDPOINT, ModelRoute, OPENROUTER_HTTP_REFERER,
    OPENROUTER_X_TITLE, OpenAiCompatibleClient, ProviderEndpointConfig, ProviderEvent,
};
pub use error::ProviderError;
