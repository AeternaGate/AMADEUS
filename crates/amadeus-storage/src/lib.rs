pub mod config;
pub mod error;
pub mod fs_security;
pub mod home;
pub mod i18n;
pub mod lock;
pub mod logging;
pub mod secrets;
pub mod session;

pub use config::{
    AmadeusConfig, CURRENT_SCHEMA_VERSION, LimitsConfig, LimitsPreset, ProviderRolesConfig,
    ProvidersConfig, SecretKeys, SecretsConfig, TuiConfig, TuiPalette, generate_assistant_id,
};
pub use error::StorageError;
pub use fs_security::{
    atomic_write, atomic_write_restricted, set_restricted_permissions,
    verify_restricted_permissions,
};
pub use home::{
    HomeResolution, HomeSource, InstallMode, ProfilePaths, check_home_writable,
    default_pointer_file_path, default_suggested_home, detect_install_mode, init_profile_tree,
    resolve_amadeus_home, resolve_amadeus_home_with, save_home_path, save_home_path_to,
};
pub use i18n::{Language, TextKey, tr};
pub use lock::{StartLockGuard, acquire_start_lock, is_pid_alive, try_acquire_start_lock};
pub use logging::{RedactingLogWriter, RotatingLogConfig, build_redacting_log_layer, init_logging};
pub use secrets::SecretRegistry;
pub use session::{SessionRecord, SessionRole, SessionStore, session_token_totals};
