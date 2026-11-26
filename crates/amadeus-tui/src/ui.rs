use amadeus_ipc::ProviderHealthStatus;
use amadeus_storage::{Language, TuiPalette};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::app::{AppState, FeedEntry, FocusArea};

pub const COMPACT_HEIGHT_THRESHOLD: u16 = 35;

pub const FULL_ASCII_LOGO: [&str; 7] = [
    r"    ___    __  ___ ___    ____  ______ __  __ _____",
    r"   /   |  /  |/  //   |  / __ \/ ____// / / // ___/",
    r"  / /| | / /|_/ // /| | / / / / __/  / / / / \__ \ ",
    r" / ___ |/ /  / // ___ |/ /_/ / /___ / /_/ / ___/ / ",
    r"/_/  |_/_/  /_//_/  |_/_____/_____/ \____/ /____/  ",
    r"         :: KURISU LABS // LOCAL AI DAEMON ::       ",
    r"         ------------------------------------       ",
];

#[derive(Debug, Clone, Copy)]
pub struct PaletteColors {
    pub bg: Color,
    pub fg: Color,
    pub accent: Color,
    pub accent_bright: Color,
    pub muted: Color,
    pub warn: Color,
    pub border: Color,
}

impl PaletteColors {
    pub fn for_palette(palette: TuiPalette) -> Self {
        match palette {
            TuiPalette::Crimson => Self {
                bg: Color::Rgb(14, 8, 10),
                fg: Color::Rgb(242, 230, 232),
                accent: Color::Rgb(196, 30, 58),
                accent_bright: Color::Rgb(255, 72, 92),
                muted: Color::Rgb(150, 115, 120),
                warn: Color::Rgb(255, 178, 64),
                border: Color::Rgb(138, 24, 42),
            },
            TuiPalette::Amber => Self {
                bg: Color::Rgb(16, 12, 6),
                fg: Color::Rgb(248, 238, 218),
                accent: Color::Rgb(218, 138, 24),
                accent_bright: Color::Rgb(255, 186, 66),
                muted: Color::Rgb(156, 134, 96),
                warn: Color::Rgb(255, 102, 82),
                border: Color::Rgb(156, 98, 18),
            },
            TuiPalette::Monochrome => Self {
                bg: Color::Rgb(12, 12, 12),
                fg: Color::Rgb(236, 236, 236),
                accent: Color::Rgb(200, 200, 200),
                accent_bright: Color::Rgb(255, 255, 255),
                muted: Color::Rgb(132, 132, 132),
                warn: Color::Rgb(220, 220, 220),
                border: Color::Rgb(110, 110, 110),
            },
            TuiPalette::Obsidian => Self {
                bg: Color::Rgb(10, 12, 18),
                fg: Color::Rgb(228, 234, 246),
                accent: Color::Rgb(158, 52, 88),
                accent_bright: Color::Rgb(220, 88, 128),
                muted: Color::Rgb(116, 126, 146),
                warn: Color::Rgb(244, 178, 72),
                border: Color::Rgb(78, 86, 112),
            },
        }
    }
}

pub fn render_app(frame: &mut Frame, app: &AppState) {
    let area = frame.area();
    let colors = PaletteColors::for_palette(app.config.tui.palette);
    frame.render_widget(Block::default().style(Style::default().bg(colors.bg)), area);

    let header_height = if area.height >= COMPACT_HEIGHT_THRESHOLD {
        // ~25% of screen height, minimum 9 rows for the 7-line logo + border
        (area.height / 4).clamp(9, 12)
    } else {
        1
    };

    let input_height = (app.input.lines().count().max(1) as u16 + 2).min(6);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Min(5),
            Constraint::Length(1),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(frame, chunks[0], app, colors);
    render_feed(frame, chunks[1], app, colors);
    render_status_bar(frame, chunks[2], app, colors);
    render_input(frame, chunks[3], app, colors);
    render_footer(frame, chunks[4], app, colors);

    if app.settings.open {
        render_settings_modal(frame, area, app, colors);
    }
}

fn render_header(frame: &mut Frame, area: Rect, app: &AppState, colors: PaletteColors) {
    if area.height <= 1 {
        let tokens = format!("{}/{}", app.session_tokens_in, app.session_tokens_out);
        let text = format!(
            " AMADEUS | {} | {} | {} ",
            app.config.assistant_name, app.active_model, tokens
        );
        let bar = Paragraph::new(Line::from(Span::styled(
            text,
            Style::default()
                .fg(colors.accent_bright)
                .bg(colors.bg)
                .add_modifier(Modifier::BOLD),
        )));
        frame.render_widget(bar, area);
        return;
    }

    let mut lines: Vec<Line> = FULL_ASCII_LOGO
        .iter()
        .map(|row| {
            Line::from(Span::styled(
                *row,
                Style::default()
                    .fg(colors.accent_bright)
                    .add_modifier(Modifier::BOLD),
            ))
        })
        .collect();
    lines.push(Line::from(Span::styled(
        format!(
            "  {} ({})  |  profile: {}  |  palette: {:?}",
            app.config.assistant_name,
            app.config.assistant_id,
            app.active_provider,
            app.config.tui.palette
        ),
        Style::default().fg(colors.muted),
    )));

    let logo = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(colors.border)),
    );
    frame.render_widget(logo, area);
}

fn render_feed(frame: &mut Frame, area: Rect, app: &AppState, colors: PaletteColors) {
    let mut lines: Vec<Line> = Vec::new();
    for (idx, entry) in app.feed.iter().enumerate() {
        let is_selected = app.focus == FocusArea::Feed && app.selected_feed_idx == Some(idx);
        match entry {
            FeedEntry::User { content } => {
                lines.push(Line::from(vec![
                    Span::styled(
                        "you> ",
                        Style::default()
                            .fg(colors.muted)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(content.as_str(), Style::default().fg(colors.fg)),
                ]));
            }
            FeedEntry::Assistant {
                content,
                model,
                streaming,
            } => {
                let tag = if *streaming {
                    format!("{}* ", app.config.assistant_name)
                } else {
                    format!("{}> ", app.config.assistant_name)
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        tag,
                        Style::default()
                            .fg(colors.accent_bright)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(content.as_str(), Style::default().fg(colors.fg)),
                ]));
                if let Some(m) = model
                    && !*streaming
                {
                    lines.push(Line::from(Span::styled(
                        format!("    [{m}]"),
                        Style::default().fg(colors.muted),
                    )));
                }
            }
            FeedEntry::TechBlock {
                summary,
                detail,
                collapsed,
                ..
            } => {
                let prefix = if *collapsed { "[+]" } else { "[-]" };
                let style = if is_selected {
                    Style::default()
                        .fg(colors.bg)
                        .bg(colors.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(colors.muted)
                };
                lines.push(Line::from(Span::styled(
                    format!("{prefix} {summary}"),
                    style,
                )));
                if !*collapsed {
                    lines.push(Line::from(Span::styled(
                        format!("    {detail}"),
                        Style::default().fg(colors.muted),
                    )));
                }
            }
            FeedEntry::Error { message } => {
                lines.push(Line::from(Span::styled(
                    format!("! {message}"),
                    Style::default()
                        .fg(colors.warn)
                        .add_modifier(Modifier::BOLD),
                )));
            }
        }
    }

    if lines.is_empty() {
        let hint = match app.config.language {
            Language::Ru => "Готов к диалогу. Введите сообщение или /help.",
            Language::En => "Ready for dialogue. Type a message or /help.",
        };
        lines.push(Line::from(Span::styled(
            hint,
            Style::default().fg(colors.muted),
        )));
    }

    let inner_height = area.height.saturating_sub(2) as usize;
    let total = lines.len();
    let scroll = total.saturating_sub(inner_height) as u16;
    let border_style = if app.focus == FocusArea::Feed {
        Style::default().fg(colors.accent_bright)
    } else {
        Style::default().fg(colors.border)
    };
    let feed_title = match app.config.language {
        Language::Ru => " Диалог ",
        Language::En => " Dialogue ",
    };

    let feed_widget = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0))
        .block(
            Block::default()
                .title(feed_title)
                .borders(Borders::ALL)
                .border_style(border_style),
        );
    frame.render_widget(feed_widget, area);
}

fn render_status_bar(frame: &mut Frame, area: Rect, app: &AppState, colors: PaletteColors) {
    let badge = if app.reconnecting {
        "[RECONNECTING]"
    } else {
        match app.provider_status {
            ProviderHealthStatus::Ok => "[OK]",
            ProviderHealthStatus::RateLimited => "[429]",
            ProviderHealthStatus::Fallback => "[FALLBACK]",
            ProviderHealthStatus::Offline => "[OFFLINE]",
        }
    };
    let badge_color = match (app.reconnecting, app.provider_status) {
        (true, _) | (_, ProviderHealthStatus::RateLimited | ProviderHealthStatus::Offline) => {
            colors.warn
        }
        (_, ProviderHealthStatus::Fallback) => colors.accent_bright,
        (_, ProviderHealthStatus::Ok) => colors.accent,
    };

    let gen_flag = if app.generating { " | STREAMING" } else { "" };
    let notice = app
        .notice
        .as_deref()
        .map(|n| format!(" | {n}"))
        .unwrap_or_default();

    let line = Line::from(vec![
        Span::styled(
            format!(" {} ", badge),
            Style::default()
                .fg(colors.bg)
                .bg(badge_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                " {}:{} | req {}/{} | ses {}/{}{}{}",
                app.active_provider,
                app.active_model,
                app.last_tokens_in,
                app.last_tokens_out,
                app.session_tokens_in,
                app.session_tokens_out,
                gen_flag,
                notice
            ),
            Style::default().fg(colors.fg).bg(colors.bg),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn render_input(frame: &mut Frame, area: Rect, app: &AppState, colors: PaletteColors) {
    let border_style = if app.focus == FocusArea::Input {
        Style::default().fg(colors.accent_bright)
    } else {
        Style::default().fg(colors.border)
    };
    let title = match app.config.language {
        Language::Ru => " Ввод (Enter отправка, Shift+Enter/Ctrl+J перенос) ",
        Language::En => " Input (Enter send, Shift+Enter/Ctrl+J newline) ",
    };
    let widget = Paragraph::new(app.input.as_str())
        .style(Style::default().fg(colors.fg))
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(border_style),
        );
    frame.render_widget(widget, area);
}

fn render_footer(frame: &mut Frame, area: Rect, app: &AppState, colors: PaletteColors) {
    let help = match app.config.language {
        Language::Ru => {
            " [Tab] Фокус  [Ctrl+T] Плашки  [F2] Настройки  [Ctrl+L] Сброс  [Esc] Отмена  [Ctrl+Q] Выход"
        }
        Language::En => {
            " [Tab] Focus  [Ctrl+T] Tech blocks  [F2] Settings  [Ctrl+L] Clear  [Esc] Cancel  [Ctrl+Q] Quit"
        }
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            help,
            Style::default().fg(colors.muted),
        ))),
        area,
    );
}

fn render_settings_modal(frame: &mut Frame, area: Rect, app: &AppState, colors: PaletteColors) {
    let width = area.width.min(72);
    let height = area.height.min(16);
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    frame.render_widget(Clear, popup);

    let s = &app.settings;
    let fields = [
        format!("Language: {:?}", s.language),
        format!("Palette: {:?}", s.palette),
        format!("Limits Preset: {:?}", s.preset),
        format!("Collapse Tech Blocks: {}", s.collapse_tech_blocks),
        format!("Provider Profile: {}", s.active_profile),
        format!("Assistant Name: {}", s.assistant_name),
        format!("Fast Model: {}", s.fast_model),
        format!("Strong Model: {}", s.strong_model),
        format!("Custom Endpoint: {}", s.custom_endpoint),
        format!("Local Endpoint: {}", s.local_endpoint),
        format!("Local Model: {}", s.local_model),
    ];
    let mut lines: Vec<Line> = fields
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let marker = if i == s.selected_field { "> " } else { "  " };
            let style = if i == s.selected_field {
                Style::default()
                    .fg(colors.accent_bright)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(colors.fg)
            };
            Line::from(Span::styled(format!("{marker}{text}"), style))
        })
        .collect();
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " [Up/Down] Select  [Left/Right] Cycle  [Enter] Save  [Esc] Close",
        Style::default().fg(colors.muted),
    )));

    let modal = Paragraph::new(lines)
        .style(Style::default().bg(colors.bg).fg(colors.fg))
        .block(
            Block::default()
                .title(" Settings ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(colors.accent_bright)),
        );
    frame.render_widget(modal, popup);
}
