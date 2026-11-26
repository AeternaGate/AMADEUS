use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use amadeus_ipc::{Channel, DaemonLock, IpcEnvelope, IpcEvent};
use amadeus_providers::{
    DEFAULT_LOCAL_PROBE_TIMEOUT, DEFAULT_MODELS_TIMEOUT, DEFAULT_OPENROUTER_ENDPOINT,
    OpenAiCompatibleClient,
};
use amadeus_storage::{
    AmadeusConfig, Language, ProfilePaths, SecretsConfig, TextKey, is_pid_alive, tr,
    verify_restricted_permissions,
};
use futures_util::{SinkExt, StreamExt};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::daemon_client::build_ws_request;

#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub home: PathBuf,
    pub check_remote_providers: bool,
}

#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub language: Language,
    pub home: PathBuf,
    pub config_ok: bool,
    pub config_detail: String,
    pub secrets_perms_ok: bool,
    pub secrets_detail: String,
    pub writable_ok: bool,
    pub writable_detail: String,
    pub daemon_running: bool,
    pub daemon_detail: String,
    pub openrouter_reachable: Option<bool>,
    pub custom_endpoint_reachable: Option<bool>,
    pub local_reachable: Option<bool>,
}

impl DoctorReport {
    pub fn all_critical_ok(&self) -> bool {
        self.config_ok && self.secrets_perms_ok && self.writable_ok
    }

    pub fn format_summary(&self) -> String {
        let ok = tr(self.language, TextKey::DoctorOk);
        let fail = tr(self.language, TextKey::DoctorFail);
        let mark = |b: bool| if b { ok } else { fail };
        let opt_mark = |b: Option<bool>| match b {
            Some(true) => ok,
            Some(false) => fail,
            None => "SKIP",
        };
        format!(
            "AMADEUS doctor ({})\n\
             - config/amadeus.toml : [{}] {}\n\
             - config/secrets.toml : [{}] {}\n\
             - memory/ & logs/     : [{}] {}\n\
             - daemon (IPC ping)   : [{}] {}\n\
             - OpenRouter API      : [{}]\n\
             - Custom endpoint     : [{}]\n\
             - Local endpoint      : [{}]",
            self.home.display(),
            mark(self.config_ok),
            self.config_detail,
            mark(self.secrets_perms_ok),
            self.secrets_detail,
            mark(self.writable_ok),
            self.writable_detail,
            if self.daemon_running { ok } else { "DOWN" },
            self.daemon_detail,
            opt_mark(self.openrouter_reachable),
            opt_mark(self.custom_endpoint_reachable),
            opt_mark(self.local_reachable),
        )
    }
}

pub async fn run_doctor(options: DoctorOptions) -> DoctorReport {
    let paths = ProfilePaths::new(&options.home);
    let mut language = Language::Ru;

    let (config_ok, config_detail, loaded_cfg) = match AmadeusConfig::load(&paths.amadeus_toml()) {
        Ok(cfg) => {
            language = cfg.language;
            (
                true,
                format!(
                    "schema v{}, assistant={}",
                    cfg.schema_version, cfg.assistant_name
                ),
                Some(cfg),
            )
        }
        Err(err) => (false, err.to_string(), None),
    };

    let (secrets_perms_ok, secrets_detail, openrouter_key, custom_key) =
        if paths.secrets_toml().exists() {
            let perms = verify_restricted_permissions(&paths.secrets_toml());
            let parsed = SecretsConfig::load(&paths.secrets_toml());
            match (perms, parsed) {
                (Ok(()), Ok(sec)) => (
                    true,
                    "restricted permissions verified".to_owned(),
                    Some(sec.keys.openrouter),
                    Some(sec.keys.custom_api),
                ),
                (Err(err), _) => (false, format!("permission check failed: {err}"), None, None),
                (_, Err(err)) => (false, format!("parse failed: {err}"), None, None),
            }
        } else {
            (false, "secrets.toml missing".to_owned(), None, None)
        };

    let (writable_ok, writable_detail) = check_rw_dirs(&paths);

    let (daemon_running, daemon_detail) = check_daemon_ping(&paths).await;

    let (openrouter_reachable, custom_endpoint_reachable, local_reachable) =
        if options.check_remote_providers {
            if let Ok(client) = OpenAiCompatibleClient::new() {
                let or_ok = client
                    .fetch_models(
                        DEFAULT_OPENROUTER_ENDPOINT,
                        openrouter_key.as_deref().filter(|k| !k.is_empty()),
                        true,
                        DEFAULT_MODELS_TIMEOUT,
                    )
                    .await
                    .is_ok();
                let custom_ep = loaded_cfg
                    .as_ref()
                    .map(|c| c.providers.custom_endpoint.trim())
                    .unwrap_or("");
                let custom_ok = if custom_ep.is_empty() {
                    None
                } else {
                    Some(
                        client
                            .fetch_models(
                                custom_ep,
                                custom_key.as_deref().filter(|k| !k.is_empty()),
                                false,
                                DEFAULT_MODELS_TIMEOUT,
                            )
                            .await
                            .is_ok(),
                    )
                };
                let local_ep = loaded_cfg
                    .as_ref()
                    .map(|c| c.providers.local_endpoint.as_str())
                    .unwrap_or("http://127.0.0.1:11434/v1");
                let loc_ok = if local_ep.trim().is_empty() {
                    None
                } else {
                    Some(
                        client
                            .probe_local_models(local_ep, DEFAULT_LOCAL_PROBE_TIMEOUT)
                            .await
                            .is_ok(),
                    )
                };
                (Some(or_ok), custom_ok, loc_ok)
            } else {
                (Some(false), Some(false), Some(false))
            }
        } else {
            (None, None, None)
        };

    DoctorReport {
        language,
        home: options.home,
        config_ok,
        config_detail,
        secrets_perms_ok,
        secrets_detail,
        writable_ok,
        writable_detail,
        daemon_running,
        daemon_detail,
        openrouter_reachable,
        custom_endpoint_reachable,
        local_reachable,
    }
}

fn check_rw_dirs(paths: &ProfilePaths) -> (bool, String) {
    for dir in [paths.memory_dir(), paths.logs_dir()] {
        if let Err(err) = fs::create_dir_all(&dir) {
            return (false, format!("{}: {err}", dir.display()));
        }
        let probe = dir.join(format!(".doctor_probe.{}", std::process::id()));
        if let Err(err) = fs::write(&probe, b"ok") {
            return (false, format!("cannot write {}: {err}", dir.display()));
        }
        let _ = fs::remove_file(&probe);
    }
    (true, "writable".to_owned())
}

async fn check_daemon_ping(paths: &ProfilePaths) -> (bool, String) {
    let lock_path = paths.daemon_lock();
    if !lock_path.exists() {
        return (false, "daemon.lock not present".to_owned());
    }
    let raw = match fs::read_to_string(&lock_path) {
        Ok(r) => r,
        Err(err) => return (false, format!("failed reading daemon.lock: {err}")),
    };
    let lock = match DaemonLock::from_json_str(&raw) {
        Ok(l) => l,
        Err(err) => return (false, format!("invalid daemon.lock: {err}")),
    };
    if !is_pid_alive(lock.pid) {
        return (false, format!("stale pid {}", lock.pid));
    }
    let req = match build_ws_request(&lock) {
        Ok(r) => r,
        Err(err) => return (false, err.to_string()),
    };

    let ping_res = timeout(Duration::from_secs(2), async {
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await.ok()?;
        let _snap = ws.next().await;
        let ping = IpcEnvelope::new(
            "doctor_ping",
            Channel::System,
            &IpcEvent::SystemPing(Default::default()),
        )
        .ok()?;
        ws.send(WsMessage::Text(ping.to_json_string().ok()?.into()))
            .await
            .ok()?;
        while let Some(Ok(frame)) = ws.next().await {
            if let WsMessage::Text(text) = frame
                && let Ok(env) = IpcEnvelope::from_json_str(&text)
                && let Ok(IpcEvent::SystemPong(pong)) = env.decode_event()
            {
                return Some(format!("pid {}, version {}", pong.pid, pong.version));
            }
        }
        None
    })
    .await;

    match ping_res {
        Ok(Some(info)) => (true, info),
        _ => (false, format!("pid {} unreachable over WS", lock.pid)),
    }
}
