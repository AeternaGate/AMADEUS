use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TOML deserialization error: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("TOML serialization error: {0}")]
    TomlSer(#[from] toml::ser::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported config schema_version: {0}")]
    UnsupportedSchemaVersion(u32),
    #[error("insecure file permissions on {path}: {detail}")]
    InsecurePermissions { path: PathBuf, detail: String },
    #[error("Windows security API error ({context}): code {code}")]
    WindowsSecurity { code: u32, context: &'static str },
    #[error("invalid path: {0}")]
    InvalidPath(String),
    #[error("corrupt session line {line}: {detail}")]
    CorruptSession { line: usize, detail: String },
    #[error("lock already held: {0}")]
    LockContended(PathBuf),
}
