use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use amadeus_providers::{
    DEFAULT_MODELS_TIMEOUT, DEFAULT_OPENROUTER_ENDPOINT, OpenAiCompatibleClient,
};
use amadeus_storage::{
    AmadeusConfig, Language, LimitsConfig, LimitsPreset, SecretKeys, SecretsConfig, TextKey,
    TuiPalette, check_home_writable, init_profile_tree, save_home_path_to, tr,
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::terminal;

use crate::TuiError;

#[derive(Debug, Clone)]
pub struct WizardRunnerOptions {
    pub suggested_home: PathBuf,
    pub pointer_file: PathBuf,
    pub openrouter_endpoint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WizardOutcome {
    pub home_path: PathBuf,
    pub config: AmadeusConfig,
    pub secrets: SecretsConfig,
}

pub fn run_wizard_interactive(options: WizardRunnerOptions) -> Result<WizardOutcome, TuiError> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let is_tty = stdin.is_terminal();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    run_wizard_core(&mut reader, &mut writer, options, is_tty)
}

pub fn run_wizard_with_io<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    options: WizardRunnerOptions,
) -> Result<WizardOutcome, TuiError> {
    run_wizard_core(reader, writer, options, false)
}

fn run_wizard_core<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    options: WizardRunnerOptions,
    tty_hide_secret: bool,
) -> Result<WizardOutcome, TuiError> {
    writeln!(
        writer,
        "=== {} ===",
        tr(Language::En, TextKey::WizardWelcome)
    )?;

    // Step 1: Language (RU / EN)
    let lang = prompt_language(reader, writer)?;
    writeln!(writer, "-> {}", tr(lang, TextKey::WizardWelcome))?;

    // Step 2: amadeus-home path + writable verification
    let home_path = prompt_home_path(reader, writer, lang, &options.suggested_home)?;

    // Step 3: assistant_name + generated assistant_id
    let assistant_name = prompt_assistant_name(reader, writer, lang)?;
    let mut config = AmadeusConfig::new_default(lang, assistant_name);

    // Step 4: Provider profile, API key (hidden, never echoed), endpoint & model selection
    writeln!(
        writer,
        "\n[4/6] {}:",
        tr(lang, TextKey::WizardSelectProvider)
    )?;
    write!(writer, "> ")?;
    writer.flush()?;
    let profile_raw = read_line_trimmed(reader)?.to_ascii_lowercase();
    let profile = match profile_raw.as_str() {
        "openrouter" => "openrouter",
        "custom" => "custom",
        "local" => "local",
        _ => "openrouter_free",
    };
    config.providers.active_profile = profile.to_owned();

    let mut secrets = SecretsConfig::default();

    if profile == "local" {
        writeln!(
            writer,
            "{} [Enter = {}]:",
            tr(lang, TextKey::WizardEnterLocalEndpoint),
            config.providers.local_endpoint
        )?;
        write!(writer, "> ")?;
        writer.flush()?;
        let local_ep = read_line_trimmed(reader)?;
        if !local_ep.is_empty() {
            config.providers.local_endpoint = local_ep;
        }

        writeln!(writer, "{}:", tr(lang, TextKey::WizardEnterLocalModel))?;
        write!(writer, "> ")?;
        writer.flush()?;
        let local_model = read_line_trimmed(reader)?;
        if !local_model.is_empty() {
            config.providers.local_model = local_model.clone();
            config.providers.roles.fast = local_model.clone();
            config.providers.roles.strong = local_model;
        }
    } else if profile == "custom" {
        writeln!(writer, "{}:", tr(lang, TextKey::WizardEnterCustomEndpoint))?;
        write!(writer, "> ")?;
        writer.flush()?;
        let custom_ep = read_line_trimmed(reader)?;
        config.providers.custom_endpoint = custom_ep;

        writeln!(writer, "{}", tr(lang, TextKey::WizardEnterApiKey))?;
        write!(writer, "> ")?;
        writer.flush()?;
        let api_key = if tty_hide_secret {
            read_hidden_tty(writer)?
        } else {
            read_line_trimmed(reader)?
        };
        secrets.keys = SecretKeys {
            openrouter: String::new(),
            custom_api: api_key,
        };

        let model_prompt = match lang {
            Language::Ru => "ID модели для custom endpoint: ",
            Language::En => "Model ID for custom endpoint: ",
        };
        write!(writer, "{model_prompt}")?;
        writer.flush()?;
        let chosen_model = read_line_trimmed(reader)?;
        if !chosen_model.is_empty() {
            config.providers.roles.fast = chosen_model.clone();
            config.providers.roles.strong = chosen_model;
        }
    } else {
        writeln!(writer, "{}", tr(lang, TextKey::WizardEnterApiKey))?;
        write!(writer, "> ")?;
        writer.flush()?;
        let api_key = if tty_hide_secret {
            read_hidden_tty(writer)?
        } else {
            read_line_trimmed(reader)?
        };
        secrets.keys = SecretKeys {
            openrouter: api_key,
            custom_api: String::new(),
        };

        if let Some(ep) = &options.openrouter_endpoint
            && !secrets.keys.openrouter.is_empty()
        {
            try_print_openrouter_models(writer, ep, &secrets.keys.openrouter)?;
        } else if options.openrouter_endpoint.is_none()
            && !secrets.keys.openrouter.is_empty()
            && tty_hide_secret
        {
            // Only try live OpenRouter model fetch during interactive TTY runs; non-TTY tests stay offline.
            try_print_openrouter_models(
                writer,
                DEFAULT_OPENROUTER_ENDPOINT,
                &secrets.keys.openrouter,
            )?;
        }

        let model_prompt = match lang {
            Language::Ru => "ID модели (Enter для openrouter/free): ",
            Language::En => "Model ID (Enter for openrouter/free): ",
        };
        write!(writer, "{model_prompt}")?;
        writer.flush()?;
        let chosen_model = read_line_trimmed(reader)?;
        if !chosen_model.is_empty() {
            config.providers.roles.fast = chosen_model.clone();
            config.providers.roles.strong = chosen_model;
        }
    }

    // Step 5: Palette + Token limits preset
    config.tui.palette = prompt_palette(reader, writer, lang)?;
    config.limits = LimitsConfig::for_preset(prompt_preset(reader, writer, lang)?);

    // Step 6: Summary & confirm
    let confirm_msg = match lang {
        Language::Ru => format!(
            "\n[6/6] Сохранить профиль {} ({}) в {}? [Y/n]: ",
            config.assistant_name,
            config.assistant_id,
            home_path.display()
        ),
        Language::En => format!(
            "\n[6/6] Save profile {} ({}) to {}? [Y/n]: ",
            config.assistant_name,
            config.assistant_id,
            home_path.display()
        ),
    };
    write!(writer, "{confirm_msg}")?;
    writer.flush()?;
    let confirm = read_line_trimmed(reader)?.to_ascii_lowercase();
    if matches!(confirm.as_str(), "n" | "no" | "нет") {
        return Err(TuiError::WizardCancelled);
    }

    let paths = init_profile_tree(&home_path)?;
    config.save(&paths.amadeus_toml())?;
    secrets.save(&paths.secrets_toml())?;
    save_home_path_to(&options.pointer_file, &home_path)?;

    // Ensure secret struct is kept intact without logging or echoing keys.
    let _ = &mut secrets;

    Ok(WizardOutcome {
        home_path,
        config,
        secrets,
    })
}

fn try_print_openrouter_models<W: Write>(
    writer: &mut W,
    endpoint: &str,
    api_key: &str,
) -> Result<(), TuiError> {
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        && let Ok(client) = OpenAiCompatibleClient::new()
        && let Ok(models) =
            rt.block_on(client.fetch_models(endpoint, Some(api_key), true, DEFAULT_MODELS_TIMEOUT))
        && !models.is_empty()
    {
        let preview: Vec<&str> = models.iter().take(5).map(String::as_str).collect();
        writeln!(writer, "OpenRouter models: {}", preview.join(", "))?;
    }
    Ok(())
}

fn prompt_language<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> Result<Language, TuiError> {
    writeln!(
        writer,
        "[1/6] {} [ru/en, default: ru]:",
        tr(Language::Ru, TextKey::WizardSelectLanguage)
    )?;
    write!(writer, "> ")?;
    writer.flush()?;
    let raw = read_line_trimmed(reader)?.to_ascii_lowercase();
    Ok(match raw.as_str() {
        "en" | "english" => Language::En,
        _ => Language::Ru,
    })
}

fn prompt_home_path<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    lang: Language,
    suggested: &Path,
) -> Result<PathBuf, TuiError> {
    writeln!(
        writer,
        "\n[2/6] {} [Enter = {}]:",
        tr(lang, TextKey::WizardSelectHome),
        suggested.display()
    )?;
    write!(writer, "> ")?;
    writer.flush()?;
    let raw = read_line_trimmed(reader)?;
    let chosen = if raw.is_empty() {
        suggested.to_path_buf()
    } else {
        PathBuf::from(raw)
    };
    check_home_writable(&chosen)?;
    Ok(chosen)
}

fn prompt_assistant_name<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    lang: Language,
) -> Result<String, TuiError> {
    writeln!(
        writer,
        "\n[3/6] {} [Enter = Amadeus]:",
        tr(lang, TextKey::WizardEnterName)
    )?;
    write!(writer, "> ")?;
    writer.flush()?;
    let raw = read_line_trimmed(reader)?;
    Ok(if raw.is_empty() {
        "Amadeus".to_owned()
    } else {
        raw
    })
}

fn prompt_palette<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    lang: Language,
) -> Result<TuiPalette, TuiError> {
    writeln!(
        writer,
        "\n[5/6] {} [crimson/amber/monochrome/obsidian, default: crimson]:",
        tr(lang, TextKey::WizardSelectPalette)
    )?;
    write!(writer, "> ")?;
    writer.flush()?;
    let raw = read_line_trimmed(reader)?.to_ascii_lowercase();
    Ok(match raw.as_str() {
        "amber" => TuiPalette::Amber,
        "monochrome" => TuiPalette::Monochrome,
        "obsidian" => TuiPalette::Obsidian,
        _ => TuiPalette::Crimson,
    })
}

fn prompt_preset<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    lang: Language,
) -> Result<LimitsPreset, TuiError> {
    writeln!(
        writer,
        "{} [ultra_eco/balanced/deep, default: balanced]:",
        tr(lang, TextKey::WizardSelectPreset)
    )?;
    write!(writer, "> ")?;
    writer.flush()?;
    let raw = read_line_trimmed(reader)?.to_ascii_lowercase();
    Ok(match raw.as_str() {
        "ultra_eco" | "eco" => LimitsPreset::UltraEco,
        "deep" => LimitsPreset::Deep,
        _ => LimitsPreset::Balanced,
    })
}

fn read_line_trimmed<R: BufRead>(reader: &mut R) -> Result<String, TuiError> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn read_hidden_tty<W: Write>(writer: &mut W) -> Result<String, TuiError> {
    struct RawGuard;
    impl Drop for RawGuard {
        fn drop(&mut self) {
            let _ = terminal::disable_raw_mode();
        }
    }

    terminal::enable_raw_mode()?;
    let _guard = RawGuard;
    let mut secret = String::new();
    loop {
        if let Event::Key(k) = event::read()? {
            if k.kind != KeyEventKind::Press {
                continue;
            }
            match k.code {
                KeyCode::Enter => {
                    writeln!(writer)?;
                    writer.flush()?;
                    break;
                }
                KeyCode::Backspace => {
                    secret.pop();
                }
                KeyCode::Esc => {
                    writeln!(writer)?;
                    return Err(TuiError::WizardCancelled);
                }
                KeyCode::Char(c) => {
                    secret.push(c);
                }
                _ => {}
            }
        }
    }
    Ok(secret.trim().to_owned())
}
