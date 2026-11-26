use std::fmt;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Language, StorageError, atomic_write, atomic_write_restricted};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TuiPalette {
    #[default]
    Crimson,
    Amber,
    Monochrome,
    Obsidian,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiConfig {
    pub palette: TuiPalette,
    pub collapse_tech_blocks: bool,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            palette: TuiPalette::Crimson,
            collapse_tech_blocks: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRolesConfig {
    pub fast: String,
    pub strong: String,
    pub fallback_chain: Vec<String>,
}

impl Default for ProviderRolesConfig {
    fn default() -> Self {
        Self {
            fast: "openrouter/free".to_string(),
            strong: "openrouter/free".to_string(),
            fallback_chain: vec!["openrouter/free".to_string()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvidersConfig {
    pub active_profile: String,
    #[serde(default)]
    pub custom_endpoint: String,
    pub offline_fallback_local: bool,
    pub local_endpoint: String,
    pub local_model: String,
    pub roles: ProviderRolesConfig,
}

impl Default for ProvidersConfig {
    fn default() -> Self {
        Self {
            active_profile: "openrouter_free".to_string(),
            custom_endpoint: String::new(),
            offline_fallback_local: true,
            local_endpoint: "http://127.0.0.1:11434/v1".to_string(),
            local_model: String::new(),
            roles: ProviderRolesConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitsPreset {
    UltraEco,
    #[default]
    Balanced,
    Deep,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitsConfig {
    pub preset: LimitsPreset,
    pub history_window_turns: usize,
    pub max_response_tokens: u32,
}

impl LimitsConfig {
    pub fn for_preset(preset: LimitsPreset) -> Self {
        match preset {
            LimitsPreset::UltraEco => Self {
                preset,
                history_window_turns: 8,
                max_response_tokens: 512,
            },
            LimitsPreset::Balanced => Self {
                preset,
                history_window_turns: 20,
                max_response_tokens: 1024,
            },
            LimitsPreset::Deep => Self {
                preset,
                history_window_turns: 36,
                max_response_tokens: 2048,
            },
        }
    }
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self::for_preset(LimitsPreset::Balanced)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmadeusConfig {
    pub schema_version: u32,
    pub language: Language,
    pub assistant_name: String,
    pub assistant_id: String,
    #[serde(default)]
    pub tui: TuiConfig,
    #[serde(default)]
    pub providers: ProvidersConfig,
    #[serde(default)]
    pub limits: LimitsConfig,
}

impl AmadeusConfig {
    pub fn new_default(language: Language, assistant_name: impl Into<String>) -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            language,
            assistant_name: assistant_name.into(),
            assistant_id: generate_assistant_id(),
            tui: TuiConfig::default(),
            providers: ProvidersConfig::default(),
            limits: LimitsConfig::default(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, StorageError> {
        let raw = fs::read_to_string(path)?;
        let cfg: Self = toml::from_str(&raw)?;
        if cfg.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(StorageError::UnsupportedSchemaVersion(cfg.schema_version));
        }
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<(), StorageError> {
        if self.schema_version != CURRENT_SCHEMA_VERSION {
            return Err(StorageError::UnsupportedSchemaVersion(self.schema_version));
        }
        let body = toml::to_string_pretty(self)?;
        atomic_write(path, body.as_bytes())
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretKeys {
    #[serde(default)]
    pub openrouter: String,
    #[serde(default)]
    pub custom_api: String,
}

impl fmt::Debug for SecretKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mask = |v: &str| {
            if v.is_empty() {
                "<empty>"
            } else {
                "[REDACTED]"
            }
        };
        f.debug_struct("SecretKeys")
            .field("openrouter", &mask(&self.openrouter))
            .field("custom_api", &mask(&self.custom_api))
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsConfig {
    #[serde(default)]
    pub keys: SecretKeys,
}

impl SecretsConfig {
    pub fn load(path: &Path) -> Result<Self, StorageError> {
        let raw = fs::read_to_string(path)?;
        Ok(toml::from_str(&raw)?)
    }

    pub fn save(&self, path: &Path) -> Result<(), StorageError> {
        let body = toml::to_string_pretty(self)?;
        atomic_write_restricted(path, body.as_bytes())
    }
}

pub fn generate_assistant_id() -> String {
    let raw = Uuid::new_v4().simple().to_string();
    format!("amd_{}", &raw[..12])
}
