use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use amadeus_core::CoreBackend;
use amadeus_daemon::{DaemonConfig, DaemonError, DaemonServer, ShutdownReason};
use amadeus_storage::{
    AmadeusConfig, HomeResolution, Language, ProfilePaths, SecretRegistry, SecretsConfig,
    SessionStore, init_logging, init_profile_tree, resolve_amadeus_home,
};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "amadeus-daemon",
    version,
    about = "AMADEUS local WebSocket control-plane daemon"
)]
struct Cli {
    /// Path to the amadeus-home directory
    #[arg(long)]
    home: Option<PathBuf>,
}

fn register_secrets_into(paths: &ProfilePaths, registry: &SecretRegistry) {
    if paths.secrets_toml().exists() {
        match SecretsConfig::load(&paths.secrets_toml()) {
            Ok(secrets) => {
                registry.register_many([
                    secrets.keys.openrouter.as_str(),
                    secrets.keys.custom_api.as_str(),
                ]);
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to load secrets.toml");
            }
        }
    }
}

async fn run() -> Result<ShutdownReason, DaemonError> {
    let cli = Cli::parse();
    let home = match resolve_amadeus_home(cli.home.as_deref())? {
        HomeResolution::Resolved { path, .. } => path,
        HomeResolution::NeedsWizard { .. } => return Err(DaemonError::HomeNotConfigured),
    };

    let paths = init_profile_tree(&home)?;
    let registry = SecretRegistry::new();
    register_secrets_into(&paths, &registry);
    init_logging(&paths.logs_dir(), registry.clone())?;

    let config = if paths.amadeus_toml().exists() {
        AmadeusConfig::load(&paths.amadeus_toml())?
    } else {
        AmadeusConfig::new_default(Language::En, "Amadeus")
    };

    let secrets = if paths.secrets_toml().exists() {
        match SecretsConfig::load(&paths.secrets_toml()) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(error = %err, "failed to load secrets.toml");
                SecretsConfig::default()
            }
        }
    } else {
        SecretsConfig::default()
    };

    let session = SessionStore::open(paths.current_jsonl())?;
    let backend = Arc::new(CoreBackend::new(paths.clone(), session, config, secrets)?);

    let paths_for_reload = paths.clone();
    let registry_for_reload = registry.clone();
    let mut daemon_cfg = DaemonConfig::new(&home, registry);
    daemon_cfg.reload_secrets_hook = Some(Arc::new(move || {
        register_secrets_into(&paths_for_reload, &registry_for_reload);
    }));

    let handle = DaemonServer::start(daemon_cfg, backend).await?;
    let trigger = handle.shutdown_trigger();

    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        trigger.request_shutdown();
    });

    handle.wait().await
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(ShutdownReason::Restart) => {
            tracing::info!("amadeus-daemon exited for graceful restart");
            ExitCode::SUCCESS
        }
        Ok(ShutdownReason::SignalOrRequested) => {
            tracing::info!("amadeus-daemon exited cleanly");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("amadeus-daemon error: {err}");
            ExitCode::FAILURE
        }
    }
}
