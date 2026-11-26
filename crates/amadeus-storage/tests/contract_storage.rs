use std::fs::{self, OpenOptions};
use std::io::Write;

use amadeus_storage::{
    AmadeusConfig, CURRENT_SCHEMA_VERSION, HomeResolution, HomeSource, InstallMode, Language,
    LimitsConfig, LimitsPreset, RotatingLogConfig, SecretKeys, SecretRegistry, SecretsConfig,
    SessionRecord, SessionRole, SessionStore, TextKey, acquire_start_lock,
    build_redacting_log_layer, check_home_writable, detect_install_mode, init_profile_tree,
    is_pid_alive, resolve_amadeus_home_with, save_home_path_to, session_token_totals, tr,
    try_acquire_start_lock, verify_restricted_permissions,
};
use chrono::Utc;
use tempfile::tempdir;
use tracing_subscriber::layer::SubscriberExt;

#[test]
fn contract_home_resolution_profile_and_secrets_acl() {
    let dir = tempdir().expect("create tempdir");
    let cli_dir = dir.path().join("cli_home");
    let env_dir = dir.path().join("env_home");
    let ptr_home = dir.path().join("ptr_home");
    let default_home = dir.path().join("default_home");
    let pointer_file = dir.path().join("cfg").join("amadeus").join("home.path");

    // Tier 4: NeedsWizard when none of cli, env, pointer_file exist
    let res4 = resolve_amadeus_home_with(None, None, Some(&pointer_file), &default_home)
        .expect("tier 4 resolution");
    assert_eq!(
        res4,
        HomeResolution::NeedsWizard {
            suggested_default: default_home.clone()
        }
    );

    // Save pointer file via save_home_path_to -> Tier 3
    save_home_path_to(&pointer_file, &ptr_home).expect("save pointer file");
    let res3 = resolve_amadeus_home_with(None, None, Some(&pointer_file), &default_home)
        .expect("tier 3 resolution");
    assert_eq!(
        res3,
        HomeResolution::Resolved {
            path: ptr_home.clone(),
            source: HomeSource::PointerFile,
        }
    );

    // Tier 2: AMADEUS_HOME overrides pointer file
    let env_str = env_dir.to_string_lossy().to_string();
    let res2 = resolve_amadeus_home_with(None, Some(&env_str), Some(&pointer_file), &default_home)
        .expect("tier 2 resolution");
    assert_eq!(
        res2,
        HomeResolution::Resolved {
            path: env_dir.clone(),
            source: HomeSource::EnvVar,
        }
    );

    // Tier 1: --home overrides env and pointer file
    let res1 = resolve_amadeus_home_with(
        Some(&cli_dir),
        Some(&env_str),
        Some(&pointer_file),
        &default_home,
    )
    .expect("tier 1 resolution");
    assert_eq!(
        res1,
        HomeResolution::Resolved {
            path: cli_dir.clone(),
            source: HomeSource::CliFlag,
        }
    );

    // Profile tree initialization & writable check
    let home = dir.path().join("amadeus-home");
    check_home_writable(&home).expect("home writable");
    let paths = init_profile_tree(&home).expect("init profile tree");

    let expected_dirs = [
        paths.bin_dir(),
        paths.config_dir(),
        paths.runtime_dir(),
        paths.memory_dir(),
        paths.session_dir(),
        paths.memory_self_dir(),
        paths.memory_user_dir(),
        paths.memory_projects_dir(),
        paths.memory_knowledge_dir(),
        paths.avatars_dir(),
        paths.models_dir(),
        paths.backups_dir(),
        paths.logs_dir(),
    ];
    for d in &expected_dirs {
        assert!(d.is_dir(), "expected dir to exist: {}", d.display());
    }
    assert!(paths.agents_md().is_file(), "AGENTS.md must be created");

    // InstallMode detection
    let fake_bin = paths.bin_dir().join(if cfg!(windows) {
        "amadeus.exe"
    } else {
        "amadeus"
    });
    fs::write(&fake_bin, b"stub").expect("write stub exe");
    assert_eq!(
        detect_install_mode(&home, Some(&fake_bin)),
        InstallMode::Portable
    );
    let system_bin = dir.path().join("usr_bin").join("amadeus");
    assert_eq!(
        detect_install_mode(&home, Some(&system_bin)),
        InstallMode::System
    );

    // AmadeusConfig defaults, presets, and TOML round-trip
    let eco = LimitsConfig::for_preset(LimitsPreset::UltraEco);
    let bal = LimitsConfig::for_preset(LimitsPreset::Balanced);
    let deep = LimitsConfig::for_preset(LimitsPreset::Deep);
    assert!(eco.history_window_turns < bal.history_window_turns);
    assert!(bal.history_window_turns < deep.history_window_turns);
    assert!(eco.max_response_tokens < bal.max_response_tokens);
    assert!(bal.max_response_tokens < deep.max_response_tokens);

    let mut cfg = AmadeusConfig::new_default(Language::Ru, "Amadeus");
    cfg.providers.active_profile = "custom".to_string();
    cfg.providers.custom_endpoint = "https://llm.local.test/v1".to_string();
    assert_eq!(cfg.schema_version, CURRENT_SCHEMA_VERSION);
    assert!(cfg.assistant_id.starts_with("amd_"));
    cfg.save(&paths.amadeus_toml()).expect("save amadeus.toml");
    let loaded_cfg = AmadeusConfig::load(&paths.amadeus_toml()).expect("load amadeus.toml");
    assert_eq!(loaded_cfg, cfg);

    // Backwards-compatible TOML deserialization without custom_endpoint field
    let legacy_raw = fs::read_to_string(paths.amadeus_toml())
        .expect("read amadeus.toml")
        .lines()
        .filter(|line| !line.starts_with("custom_endpoint ="))
        .collect::<Vec<_>>()
        .join("\n");
    let legacy_path = paths.config_dir().join("legacy_check.toml");
    fs::write(&legacy_path, legacy_raw).expect("write legacy_check.toml");
    let legacy_cfg = AmadeusConfig::load(&legacy_path).expect("load legacy amadeus.toml");
    assert_eq!(legacy_cfg.providers.custom_endpoint, "");
    let _ = fs::remove_file(&legacy_path);

    // SecretsConfig atomic write + restricted ACL / 0o600 verification
    let secrets = SecretsConfig {
        keys: SecretKeys {
            openrouter: "sk-or-v1-supersecret-test-key-123456".to_string(),
            custom_api: "cust-secret-abcdef".to_string(),
        },
    };
    let debug_repr = format!("{secrets:?}");
    assert!(!debug_repr.contains("sk-or-v1-supersecret"));
    assert!(!debug_repr.contains("cust-secret-abcdef"));

    secrets
        .save(&paths.secrets_toml())
        .expect("save secrets.toml");
    let loaded_secrets = SecretsConfig::load(&paths.secrets_toml()).expect("load secrets.toml");
    assert_eq!(loaded_secrets, secrets);

    // Zero leftover *.tmp.* files in config/
    let tmp_leftovers: Vec<_> = fs::read_dir(paths.config_dir())
        .expect("read config dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(
        tmp_leftovers.is_empty(),
        "unexpected temp files in config dir: {tmp_leftovers:?}"
    );

    verify_restricted_permissions(&paths.secrets_toml())
        .expect("secrets.toml must have restricted user-only permissions");
    #[cfg(windows)]
    assert!(
        verify_restricted_permissions(&paths.amadeus_toml()).is_err(),
        "non-restricted amadeus.toml must be rejected by DACL verifier"
    );
}

#[test]
fn contract_secret_registry_masks_rotated_logs() {
    let dir = tempdir().expect("create tempdir");
    let logs_dir = dir.path().join("logs");

    let api_secret = "sk-or-v1-contract-secret-9988776655";
    let daemon_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    let registry = SecretRegistry::new();
    registry.register(""); // Empty string guard: must not corrupt output
    registry.register(api_secret);
    registry.register(daemon_token);

    assert_eq!(
        registry.redact("normal text without secrets"),
        "normal text without secrets"
    );
    assert_eq!(
        registry.redact(&format!("key={api_secret} tok={daemon_token}")),
        "key=[REDACTED] tok=[REDACTED]"
    );

    let layer = build_redacting_log_layer(
        &logs_dir,
        registry.clone(),
        RotatingLogConfig {
            max_bytes: 512,
            max_files: 5,
        },
    )
    .expect("build redacting log layer");

    let subscriber = tracing_subscriber::registry().with(layer);
    tracing::subscriber::with_default(subscriber, || {
        for i in 0..16 {
            tracing::info!(
                iteration = i,
                auth_header = %format!("Bearer {daemon_token}"),
                "calling provider with key:\n{api_secret}\nnormal marker line {i}"
            );
        }
        tracing::error!("multiline secret leak check:\nline1\n{api_secret}\n{daemon_token}\ndone");
    });

    let entries: Vec<_> = fs::read_dir(&logs_dir)
        .expect("read logs dir")
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();

    assert!(
        entries.iter().any(|p| p.ends_with("amadeus.log")),
        "amadeus.log must exist"
    );
    assert!(
        entries.iter().any(|p| p.ends_with("amadeus.log.1")),
        "rotation must produce amadeus.log.1"
    );
    assert!(
        entries.len() <= 5,
        "rotated files must not exceed max_files=5, found {}",
        entries.len()
    );

    let mut saw_redacted = false;
    let mut saw_normal = false;
    for path in &entries {
        let content = fs::read_to_string(path).expect("read log file");
        assert!(
            !content.contains(api_secret),
            "raw api secret leaked in {}",
            path.display()
        );
        assert!(
            !content.contains(daemon_token),
            "raw daemon token leaked in {}",
            path.display()
        );
        assert!(
            !content.contains("\x1b["),
            "ANSI escape sequences must not appear in {}",
            path.display()
        );
        if content.contains("[REDACTED]") {
            saw_redacted = true;
        }
        if content.contains("normal marker line") {
            saw_normal = true;
        }
    }

    assert!(saw_redacted, "expected [REDACTED] in log output");
    assert!(saw_normal, "expected normal log text intact");
}

#[test]
fn contract_session_jsonl_reset_crash_recovery_and_locks() {
    let dir = tempdir().expect("create tempdir");
    let jsonl_path = dir
        .path()
        .join("memory")
        .join("session")
        .join("current.jsonl");

    let store = SessionStore::open(&jsonl_path).expect("open session store");
    assert!(store.load_active_session().expect("empty load").is_empty());

    let r1 = SessionRecord {
        id: "msg_01".to_string(),
        ts: Utc::now(),
        role: SessionRole::User,
        channel: "tui".to_string(),
        content: "Привет".to_string(),
        model: None,
        tokens_in: 0,
        tokens_out: 0,
    };
    let r2 = SessionRecord {
        id: "msg_02".to_string(),
        ts: Utc::now(),
        role: SessionRole::Assistant,
        channel: "tui".to_string(),
        content: "Привет! Чем помочь?".to_string(),
        model: Some("openrouter/free".to_string()),
        tokens_in: 12,
        tokens_out: 8,
    };
    store.append_record(&r1).expect("append r1");
    store.append_record(&r2).expect("append r2");

    let reopened = SessionStore::open(&jsonl_path).expect("reopen");
    assert_eq!(
        reopened.load_active_session().expect("load 2"),
        vec![r1, r2]
    );

    store
        .append_reset_marker("tui")
        .expect("append system_reset");

    let r3 = SessionRecord {
        id: "msg_03".to_string(),
        ts: Utc::now(),
        role: SessionRole::User,
        channel: "tui".to_string(),
        content: "Новая сессия".to_string(),
        model: None,
        tokens_in: 0,
        tokens_out: 0,
    };
    let r4 = SessionRecord {
        id: "msg_04".to_string(),
        ts: Utc::now(),
        role: SessionRole::Assistant,
        channel: "tui".to_string(),
        content: "Готово".to_string(),
        model: Some("openrouter/free".to_string()),
        tokens_in: 5,
        tokens_out: 3,
    };
    store.append_record(&r3).expect("append r3");
    store.append_record(&r4).expect("append r4");

    // Simulate crash leaving truncated trailing line without newline
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&jsonl_path)
            .expect("open raw jsonl");
        f.write_all(br#"{"id":"msg_corrupt","ts":"2026-11-26T"#)
            .expect("write truncated line");
        f.sync_all().expect("sync");
    }

    let active = store.load_active_session().expect("crash-safe load");
    assert_eq!(active, vec![r3.clone(), r4.clone()]);
    assert_eq!(session_token_totals(&active), (5, 3));

    // Appending after crash heals truncated tail without losing r3/r4
    let r5 = SessionRecord {
        id: "msg_05".to_string(),
        ts: Utc::now(),
        role: SessionRole::User,
        channel: "tui".to_string(),
        content: "После сбоя".to_string(),
        model: None,
        tokens_in: 0,
        tokens_out: 0,
    };
    store.append_record(&r5).expect("append after crash");
    let recovered = store.load_active_session().expect("load after recovery");
    assert_eq!(recovered, vec![r3, r4, r5]);

    // OS file lock (daemon.start.lock) & PID liveness
    let lock_path = dir.path().join("runtime").join("daemon.start.lock");
    let guard = acquire_start_lock(&lock_path).expect("acquire start lock");
    assert!(
        try_acquire_start_lock(&lock_path)
            .expect("try lock while held")
            .is_none(),
        "second handle must observe contention"
    );
    drop(guard);
    assert!(
        try_acquire_start_lock(&lock_path)
            .expect("try lock after drop")
            .is_some(),
        "lock must be acquirable after drop"
    );

    assert!(is_pid_alive(std::process::id()));
    assert!(!is_pid_alive(0));

    // i18n spot checks
    assert_eq!(
        tr(Language::Ru, TextKey::NoAiModelAvailable),
        "Нет доступа к ИИ модели"
    );
    assert_eq!(
        tr(Language::En, TextKey::NoAiModelAvailable),
        "No AI model available"
    );
}
