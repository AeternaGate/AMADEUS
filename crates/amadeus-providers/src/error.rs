use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("HTTP client initialization error: {0}")]
    ClientInit(String),
    #[error("request cancelled")]
    Cancelled,
    #[error("rate limited (429) on {provider}/{model}")]
    RateLimited { provider: String, model: String },
    #[error("HTTP {status} from {provider}/{model}: {body}")]
    HttpStatus {
        status: u16,
        provider: String,
        model: String,
        body: String,
    },
    #[error("request timed out on {provider}/{model}")]
    Timeout { provider: String, model: String },
    #[error("transport error on {provider}/{model}: {detail}")]
    Transport {
        provider: String,
        model: String,
        detail: String,
    },
    #[error("invalid SSE stream payload: {0}")]
    InvalidStream(String),
    #[error("{0}")]
    AllProvidersUnavailable(String),
}

impl ProviderError {
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::RateLimited { .. } | Self::Timeout { .. } | Self::Transport { .. } => true,
            Self::HttpStatus { status, .. } => *status == 408 || *status == 429 || *status >= 500,
            Self::ClientInit(_)
            | Self::Cancelled
            | Self::InvalidStream(_)
            | Self::AllProvidersUnavailable(_) => false,
        }
    }
}
