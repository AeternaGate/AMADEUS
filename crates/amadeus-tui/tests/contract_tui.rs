use std::io::Cursor;
use std::time::Duration;

use amadeus_ipc::{Channel, ProviderHealthStatus};
use amadeus_storage::{
    AmadeusConfig, LimitsPreset, ProfilePaths, SecretsConfig, TuiPalette, init_profile_tree,
    verify_restricted_permissions,
};
use amadeus_tui::app::{AppState, FeedEntry, FocusArea};
use amadeus_tui::doctor::{DoctorOptions, run_doctor};
use amadeus_tui::ui::{FULL_ASCII_LOGO, render_app};
use amadeus_tui::wizard::{WizardRunnerOptions, run_wizard_with_io};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;
use tokio::time::timeout;

fn buffer_to_string(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn contract_tui_responsive_80x24_compact_header_and_status_badges() {
    let mut cfg = AmadeusConfig::new_default(amadeus_storage::Language::Ru, "Amadeus");
    cfg.providers.roles.fast = "openrouter/free".to_string();
    let mut app = AppState::new(cfg);
    app.provider_status = ProviderHealthStatus::Fallback;
    app.last_tokens_in = 12;
    app.last_tokens_out = 34;
    app.session_tokens_in = 120;
    app.session_tokens_out = 340;
    app.push_user_message("Привет!");
    app.push_assistant_message("Привет, я на связи.");

    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| render_app(f, &app)).unwrap();

    let rendered = buffer_to_string(&terminal);
    // Compact header on < 35 rows; full ASCII logo must NOT appear.
    assert!(rendered.contains("AMADEUS | Amadeus | openrouter/free | 120/340"));
    assert!(!rendered.contains(FULL_ASCII_LOGO[0]));
    assert!(rendered.contains("[FALLBACK]"));
    assert!(rendered.contains("Привет!"));
    assert!(rendered.contains("Привет, я на связи."));
}

#[test]
fn contract_tui_responsive_120x45_full_logo_and_collapsible_tech_blocks() {
    let mut cfg = AmadeusConfig::new_default(amadeus_storage::Language::En, "Kurisu");
    cfg.tui.collapse_tech_blocks = true;
    let mut app = AppState::new(cfg);
    app.push_tech_block(
        Channel::System,
        "provider.status: rate_limited",
        "HTTP 429 on primary model, switched to openrouter/free",
    );
    app.push_user_message("Check status");

    let backend = TestBackend::new(120, 45);
    let mut terminal = Terminal::new(backend).unwrap();

    // Collapsed by default
    terminal.draw(|f| render_app(f, &app)).unwrap();
    let collapsed = buffer_to_string(&terminal);
    assert!(collapsed.contains(FULL_ASCII_LOGO[0]));
    assert!(collapsed.contains("[+] provider.status: rate_limited"));
    assert!(!collapsed.contains("switched to openrouter/free"));

    // Toggle all tech blocks with Ctrl+T behavior
    app.toggle_all_tech_blocks();
    terminal.draw(|f| render_app(f, &app)).unwrap();
    let expanded = buffer_to_string(&terminal);
    assert!(expanded.contains("[-] provider.status: rate_limited"));
    assert!(expanded.contains("switched to openrouter/free"));

    // Focus feed and toggle single tech block back via Enter
    app.toggle_focus();
    assert_eq!(app.focus, FocusArea::Feed);
    app.toggle_selected_tech_block();
    assert!(matches!(
        app.feed.first(),
        Some(FeedEntry::TechBlock {
            collapsed: true,
            ..
        })
    ));
}

#[test]
fn contract_wizard_non_tty_6_steps_saves_config_secrets_and_pointer() {
    let dir = TempDir::new().unwrap();
    let home_target = dir.path().join("my-amadeus-home");
    let pointer_file = dir.path().join("pointer").join("home.path");

    // 6-step wizard answers (non-TTY):
    // 1. Language: "en"
    // 2. Home path: custom home_target
    // 3. Assistant name: "Kurisu"
    // 4. Provider profile: "openrouter_free" + API key: "sk-or-v1-secret-wizard-key" + model: "openrouter/free"
    // 5. Palette: "amber" + Preset: "deep"
    // 6. Confirm: "y"
    let script = format!(
        "en\n{}\nKurisu\nopenrouter_free\nsk-or-v1-secret-wizard-key\nopenrouter/free\namber\ndeep\ny\n",
        home_target.display()
    );
    let mut input = Cursor::new(script.into_bytes());
    let mut output = Vec::new();

    let result = run_wizard_with_io(
        &mut input,
        &mut output,
        WizardRunnerOptions {
            suggested_home: home_target.clone(),
            pointer_file: pointer_file.clone(),
            openrouter_endpoint: None,
        },
    )
    .unwrap();

    assert_eq!(result.home_path, home_target);
    assert_eq!(result.config.language, amadeus_storage::Language::En);
    assert_eq!(result.config.assistant_name, "Kurisu");
    assert!(result.config.assistant_id.starts_with("amd_"));
    assert_eq!(result.config.tui.palette, TuiPalette::Amber);
    assert_eq!(result.config.limits.preset, LimitsPreset::Deep);
    assert_eq!(result.config.limits.history_window_turns, 36);

    let paths = ProfilePaths::new(&home_target);
    assert!(paths.amadeus_toml().exists());
    assert!(paths.secrets_toml().exists());
    assert!(paths.agents_md().exists());
    verify_restricted_permissions(&paths.secrets_toml()).unwrap();

    let loaded_cfg = AmadeusConfig::load(&paths.amadeus_toml()).unwrap();
    assert_eq!(loaded_cfg.assistant_name, "Kurisu");

    let loaded_secrets = SecretsConfig::load(&paths.secrets_toml()).unwrap();
    assert_eq!(loaded_secrets.keys.openrouter, "sk-or-v1-secret-wizard-key");

    // Wizard must NEVER echo the secret key to output.
    let output_text = String::from_utf8_lossy(&output);
    assert!(!output_text.contains("sk-or-v1-secret-wizard-key"));

    // Pointer file must contain the chosen home path.
    let saved_ptr = std::fs::read_to_string(&pointer_file).unwrap();
    assert!(saved_ptr.trim().ends_with("my-amadeus-home"));

    // Custom provider wizard + SettingsModalState custom_endpoint/roles round-trip
    let custom_dir = dir.path().join("custom-amadeus-home");
    let custom_ptr = dir.path().join("pointer-custom").join("home.path");
    let custom_script = format!(
        "ru\n{}\nAmadeus\ncustom\nhttps://custom.llm.local/v1\nsk-cust-wizard-999\nmy-custom-7b\ncrimson\nbalanced\ny\n",
        custom_dir.display()
    );
    let mut custom_in = Cursor::new(custom_script.into_bytes());
    let mut custom_out = Vec::new();
    let custom_res = run_wizard_with_io(
        &mut custom_in,
        &mut custom_out,
        WizardRunnerOptions {
            suggested_home: custom_dir.clone(),
            pointer_file: custom_ptr,
            openrouter_endpoint: None,
        },
    )
    .unwrap();
    assert_eq!(custom_res.config.providers.active_profile, "custom");
    assert_eq!(
        custom_res.config.providers.custom_endpoint,
        "https://custom.llm.local/v1"
    );
    assert_eq!(custom_res.secrets.keys.custom_api, "sk-cust-wizard-999");
    assert!(!String::from_utf8_lossy(&custom_out).contains("sk-cust-wizard-999"));

    let mut cfg = custom_res.config;
    let mut app = AppState::new(cfg.clone());
    app.settings.selected_field = 4;
    app.settings.cycle_selected(true); // custom -> local
    assert_eq!(app.settings.active_profile, "local");
    app.settings.fast_model = "fast-model-a".to_string();
    app.settings.strong_model = "strong-model-b".to_string();
    app.settings.custom_endpoint = "https://override.example/v1".to_string();
    app.settings.local_model = "qwen2.5:7b".to_string();
    app.settings.apply_to_config(&mut cfg);
    assert_eq!(cfg.providers.active_profile, "local");
    assert_eq!(cfg.providers.roles.fast, "fast-model-a");
    assert_eq!(cfg.providers.roles.strong, "strong-model-b");
    assert_eq!(cfg.providers.custom_endpoint, "https://override.example/v1");
    assert_eq!(cfg.providers.local_model, "qwen2.5:7b");
}

#[tokio::test]
async fn contract_doctor_validates_profile_and_permissions() {
    timeout(Duration::from_secs(2), async {
        let dir = TempDir::new().unwrap();
        let paths = init_profile_tree(dir.path()).unwrap();
        let mut cfg = AmadeusConfig::new_default(amadeus_storage::Language::En, "Amadeus");
        cfg.providers.local_endpoint = "http://127.0.0.1:1/v1".to_string();
        cfg.save(&paths.amadeus_toml()).unwrap();

        let secrets = SecretsConfig::default();
        secrets.save(&paths.secrets_toml()).unwrap();

        let report = run_doctor(DoctorOptions {
            home: dir.path().to_path_buf(),
            check_remote_providers: false,
        })
        .await;

        assert!(report.config_ok);
        assert!(report.secrets_perms_ok);
        assert!(report.writable_ok);
        assert!(report.all_critical_ok());
    })
    .await
    .expect("doctor test timed out");
}
