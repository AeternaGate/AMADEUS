use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use amadeus_ipc::{
    Channel, ChatCancelPayload, ChatSendPayload, ConfigReloadPayload, IpcEnvelope, IpcEvent,
    SessionResetPayload, SystemRestartPayload,
};
use amadeus_storage::{
    AmadeusConfig, HomeResolution, ProfilePaths, default_pointer_file_path, init_profile_tree,
    resolve_amadeus_home,
};
use amadeus_tui::TuiError;
use amadeus_tui::app::{AppState, FocusArea};
use amadeus_tui::daemon_client::{
    RECONNECT_BACKOFF_MS, connect_daemon_ws, ensure_daemon_running, try_read_live_daemon_lock,
};
use amadeus_tui::doctor::{DoctorOptions, run_doctor};
use amadeus_tui::ui::render_app;
use amadeus_tui::wizard::{WizardRunnerOptions, run_wizard_interactive};
use clap::{Parser, Subcommand};
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::{SinkExt, StreamExt};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

#[derive(Debug, Parser)]
#[command(
    name = "amadeus",
    version,
    about = "AMADEUS personal local AI assistant"
)]
struct Cli {
    /// Path to amadeus-home workspace directory
    #[arg(long, global = true)]
    home: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run diagnostics on configuration, permissions, daemon, and providers
    Doctor,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Some(Commands::Doctor) => run_doctor_cli(cli.home).await,
        None => match run_tui_cli(cli.home).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("amadeus error: {err}");
                ExitCode::FAILURE
            }
        },
    }
}

async fn run_doctor_cli(home_arg: Option<PathBuf>) -> ExitCode {
    let home = match resolve_amadeus_home(home_arg.as_deref()) {
        Ok(HomeResolution::Resolved { path, .. }) => path,
        Ok(HomeResolution::NeedsWizard { suggested_default }) => {
            eprintln!(
                "amadeus-home is not initialized yet (suggested: {}). Run `amadeus` first.",
                suggested_default.display()
            );
            return ExitCode::FAILURE;
        }
        Err(err) => {
            eprintln!("failed resolving amadeus-home: {err}");
            return ExitCode::FAILURE;
        }
    };

    let report = run_doctor(DoctorOptions {
        home,
        check_remote_providers: true,
    })
    .await;
    println!("{}", report.format_summary());
    if report.all_critical_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

async fn run_tui_cli(home_arg: Option<PathBuf>) -> Result<(), TuiError> {
    let home = match resolve_amadeus_home(home_arg.as_deref())? {
        HomeResolution::Resolved { path, .. } => {
            let paths = ProfilePaths::new(&path);
            if !paths.amadeus_toml().exists() {
                let pointer_file = default_pointer_file_path()?;
                run_wizard_interactive(WizardRunnerOptions {
                    suggested_home: path,
                    pointer_file,
                    openrouter_endpoint: None,
                })?
                .home_path
            } else {
                path
            }
        }
        HomeResolution::NeedsWizard { suggested_default } => {
            let pointer_file = default_pointer_file_path()?;
            run_wizard_interactive(WizardRunnerOptions {
                suggested_home: suggested_default,
                pointer_file,
                openrouter_endpoint: None,
            })?
            .home_path
        }
    };

    let paths = init_profile_tree(&home)?;
    let config = AmadeusConfig::load(&paths.amadeus_toml())?;
    let initial_lock = ensure_daemon_running(&home).await?;

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        println!(
            "AMADEUS initialized at {} (daemon port {})",
            home.display(),
            initial_lock.port
        );
        return Ok(());
    }

    struct TerminalCleanup;
    impl Drop for TerminalCleanup {
        fn drop(&mut self) {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
        }
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let _cleanup = TerminalCleanup;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = AppState::new(config);
    let mut ws = connect_daemon_ws(&initial_lock).await?;
    let mut term_events = EventStream::new();

    'main_loop: while !app.should_quit {
        terminal.draw(|f| render_app(f, &app))?;

        tokio::select! {
            maybe_ws = ws.next() => {
                match maybe_ws {
                    Some(Ok(WsMessage::Text(text))) => {
                        if let Ok(env) = IpcEnvelope::from_json_str(&text)
                            && let Ok(ev) = env.decode_event()
                        {
                            app.apply_ipc_event(ev);
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => {
                        app.reconnecting = true;
                        terminal.draw(|f| render_app(f, &app))?;
                        match reconnect_with_backoff(&paths).await {
                            Ok(new_ws) => {
                                ws = new_ws;
                                app.reconnecting = false;
                            }
                            Err(err) => {
                                app.notice = Some(format!("reconnect failed: {err}"));
                                break 'main_loop;
                            }
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
            maybe_ev = term_events.next() => {
                match maybe_ev {
                    Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                        if let Some(outbound) = handle_key_event(&mut app, &paths, key) {
                            for env in outbound {
                                if let Ok(json) = env.to_json_string() {
                                    let _ = ws.send(WsMessage::Text(json.into())).await;
                                }
                            }
                        }
                    }
                    Some(Ok(Event::Resize(_, _))) => {}
                    Some(Err(err)) => return Err(TuiError::Io(err)),
                    None => break 'main_loop,
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

async fn reconnect_with_backoff(
    paths: &ProfilePaths,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    TuiError,
> {
    let mut last_err = None;
    for attempt in 0..20 {
        let delay = RECONNECT_BACKOFF_MS[attempt.min(RECONNECT_BACKOFF_MS.len() - 1)];
        tokio::time::sleep(Duration::from_millis(delay)).await;
        if let Some(lock) = try_read_live_daemon_lock(paths) {
            match connect_daemon_ws(&lock).await {
                Ok(ws) => return Ok(ws),
                Err(err) => last_err = Some(err),
            }
        }
    }
    let lock = ensure_daemon_running(&paths.root).await?;
    connect_daemon_ws(&lock)
        .await
        .map_err(|e| last_err.unwrap_or(e))
}

fn next_req_id() -> String {
    format!("req_{}", &Uuid::new_v4().simple().to_string()[..12])
}

fn handle_key_event(
    app: &mut AppState,
    paths: &ProfilePaths,
    key: KeyEvent,
) -> Option<Vec<IpcEnvelope>> {
    if app.settings.open {
        return handle_settings_key(app, paths, key);
    }

    match (key.code, key.modifiers) {
        (KeyCode::Char('q'), m) if m.contains(KeyModifiers::CONTROL) => {
            app.should_quit = true;
            None
        }
        (KeyCode::Char('c'), m) if m.contains(KeyModifiers::CONTROL) => {
            app.should_quit = true;
            None
        }
        (KeyCode::F(2), _) => {
            app.settings.open = true;
            None
        }
        (KeyCode::Char('s'), m) if m.contains(KeyModifiers::CONTROL) => {
            app.settings.open = true;
            None
        }
        (KeyCode::Char('t'), m) if m.contains(KeyModifiers::CONTROL) => {
            app.toggle_all_tech_blocks();
            None
        }
        (KeyCode::Char('l'), m) if m.contains(KeyModifiers::CONTROL) => {
            let env = IpcEnvelope::new(
                next_req_id(),
                Channel::System,
                &IpcEvent::SessionReset(SessionResetPayload {}),
            )
            .ok()?;
            Some(vec![env])
        }
        (KeyCode::Tab, _) => {
            app.toggle_focus();
            None
        }
        (KeyCode::Esc, _) => {
            let env = IpcEnvelope::new(
                next_req_id(),
                Channel::Tui,
                &IpcEvent::ChatCancel(ChatCancelPayload {
                    target_request_id: app.active_request_id.clone(),
                }),
            )
            .ok()?;
            Some(vec![env])
        }
        (KeyCode::Up, _) if app.focus == FocusArea::Feed => {
            app.move_feed_selection(-1);
            None
        }
        (KeyCode::Down, _) if app.focus == FocusArea::Feed => {
            app.move_feed_selection(1);
            None
        }
        (KeyCode::Enter, _) if app.focus == FocusArea::Feed => {
            app.toggle_selected_tech_block();
            None
        }
        (KeyCode::Enter, m) if m.contains(KeyModifiers::SHIFT) || m.contains(KeyModifiers::ALT) => {
            app.input.push('\n');
            None
        }
        (KeyCode::Char('j'), m) if m.contains(KeyModifiers::CONTROL) => {
            app.input.push('\n');
            None
        }
        (KeyCode::Enter, _) => {
            let text = app.input.trim().to_owned();
            app.input.clear();
            if text.is_empty() {
                return None;
            }
            if text == "/quit" {
                app.should_quit = true;
                return None;
            }
            if text == "/restart" {
                let env = IpcEnvelope::new(
                    next_req_id(),
                    Channel::System,
                    &IpcEvent::SystemRestart(SystemRestartPayload {}),
                )
                .ok()?;
                return Some(vec![env]);
            }
            if text == "/clear" {
                let env = IpcEnvelope::new(
                    next_req_id(),
                    Channel::System,
                    &IpcEvent::SessionReset(SessionResetPayload {}),
                )
                .ok()?;
                return Some(vec![env]);
            }

            app.push_user_message(text.clone());
            let env = IpcEnvelope::new(
                next_req_id(),
                Channel::Tui,
                &IpcEvent::ChatSend(ChatSendPayload { text }),
            )
            .ok()?;
            Some(vec![env])
        }
        (KeyCode::Backspace, _) if app.focus == FocusArea::Input => {
            app.input.pop();
            None
        }
        (KeyCode::Char(c), m)
            if app.focus == FocusArea::Input
                && !m.contains(KeyModifiers::CONTROL)
                && !m.contains(KeyModifiers::ALT) =>
        {
            app.input.push(c);
            None
        }
        _ => None,
    }
}

fn handle_settings_key(
    app: &mut AppState,
    paths: &ProfilePaths,
    key: KeyEvent,
) -> Option<Vec<IpcEnvelope>> {
    match key.code {
        KeyCode::Esc => {
            app.settings.open = false;
            None
        }
        KeyCode::Up => {
            app.settings.selected_field = app.settings.selected_field.saturating_sub(1);
            None
        }
        KeyCode::Down => {
            app.settings.selected_field = (app.settings.selected_field + 1)
                .min(amadeus_tui::app::SettingsModalState::MAX_FIELD_INDEX);
            None
        }
        KeyCode::Left => {
            app.settings.cycle_selected(false);
            None
        }
        KeyCode::Right => {
            app.settings.cycle_selected(true);
            None
        }
        KeyCode::Backspace => {
            match app.settings.selected_field {
                5 => {
                    app.settings.assistant_name.pop();
                }
                6 => {
                    app.settings.fast_model.pop();
                }
                7 => {
                    app.settings.strong_model.pop();
                }
                8 => {
                    app.settings.custom_endpoint.pop();
                }
                9 => {
                    app.settings.local_endpoint.pop();
                }
                10 => {
                    app.settings.local_model.pop();
                }
                _ => {}
            }
            None
        }
        KeyCode::Char(c) => {
            match app.settings.selected_field {
                5 => app.settings.assistant_name.push(c),
                6 => app.settings.fast_model.push(c),
                7 => app.settings.strong_model.push(c),
                8 => app.settings.custom_endpoint.push(c),
                9 => app.settings.local_endpoint.push(c),
                10 => app.settings.local_model.push(c),
                _ => {}
            }
            None
        }
        KeyCode::Enter => {
            app.settings.apply_to_config(&mut app.config);
            app.active_provider = app.config.providers.active_profile.clone();
            app.active_model = if app.active_provider == "local"
                && !app.config.providers.local_model.trim().is_empty()
            {
                app.config.providers.local_model.clone()
            } else {
                app.config.providers.roles.fast.clone()
            };
            if let Err(err) = app.config.save(&paths.amadeus_toml()) {
                app.notice = Some(format!("save failed: {err}"));
                app.settings.open = false;
                return None;
            }
            app.settings.open = false;
            let env = IpcEnvelope::new(
                next_req_id(),
                Channel::System,
                &IpcEvent::ConfigReload(ConfigReloadPayload {}),
            )
            .ok()?;
            Some(vec![env])
        }
        _ => None,
    }
}
