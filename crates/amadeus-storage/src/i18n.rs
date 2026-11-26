use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Ru,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKey {
    NoAiModelAvailable,
    WizardWelcome,
    WizardSelectLanguage,
    WizardSelectHome,
    WizardEnterName,
    WizardEnterApiKey,
    WizardSelectPalette,
    WizardSelectPreset,
    StatusOnline,
    StatusFallback,
    StatusRateLimited,
    StatusOffline,
    CmdHelpText,
    CmdClearDone,
    CmdRestarting,
    CmdQuit,
    DoctorOk,
    DoctorFail,
}

pub fn tr(lang: Language, key: TextKey) -> &'static str {
    match (lang, key) {
        (Language::Ru, TextKey::NoAiModelAvailable) => "Нет доступа к ИИ модели",
        (Language::En, TextKey::NoAiModelAvailable) => "No AI model available",

        (Language::Ru, TextKey::WizardWelcome) => "Мастер первого запуска AMADEUS",
        (Language::En, TextKey::WizardWelcome) => "AMADEUS First-Run Wizard",

        (Language::Ru, TextKey::WizardSelectLanguage) => "Выберите язык интерфейса (ru / en)",
        (Language::En, TextKey::WizardSelectLanguage) => "Select interface language (ru / en)",

        (Language::Ru, TextKey::WizardSelectHome) => {
            "Укажите путь к рабочей директории amadeus-home"
        }
        (Language::En, TextKey::WizardSelectHome) => "Enter amadeus-home workspace directory path",

        (Language::Ru, TextKey::WizardEnterName) => "Имя ассистента",
        (Language::En, TextKey::WizardEnterName) => "Assistant name",

        (Language::Ru, TextKey::WizardEnterApiKey) => "Введите API-ключ (будет скрыт)",
        (Language::En, TextKey::WizardEnterApiKey) => "Enter API key (hidden input)",

        (Language::Ru, TextKey::WizardSelectPalette) => "Цветовая палитра TUI",
        (Language::En, TextKey::WizardSelectPalette) => "TUI color palette",

        (Language::Ru, TextKey::WizardSelectPreset) => "Пресет лимитов токенов",
        (Language::En, TextKey::WizardSelectPreset) => "Token limits preset",

        (Language::Ru, TextKey::StatusOnline) => "В сети",
        (Language::En, TextKey::StatusOnline) => "Online",

        (Language::Ru, TextKey::StatusFallback) => "Резервная модель",
        (Language::En, TextKey::StatusFallback) => "Fallback",

        (Language::Ru, TextKey::StatusRateLimited) => "Лимит запросов (429)",
        (Language::En, TextKey::StatusRateLimited) => "Rate limited (429)",

        (Language::Ru, TextKey::StatusOffline) => "Оффлайн",
        (Language::En, TextKey::StatusOffline) => "Offline",

        (Language::Ru, TextKey::CmdHelpText) => {
            "Локальные команды (0 токенов): /help, /clear, /status, /model <id>, /restart, /quit"
        }
        (Language::En, TextKey::CmdHelpText) => {
            "Local commands (0 tokens): /help, /clear, /status, /model <id>, /restart, /quit"
        }

        (Language::Ru, TextKey::CmdClearDone) => "Сессия диалога очищена.",
        (Language::En, TextKey::CmdClearDone) => "Dialogue session cleared.",

        (Language::Ru, TextKey::CmdRestarting) => "Перезапуск фонового демона...",
        (Language::En, TextKey::CmdRestarting) => "Restarting background daemon...",

        (Language::Ru, TextKey::CmdQuit) => "Завершение работы AMADEUS.",
        (Language::En, TextKey::CmdQuit) => "Shutting down AMADEUS.",

        (Language::Ru, TextKey::DoctorOk) => "OK",
        (Language::En, TextKey::DoctorOk) => "OK",

        (Language::Ru, TextKey::DoctorFail) => "ОШИБКА",
        (Language::En, TextKey::DoctorFail) => "FAIL",
    }
}
