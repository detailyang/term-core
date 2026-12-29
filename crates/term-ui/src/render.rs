//! Styled ratatui rendering for panes, sidebar, bars, overlays and the
//! terminal raw-mode guard.

use crate::app::WorkspacePickerState;
use crate::client::TerminalMeta;
use crate::config::{Config, ThemePalette};
use crate::jarvis::{LockInfo, plain_holder};
use crate::layout::{Axis, LayoutState, Node, PaneDivider, pane_dividers, pane_rects, pane_rects_with_gaps};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::collections::HashMap;
use std::num::NonZeroU16;
use std::path::Path;

/// Per-terminal parser state, keyed by attach channel.
pub struct PaneState {
    pub channel: u32,
    pub parser: vt100::Parser,
    pub cols: u16,
    pub rows: u16,
    pub dirty: bool,
}

impl PaneState {
    pub fn new(channel: u32, cols: u16, rows: u16) -> PaneState {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let parser = vt100::Parser::new(
            NonZeroU16::new(rows).expect("rows is non-zero"),
            NonZeroU16::new(cols).expect("cols is non-zero"),
            10_000,
        );
        PaneState { channel, parser, cols, rows, dirty: true }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
        self.dirty = true;
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if (cols, rows) != (self.cols, self.rows) {
            self.parser.set_size(
                NonZeroU16::new(rows).expect("rows is non-zero"),
                NonZeroU16::new(cols).expect("cols is non-zero"),
            );
            self.cols = cols;
            self.rows = rows;
        }
        self.dirty = true;
    }
}

/// Read-only view of the UI state needed for one frame.
pub struct RenderModel<'a> {
    pub layout: &'a LayoutState,
    pub terminals: &'a HashMap<String, TerminalMeta>,
    pub channels: &'a HashMap<String, u32>,
    pub panes: &'a HashMap<u32, PaneState>,
    pub prefix: bool,
    pub show_help: bool,
    pub status: Option<&'a str>,
    pub notice: Option<&'a str>,
    pub jarvis_configured: bool,
    pub jarvis_connected: bool,
    pub jarvis_me: Option<&'a str>,
    pub jarvis_locks: &'a HashMap<String, LockInfo>,
    pub config: &'a Config,
    pub zoomed: bool,
    pub workspace_picker: Option<&'a WorkspacePickerState>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenAreas {
    pub tab_bar: Rect,
    pub sidebar: Rect,
    pub body: Rect,
    pub panes: Rect,
    pub status: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarHit {
    pub workspace: usize,
    pub tab: Option<usize>,
    pub rect: Rect,
}

#[derive(Clone, Debug, Default)]
pub struct RenderOutput {
    pub pane_areas: Vec<(String, Rect)>,
    pub tab_hits: Vec<(usize, Rect)>,
    pub sidebar_hits: Vec<SidebarHit>,
}

pub fn screen_areas(area: Rect, show_sidebar: bool) -> ScreenAreas {
    screen_areas_with(area, show_sidebar, &Config::default(), 2)
}

pub fn screen_areas_with(area: Rect, show_sidebar: bool, config: &Config, tab_count: usize) -> ScreenAreas {
    let hide_tab_bar = config.ui.hide_tab_bar_when_single_tab && tab_count <= 1;
    let tab_height = if area.height > 0 && !hide_tab_bar { 1 } else { 0 };
    let status_height = u16::from(area.height > tab_height);
    let body_height = area.height.saturating_sub(tab_height + status_height);
    let body_y = area.y.saturating_add(tab_height);
    let tab_bar = Rect::new(area.x, area.y, area.width, tab_height);
    let status =
        Rect::new(area.x, area.y.saturating_add(area.height.saturating_sub(status_height)), area.width, status_height);
    let body = Rect::new(area.x, body_y, area.width, body_height);
    let sidebar_width = if show_sidebar && body_height > 0 {
        let max_by_width = area.width.saturating_sub(20);
        config.ui.sidebar_width.min(max_by_width)
    } else {
        0
    };
    let sidebar = Rect::new(area.x, body_y, sidebar_width, body_height);
    let panes =
        Rect::new(area.x.saturating_add(sidebar_width), body_y, area.width.saturating_sub(sidebar_width), body_height);
    ScreenAreas { tab_bar, sidebar, body, panes, status }
}

/// The cell rectangle inside a bordered pane where terminal cells are drawn.
/// Layout: one border cell on each side plus one title-bar row at the top.
pub fn pane_content_rect(pane: Rect) -> Rect {
    let width = pane.width.saturating_sub(2);
    let height = pane.height.saturating_sub(3);
    Rect::new(pane.x.saturating_add(1), pane.y.saturating_add(2), width, height)
}

pub fn pane_content_rect_for(pane: Rect, config: &Config) -> Rect {
    if config.ui.borderless() { pane } else { pane_content_rect(pane) }
}

pub fn to_ratatui_color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(n) => Color::Indexed(n),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn cell_style(cell: &vt100::Cell, theme: &ThemePalette) -> Style {
    let fg = match cell.fgcolor() {
        vt100::Color::Default => theme.fg,
        color => to_ratatui_color(color),
    };
    let bg = match cell.bgcolor() {
        vt100::Color::Default => theme.bg,
        color => to_ratatui_color(color),
    };
    let mut style = Style::default().fg(fg).bg(bg);
    if cell.bold() {
        style = style.add_modifier(Modifier::BOLD);
    }
    if cell.dim() {
        style = style.add_modifier(Modifier::DIM);
    }
    if cell.italic() {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if cell.underline() {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    if cell.inverse() {
        style = style.add_modifier(Modifier::REVERSED);
    }
    style
}

fn render_screen(frame: &mut Frame, state: &PaneState, area: Rect, theme: &ThemePalette) {
    let screen = state.parser.screen();
    let (screen_rows, screen_cols) = screen.size();
    let rows = area.height.min(screen_rows.get());
    let cols = area.width.min(screen_cols.get());
    let buf = frame.buffer_mut();
    for row in 0..rows {
        let mut col = 0;
        while col < cols {
            let Some(cell) = screen.cell(row, col) else {
                break;
            };
            if cell.is_wide_continuation() {
                col += 1;
                continue;
            }
            let contents = cell.contents();
            let symbol = if contents.is_empty() { " " } else { contents };
            let style = cell_style(cell, theme);
            let remaining = usize::from(cols - col);
            buf.set_stringn(area.x + col, area.y + row, symbol, remaining, style);
            let step = if cell.is_wide() { 2 } else { 1 };
            col += step.min(cols - col).max(1);
        }
    }
}

fn jarvis_session_label(meta: Option<&TerminalMeta>) -> Option<&str> {
    meta.and_then(|meta| meta.labels.get("jarvis_session")).map(String::as_str).filter(|session| !session.is_empty())
}

fn jarvis_pill(meta: Option<&TerminalMeta>, model: &RenderModel<'_>) -> Option<(String, Color)> {
    let theme = &model.config.theme;
    let session = jarvis_session_label(meta)?;
    if !model.jarvis_configured {
        return Some(("[jarvis]".to_string(), theme.amber));
    }
    if !model.jarvis_connected {
        return Some(("[jarvis:offline]".to_string(), theme.muted));
    }
    let Some(lock) = model.jarvis_locks.get(session) else {
        return Some(("[jarvis]".to_string(), theme.amber));
    };
    let (label, color) = match lock.state.as_str() {
        "HUMAN_LOCKED" => {
            if model.jarvis_me.is_none_or(|me| me == lock.holder) {
                ("[yours]".to_string(), theme.accent)
            } else {
                (format!("[locked:{}]", plain_holder(&lock.holder)), theme.teal)
            }
        }
        "WAITING_HUMAN" => ("[needs you]".to_string(), theme.amber),
        "ASSISTANT_DRIVEN" => ("[ai]".to_string(), theme.green),
        "RE_OBSERVING" => ("[handing back]".to_string(), theme.muted),
        _ => ("[jarvis]".to_string(), theme.amber),
    };
    Some((label, color))
}

fn pane_title_line<'a>(
    address: &str,
    meta: Option<&TerminalMeta>,
    focused: bool,
    jarvis: Option<(String, Color)>,
    theme: &ThemePalette,
) -> Line<'a> {
    let addr_style = Style::default()
        .fg(if focused { theme.accent } else { theme.muted })
        .bg(theme.bar_bg)
        .add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled(address.to_string(), addr_style)];
    if let Some(meta) = meta {
        spans.push(Span::styled(" · ", Style::default().fg(theme.border).bg(theme.bar_bg)));
        spans.push(Span::styled(meta.display_label(), Style::default().fg(theme.fg).bg(theme.bar_bg)));
        if let Some((label, color)) = jarvis {
            spans.push(Span::styled(format!(" · {label}"), Style::default().fg(color).bg(theme.bar_bg)));
        }
        if meta.keep {
            spans.push(Span::styled(" · [keep]", Style::default().fg(theme.green).bg(theme.bar_bg)));
        }
        if let Some(badge) = meta.status_badge() {
            let color = match badge {
                "working" => theme.accent,
                "idle" => theme.green,
                _ => theme.amber,
            };
            spans.push(Span::styled(
                format!(" · {badge}"),
                Style::default().fg(color).bg(theme.bar_bg).add_modifier(Modifier::BOLD),
            ));
        }
    }
    Line::from(spans)
}

fn render_pane(
    frame: &mut Frame,
    model: &RenderModel<'_>,
    terminal: &str,
    pane: Rect,
    focused: bool,
    borderless: bool,
    output: &mut RenderOutput,
) {
    output.pane_areas.push((terminal.to_string(), pane));
    if pane.width == 0 || pane.height == 0 {
        return;
    }
    let theme = &model.config.theme;
    if borderless {
        frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), pane);
        let Some(channel) = model.channels.get(terminal) else {
            return;
        };
        let Some(state) = model.panes.get(channel) else {
            return;
        };
        render_screen(frame, state, pane, theme);
        if focused && !model.prefix && !model.show_help && model.workspace_picker.is_none() {
            let screen = state.parser.screen();
            if !screen.hide_cursor() {
                let (row, col) = screen.cursor_position();
                if row < pane.height && col < pane.width {
                    frame.set_cursor_position((pane.x + col, pane.y + row));
                }
            }
        }
        return;
    }
    let border_color = if focused { theme.accent } else { theme.border };
    let border_style = Style::default().fg(border_color).bg(theme.bg);
    let block = Block::default().borders(Borders::ALL).border_style(border_style).style(Style::default().bg(theme.bg));
    frame.render_widget(block, pane);
    if pane.width < 3 || pane.height < 3 {
        return;
    }
    let inner = Rect::new(
        pane.x.saturating_add(1),
        pane.y.saturating_add(1),
        pane.width.saturating_sub(2),
        pane.height.saturating_sub(2),
    );
    let title_area = Rect::new(inner.x, inner.y, inner.width, 1);
    frame.render_widget(Block::default().style(Style::default().bg(theme.bar_bg)), title_area);
    let meta = model.terminals.get(terminal);
    let pill = jarvis_pill(meta, model);
    let title = pane_title_line(terminal, meta, focused, pill, theme);
    frame.render_widget(Paragraph::new(title).style(Style::default().bg(theme.bar_bg)), title_area);

    let content = pane_content_rect(pane);
    if content.width == 0 || content.height == 0 {
        return;
    }
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), content);
    let Some(channel) = model.channels.get(terminal) else {
        return;
    };
    let Some(state) = model.panes.get(channel) else {
        return;
    };
    render_screen(frame, state, content, theme);
    if focused && !model.prefix && !model.show_help && model.workspace_picker.is_none() {
        let screen = state.parser.screen();
        if !screen.hide_cursor() {
            let (row, col) = screen.cursor_position();
            if row < content.height && col < content.width {
                frame.set_cursor_position((content.x + col, content.y + row));
            }
        }
    }
}

fn render_dividers(frame: &mut Frame, dividers: &[PaneDivider], theme: &ThemePalette) {
    let buf = frame.buffer_mut();
    for divider in dividers {
        if divider.rect.width == 0 || divider.rect.height == 0 {
            continue;
        }
        let color = if divider.active { theme.accent } else { theme.border };
        let style = Style::default().fg(color).bg(theme.bg);
        match divider.axis {
            Axis::Vertical => {
                for y in divider.rect.y..divider.rect.y.saturating_add(divider.rect.height) {
                    buf.set_stringn(divider.rect.x, y, "│", 1, style);
                }
            }
            Axis::Horizontal => {
                let line = "─".repeat(usize::from(divider.rect.width));
                buf.set_stringn(divider.rect.x, divider.rect.y, line, usize::from(divider.rect.width), style);
            }
        }
    }
}

fn render_tab_bar(frame: &mut Frame, model: &RenderModel<'_>, area: Rect, output: &mut RenderOutput) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &model.config.theme;
    frame.render_widget(Block::default().style(Style::default().bg(theme.bar_bg)), area);
    let mut spans: Vec<Span<'_>> = Vec::new();
    let mut col = 0u16;
    let push = |spans: &mut Vec<Span<'_>>, col: &mut u16, text: String, style: Style| {
        let width = text.chars().count() as u16;
        spans.push(Span::styled(text, style));
        *col = col.saturating_add(width);
    };
    if let Some(workspace) = model.layout.active_workspace() {
        let ws_style = Style::default().fg(theme.accent).bg(theme.bar_bg).add_modifier(Modifier::BOLD);
        push(&mut spans, &mut col, format!(" {} ", workspace.name), ws_style);
        push(&mut spans, &mut col, "│ ".into(), Style::default().fg(theme.border).bg(theme.bar_bg));
        let active_tab = workspace.active_tab.min(workspace.tabs.len().saturating_sub(1));
        for (index, tab) in workspace.tabs.iter().enumerate() {
            let label = format!("[{}: {}]", index + 1, tab.title);
            let width = label.chars().count() as u16;
            if col < area.width {
                let visible = width.min(area.width - col);
                output.tab_hits.push((index, Rect::new(area.x + col, area.y, visible, 1)));
            }
            let style = if index == active_tab {
                Style::default().fg(theme.accent).bg(theme.bar_bg).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.muted).bg(theme.bar_bg)
            };
            push(&mut spans, &mut col, label, style);
            push(&mut spans, &mut col, " ".into(), Style::default().fg(theme.muted).bg(theme.bar_bg));
        }
    } else {
        push(
            &mut spans,
            &mut col,
            " term".into(),
            Style::default().fg(theme.accent).bg(theme.bar_bg).add_modifier(Modifier::BOLD),
        );
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bar_bg)), area);
}

struct SidebarEntry {
    workspace: usize,
    tab: Option<usize>,
    label: String,
    active: bool,
    terminal: Option<String>,
}

fn sidebar_entries(layout: &LayoutState) -> Vec<SidebarEntry> {
    let mut entries = Vec::new();
    for (wi, workspace) in layout.workspaces.iter().enumerate() {
        let workspace_active = wi == layout.active_workspace;
        entries.push(SidebarEntry {
            workspace: wi,
            tab: None,
            label: workspace.name.clone(),
            active: workspace_active,
            terminal: None,
        });
        if workspace_active {
            for (ti, tab) in workspace.tabs.iter().enumerate() {
                entries.push(SidebarEntry {
                    workspace: wi,
                    tab: Some(ti),
                    label: tab.title.clone(),
                    active: ti == workspace.active_tab,
                    terminal: Some(tab.focused.clone()),
                });
            }
        }
    }
    entries
}

fn status_indicator(meta: Option<&TerminalMeta>, model: &RenderModel<'_>) -> (&'static str, Color) {
    let theme = &model.config.theme;
    let symbols = model.config.ui.symbols();
    let state = meta.map(|meta| meta.state.as_str()).unwrap_or("live");
    let live = state.is_empty() || state == "live";
    if !live {
        return (if symbols { "✕" } else { "●" }, theme.red);
    }
    match meta.and_then(|meta| meta.status.as_deref()) {
        Some("working") => (if symbols { "▶" } else { "●" }, theme.accent),
        Some("idle" | "done") => (if symbols { "✓" } else { "●" }, theme.green),
        Some("blocked" | "waiting") => (if symbols { "!" } else { "●" }, theme.amber),
        Some("error") => (if symbols { "!" } else { "●" }, theme.red),
        _ => (if symbols { "·" } else { "●" }, theme.muted),
    }
}

fn agent_for_meta<'a>(meta: Option<&TerminalMeta>, config: &'a Config) -> Option<(&'a str, Color)> {
    let meta = meta?;
    let mut candidates: Vec<&str> = Vec::new();
    for key in ["agent", "agent_name", "program"] {
        if let Some(value) = meta.labels.get(key) {
            candidates.push(value);
        }
    }
    if let Some(name) = meta.name.as_deref() {
        candidates.push(name);
    }
    if !meta.title.is_empty() {
        candidates.push(meta.title.as_str());
    }
    for arg in &meta.argv {
        if let Some(base) = Path::new(arg).file_name().and_then(|name| name.to_str()) {
            candidates.push(base);
        }
    }
    for (agent, color) in &config.agent_colors {
        let agent_lower = agent.to_ascii_lowercase();
        for candidate in &candidates {
            let lower = candidate.to_ascii_lowercase();
            if lower == agent_lower
                || lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|token| token == agent_lower)
            {
                return Some((agent.as_str(), *color));
            }
        }
    }
    None
}

fn agent_color_for_meta(meta: Option<&TerminalMeta>, config: &Config) -> Option<Color> {
    if let Some((_, color)) = agent_for_meta(meta, config) {
        return Some(color);
    }
    let meta = meta?;
    let explicit_agent = meta.labels.get("agent").or_else(|| meta.labels.get("agent_name")).is_some();
    explicit_agent.then_some(config.default_agent_color).flatten()
}

fn render_sidebar(frame: &mut Frame, model: &RenderModel<'_>, area: Rect, output: &mut RenderOutput) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &model.config.theme;
    let borderless = model.config.ui.borderless();
    if borderless {
        frame.render_widget(Block::default().style(Style::default().bg(theme.sidebar_bg)), area);
    } else {
        let block = Block::default()
            .borders(Borders::RIGHT)
            .border_style(Style::default().fg(theme.border))
            .style(Style::default().bg(theme.sidebar_bg));
        frame.render_widget(block, area);
    }
    let inner_width = if borderless { area.width } else { area.width.saturating_sub(1) };
    if inner_width == 0 {
        return;
    }
    let inner = Rect::new(area.x, area.y, inner_width, area.height);
    let header = Line::from(Span::styled(
        " term",
        Style::default().fg(theme.accent).bg(theme.sidebar_bg).add_modifier(Modifier::BOLD),
    ));
    frame.render_widget(
        Paragraph::new(header).style(Style::default().bg(theme.sidebar_bg)),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let bottom = inner.y.saturating_add(inner.height);
    for (y, entry) in (inner.y.saturating_add(1)..bottom).zip(sidebar_entries(model.layout)) {
        let row = Rect::new(inner.x, y, inner.width, 1);
        let row_bg = if entry.active { theme.active_row_bg } else { theme.sidebar_bg };
        let meta = entry.terminal.as_deref().and_then(|address| model.terminals.get(address));
        let pill = jarvis_pill(meta, model);
        let pill_width = pill.as_ref().map(|(text, _)| text.chars().count() + 1).unwrap_or(0);
        let mut spans: Vec<Span<'_>> = Vec::new();
        match entry.tab {
            Some(index) => {
                let (symbol, symbol_color) = status_indicator(meta, model);
                spans.push(Span::styled(format!("   {}. ", index + 1), Style::default().fg(theme.muted).bg(row_bg)));
                spans.push(Span::styled(format!("{symbol} "), Style::default().fg(symbol_color).bg(row_bg)));
                let (label_color, bold) = match agent_color_for_meta(meta, model.config) {
                    Some(color) => (color, true),
                    None => (if entry.active { theme.accent } else { theme.fg }, entry.active),
                };
                let mut label_style = Style::default().fg(label_color).bg(row_bg);
                if bold {
                    label_style = label_style.add_modifier(Modifier::BOLD);
                }
                let mut label = entry.label.clone();
                if let Some((agent_name, _)) = agent_for_meta(meta, model.config) {
                    let lower = label.to_ascii_lowercase();
                    let agent_lower = agent_name.to_ascii_lowercase();
                    if lower != agent_lower
                        && !lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|token| token == agent_lower)
                    {
                        label = agent_name.to_string();
                    }
                }
                let max_label = usize::from(inner.width).saturating_sub(8 + pill_width);
                spans.push(Span::styled(truncate_chars(&label, max_label), label_style));
            }
            None => {
                let marker = if entry.active { " ▸ " } else { "   " };
                let style = Style::default().fg(theme.accent).bg(row_bg).add_modifier(Modifier::BOLD);
                spans.push(Span::styled(marker.to_string(), style));
                spans.push(Span::styled(entry.label.clone(), style));
            }
        }
        if let Some((text, color)) = pill {
            spans.push(Span::styled(format!(" {text}"), Style::default().fg(color).bg(row_bg)));
        }
        let line = Line::from(spans);
        frame.render_widget(Paragraph::new(line).style(Style::default().bg(row_bg)), row);
        output.sidebar_hits.push(SidebarHit { workspace: entry.workspace, tab: entry.tab, rect: row });
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn key_hints(config: &Config) -> String {
    let prefix = config.keymap.prefix_label();
    let mut hints = vec![
        prefix,
        "| split-v".to_string(),
        "minus split-h".to_string(),
        "t tab".to_string(),
        "w ws".to_string(),
        "h/j/k/l nav".to_string(),
        "z zoom".to_string(),
        "b side".to_string(),
        "x kill".to_string(),
        "d detach".to_string(),
        "r reload".to_string(),
        "? help".to_string(),
    ];
    if !config.keys.command.is_empty() {
        hints.push("o cmd".to_string());
    }
    format!(" {}", hints.join("  "))
}

fn render_status_bar(frame: &mut Frame, model: &RenderModel<'_>, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &model.config.theme;
    frame.render_widget(Block::default().style(Style::default().bg(theme.bar_bg)), area);
    let workspace = model.layout.active_workspace().map(|w| w.name.as_str()).unwrap_or("-");
    let focused = model.layout.focused_terminal().unwrap_or("-");
    let mut spans = vec![Span::styled(
        format!(" {workspace}:{focused} "),
        Style::default().fg(theme.fg).bg(theme.bar_bg).add_modifier(Modifier::BOLD),
    )];
    if model.prefix {
        spans.push(Span::styled(
            " [PREFIX] ",
            Style::default().fg(theme.bg).bg(theme.accent).add_modifier(Modifier::BOLD),
        ));
    }
    if model.zoomed {
        spans.push(Span::styled(
            " [ZOOM] ",
            Style::default().fg(theme.bg).bg(theme.purple).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(status) = model.status {
        spans.push(Span::styled(format!(" {status} "), Style::default().fg(theme.amber).bg(theme.bar_bg)));
    }
    if let Some(notice) = model.notice {
        spans.push(Span::styled(
            format!(" {notice} "),
            Style::default().fg(theme.accent).bg(theme.bar_bg).add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(key_hints(model.config), Style::default().fg(theme.muted).bg(theme.bar_bg)));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bar_bg)), area);
}

fn render_help(frame: &mut Frame, model: &RenderModel<'_>, area: Rect) {
    let width = area.width.saturating_sub(4).min(70);
    let height = area.height.saturating_sub(2).min(22);
    if width == 0 || height == 0 {
        return;
    }
    let theme = &model.config.theme;
    let rect = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .style(Style::default().bg(theme.sidebar_bg))
        .title(Span::styled(
            " Keybindings ",
            Style::default().fg(theme.accent).bg(theme.sidebar_bg).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let prefix = model.config.keymap.prefix_label();
    let lines = vec![
        Line::from(format!("Prefix: {prefix}  (press again for a literal prefix byte)")),
        Line::from(""),
        Line::from("  |  /  %    vertical split (left / right)"),
        Line::from("  minus / \"  horizontal split (top / bottom)"),
        Line::from("  t / n / c  new tab / next tab / close tab"),
        Line::from("  w          workspace picker (n new, Enter switch)"),
        Line::from("  h j k l    move focus (arrow keys work too)"),
        Line::from("  [  /  ]    previous / next workspace"),
        Line::from("  1..9       switch tab"),
        Line::from("  b          toggle sidebar"),
        Line::from("  z          zoom focused pane"),
        Line::from("  K          toggle terminal keep"),
        Line::from("  T takeover  R release   Jarvis lock control"),
        Line::from("  x          kill focused terminal and close pane"),
        Line::from("  r          reload config"),
        Line::from("  d  /  q    detach (terminals keep running)"),
        Line::from("  ?          toggle this help"),
        Line::from("  Esc        cancel prefix mode"),
        Line::from(""),
        Line::from("Normal: keys and paste go to the focused pane; click a pane/tab/workspace."),
    ];
    let paragraph = Paragraph::new(lines).style(Style::default().fg(theme.fg).bg(theme.sidebar_bg));
    frame.render_widget(paragraph, inner);
}

fn render_workspace_picker(frame: &mut Frame, model: &RenderModel<'_>, area: Rect, picker: &WorkspacePickerState) {
    let theme = &model.config.theme;
    let count = model.layout.workspaces.len();
    let width = area.width.saturating_sub(4).min(48);
    let height = area.height.saturating_sub(2).min((count as u16 + 5).max(7));
    if width == 0 || height == 0 {
        return;
    }
    let rect = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .style(Style::default().bg(theme.bar_bg))
        .title(Span::styled(
            " Workspaces ",
            Style::default().fg(theme.accent).bg(theme.bar_bg).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let mut lines: Vec<Line<'_>> = Vec::new();
    if model.layout.workspaces.is_empty() {
        lines.push(Line::from(Span::styled(" (no workspaces)", Style::default().fg(theme.muted).bg(theme.bar_bg))));
    } else {
        for (index, workspace) in model.layout.workspaces.iter().enumerate() {
            let selected = index == picker.selected.min(count.saturating_sub(1));
            let active = index == model.layout.active_workspace;
            let bg = if selected { theme.active_row_bg } else { theme.bar_bg };
            let fg = if selected { theme.accent } else { theme.fg };
            let marker = if selected { "▸ " } else { "  " };
            let active_mark = if active { " *" } else { "" };
            let mut name_style = Style::default().fg(fg).bg(bg);
            if selected {
                name_style = name_style.add_modifier(Modifier::BOLD);
            }
            let tabs = workspace.tabs.len();
            let line = Line::from(vec![
                Span::styled(format!(" {marker}{}", workspace.name), name_style),
                Span::styled(
                    format!("{active_mark}  {tabs} tab{}", if tabs == 1 { "" } else { "s" }),
                    Style::default().fg(theme.muted).bg(bg),
                ),
            ]);
            lines.push(line);
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " j/k move · Enter switch · n new · Esc close",
        Style::default().fg(theme.muted).bg(theme.bar_bg),
    )));
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.bar_bg)), inner);
}

/// Render one UI frame, returning clickable geometry for mouse input.
pub fn render(frame: &mut Frame, model: &RenderModel<'_>) -> RenderOutput {
    let area = frame.area();
    let theme = &model.config.theme;
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);
    let tab_count = model.layout.active_workspace().map(|workspace| workspace.tabs.len()).unwrap_or(0);
    let areas = screen_areas_with(area, model.layout.show_sidebar, model.config, tab_count);
    let mut output = RenderOutput::default();

    if areas.tab_bar.height > 0 {
        render_tab_bar(frame, model, areas.tab_bar, &mut output);
    }
    if model.layout.show_sidebar {
        render_sidebar(frame, model, areas.sidebar, &mut output);
    }
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), areas.panes);
    if let Some(tab) = model.layout.active_tab() {
        let borderless = model.config.ui.borderless();
        if model.zoomed {
            render_pane(frame, model, &tab.focused, areas.panes, true, borderless, &mut output);
        } else if borderless {
            let dividers = pane_dividers(&tab.root, areas.panes, &tab.focused);
            render_dividers(frame, &dividers, theme);
            for (terminal, rect) in pane_rects_with_gaps(&tab.root, areas.panes, true) {
                let focused = tab.focused == terminal;
                render_pane(frame, model, &terminal, rect, focused, true, &mut output);
            }
        } else {
            for (terminal, rect) in pane_rects(&tab.root, areas.panes) {
                let focused = tab.focused == terminal;
                render_pane(frame, model, &terminal, rect, focused, false, &mut output);
            }
        }
    }
    render_status_bar(frame, model, areas.status);
    if let Some(picker) = model.workspace_picker {
        render_workspace_picker(frame, model, area, picker);
    }
    if model.show_help {
        render_help(frame, model, area);
    }
    output
}

/// Restores the outer terminal; safe to call from a panic hook and Drop.
pub fn restore_terminal() {
    use crossterm::cursor::Show;
    use crossterm::event::{DisableBracketedPaste, DisableMouseCapture};
    use crossterm::terminal::{LeaveAlternateScreen, disable_raw_mode};
    let mut stdout = std::io::stdout();
    let _ = crossterm::execute!(
        stdout,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show,
        crossterm::style::ResetColor
    );
    let _ = disable_raw_mode();
}

/// RAII guard for raw mode, alternate screen, mouse capture and bracketed paste.
pub struct TerminalGuard;

impl TerminalGuard {
    pub fn enter() -> Result<TerminalGuard, String> {
        use crossterm::cursor::Hide;
        use crossterm::event::{EnableBracketedPaste, EnableMouseCapture};
        use crossterm::terminal::{EnterAlternateScreen, enable_raw_mode};
        enable_raw_mode().map_err(|e| format!("cannot enter raw mode: {e}"))?;
        let mut stdout = std::io::stdout();
        if let Err(error) =
            crossterm::execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste, Hide)
        {
            let _ = crossterm::terminal::disable_raw_mode();
            return Err(format!("cannot enter alternate screen: {error}"));
        }
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal();
            previous(info);
        }));
        Ok(TerminalGuard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Helper used by tests (and callers that only have a node) to measure pane areas.
pub fn node_pane_rects(node: &Node, area: Rect) -> Vec<(String, Rect)> {
    pane_rects(node, area)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::TerminalMeta;
    use crate::layout::{Axis, LayoutState, Node, Tab, Workspace};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::{BTreeMap, HashMap};

    fn buffer_text(buffer: &ratatui::buffer::Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    struct Fixture {
        layout: LayoutState,
        terminals: HashMap<String, TerminalMeta>,
        channels: HashMap<String, u32>,
        panes: HashMap<u32, PaneState>,
    }

    fn model_fixture() -> Fixture {
        let mut layout = LayoutState::default();
        let mut first = Tab::new("tab-1", "main", "t1");
        first.root = Node::split(Axis::Vertical, 50, Node::pane("t1"), Node::pane("t2"));
        first.focused = "t1".into();
        let second = Tab::new("tab-2", "logs", "t3");
        let mut workspace = Workspace::new("ws-main", "main", first);
        workspace.tabs.push(second);
        layout.workspaces.push(workspace);
        layout.workspaces.push(Workspace::new("ws-jarvis", "Jarvis", Tab::new("tab-j", "sess_demo", "t9")));
        layout.active_workspace = 0;

        let mut terminals = HashMap::new();
        terminals.insert(
            "t1".into(),
            TerminalMeta {
                address: "t1".into(),
                title: "build".into(),
                keep: true,
                status: Some("working".into()),
                state: "live".into(),
                ..Default::default()
            },
        );
        terminals.insert(
            "t2".into(),
            TerminalMeta {
                address: "t2".into(),
                title: "agent".into(),
                labels: BTreeMap::from([("jarvis_session".into(), "sess_demo".into())]),
                status: Some("idle".into()),
                state: "live".into(),
                ..Default::default()
            },
        );

        let mut channels = HashMap::new();
        channels.insert("t1".into(), 1u32);
        channels.insert("t2".into(), 2u32);
        let mut panes = HashMap::new();
        let mut first_pane = PaneState::new(1, 60, 20);
        first_pane.feed(b"\x1b[38;2;217;119;87mHELLO_PANE_ONE\x1b[0m\r\nplain line");
        first_pane.feed(b"\r\n\x1b[1;31mbold red\x1b[0m");
        panes.insert(1u32, first_pane);
        let mut second_pane = PaneState::new(2, 60, 20);
        second_pane.feed(b"\x1b[32mJARVIS_PANE_TWO\x1b[0m");
        panes.insert(2u32, second_pane);
        Fixture { layout, terminals, channels, panes }
    }

    fn draw_model(width: u16, height: u16, model: &RenderModel<'_>) -> (ratatui::buffer::Buffer, RenderOutput) {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut output = RenderOutput::default();
        terminal
            .draw(|frame| {
                output = render(frame, model);
            })
            .unwrap();
        (terminal.backend().buffer().clone(), output)
    }

    #[test]
    fn renders_split_sidebar_tabs_status_and_cell_colors_at_120x36() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::default();
        let theme = &config.theme;
        let model = RenderModel {
            layout: &fixture.layout,
            terminals: &fixture.terminals,
            channels: &fixture.channels,
            panes: &fixture.panes,
            prefix: false,
            show_help: false,
            status: Some("ready"),
            notice: None,
            jarvis_configured: false,
            jarvis_connected: false,
            jarvis_me: None,
            jarvis_locks: &locks,
            config: &config,
            zoomed: false,
            workspace_picker: None,
        };
        let (buffer, output) = draw_model(120, 36, &model);
        let text = buffer_text(&buffer);
        assert!(text.contains("main"), "{text}");
        assert!(text.contains("[1: main]"));
        assert!(text.contains("[2: logs]"));
        assert!(text.contains("Jarvis"));
        assert!(text.contains("build"));
        assert!(text.contains("[keep]"));
        assert!(text.contains("working"));
        assert!(text.contains("agent"));
        assert!(text.contains("[jarvis]"));
        assert!(text.contains("idle"));
        assert!(text.contains("HELLO_PANE_ONE"));
        assert!(text.contains("JARVIS_PANE_TWO"));
        assert!(text.contains("^B"));
        assert!(text.contains("split-v"));
        assert!(text.contains("detach"));

        assert_eq!(output.pane_areas.len(), 2);
        let left = output.pane_areas.iter().find(|(t, _)| t == "t1").unwrap().1;
        let right = output.pane_areas.iter().find(|(t, _)| t == "t2").unwrap().1;
        assert_eq!(buffer[(left.x, left.y)].fg, theme.accent);
        assert_eq!(buffer[(right.x, right.y)].fg, theme.border);

        let colored = buffer.content().iter().any(|cell| cell.symbol() == "H" && cell.fg == Color::Rgb(217, 119, 87));
        assert!(colored, "expected truecolor cell from vt100 in rendered buffer");
        let bold = buffer.content().iter().any(|cell| cell.modifier.contains(Modifier::BOLD) && cell.symbol() == "b");
        assert!(bold, "expected bold cell styling");
    }

    #[test]
    fn renders_cleanly_at_80x24_with_prefix_and_help_overlay() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::default();
        let model = RenderModel {
            layout: &fixture.layout,
            terminals: &fixture.terminals,
            channels: &fixture.channels,
            panes: &fixture.panes,
            prefix: true,
            show_help: true,
            status: Some("hint"),
            notice: None,
            jarvis_configured: false,
            jarvis_connected: false,
            jarvis_me: None,
            jarvis_locks: &locks,
            config: &config,
            zoomed: false,
            workspace_picker: None,
        };
        let (buffer, output) = draw_model(80, 24, &model);
        let text = buffer_text(&buffer);
        assert!(text.contains("Keybindings"), "{text}");
        assert!(text.contains("toggle sidebar"));
        assert!(text.contains("detach"));
        assert!(text.contains("[PREFIX]"));
        assert!(text.contains("split-v"));
        assert_eq!(output.pane_areas.len(), 2);
    }

    #[test]
    fn renders_jarvis_lock_pills_in_pane_header_and_sidebar() {
        let mut layout = LayoutState::default();
        let mut workspace = Workspace::new("ws-jarvis", "Jarvis", Tab::new("tab-a", "sess_a", "ta"));
        workspace.tabs.push(Tab::new("tab-b", "sess_b", "tb"));
        workspace.tabs.push(Tab::new("tab-c", "sess_c", "tc"));
        workspace.tabs.push(Tab::new("tab-d", "sess_d", "td"));
        layout.workspaces.push(workspace);

        let mut terminals = HashMap::new();
        for (address, session) in [("ta", "sess_a"), ("tb", "sess_b"), ("tc", "sess_c"), ("td", "sess_d")] {
            terminals.insert(
                address.to_string(),
                TerminalMeta {
                    address: address.into(),
                    title: session.into(),
                    labels: BTreeMap::from([("jarvis_session".into(), session.into())]),
                    state: "live".into(),
                    ..Default::default()
                },
            );
        }
        let locks = HashMap::from([
            ("sess_a".to_string(), LockInfo { state: "ASSISTANT_DRIVEN".into(), epoch: 1, ..Default::default() }),
            ("sess_b".to_string(), LockInfo { state: "WAITING_HUMAN".into(), epoch: 2, ..Default::default() }),
            (
                "sess_c".to_string(),
                LockInfo { state: "HUMAN_LOCKED".into(), epoch: 3, holder: "human:me".into(), ..Default::default() },
            ),
            (
                "sess_d".to_string(),
                LockInfo { state: "HUMAN_LOCKED".into(), epoch: 4, holder: "human:bob".into(), ..Default::default() },
            ),
        ]);
        let channels = HashMap::new();
        let panes = HashMap::new();
        let config = Config::default();
        for (tab_index, expected) in [(0, "[ai]"), (1, "[needs you]"), (2, "[yours]"), (3, "[locked:bob]")] {
            layout.workspaces[0].active_tab = tab_index;
            let model = RenderModel {
                layout: &layout,
                terminals: &terminals,
                channels: &channels,
                panes: &panes,
                prefix: false,
                show_help: false,
                status: None,
                notice: Some("Taking over from assistant…"),
                jarvis_configured: true,
                jarvis_connected: true,
                jarvis_me: Some("human:me"),
                jarvis_locks: &locks,
                config: &config,
                zoomed: false,
                workspace_picker: None,
            };
            let (buffer, _) = draw_model(130, 24, &model);
            let text = buffer_text(&buffer);
            assert!(text.contains(expected), "missing {expected} in\n{text}");
            assert!(
                text.matches(expected).count() >= 2,
                "expected {expected} in both sidebar and pane header:\n{text}"
            );
            assert!(text.contains("Taking over from assistant…"), "{text}");
        }
    }

    #[test]
    fn borderless_single_pane_uses_full_viewport_and_hides_single_tab_bar() {
        let config = Config::from_toml_str(
            r##"
[ui]
sidebar_width = 18
pane_borders = "off"
pane_outer_borders = false
hide_tab_bar_when_single_tab = true
status_indicators = "symbols"
[ui.sidebar.agents.rows_by_agent]
pi = [[{ token = "agent", fg = "#8839ef" }]]
"##,
        )
        .unwrap();
        let mut layout = LayoutState::default();
        layout.workspaces.push(Workspace::new("main", "main", Tab::new("t1", "pi", "t1")));
        let mut terminals = HashMap::new();
        terminals.insert(
            "t1".into(),
            TerminalMeta {
                address: "t1".into(),
                title: "pi".into(),
                status: Some("working".into()),
                state: "live".into(),
                ..Default::default()
            },
        );
        let channels = HashMap::from([("t1".to_string(), 1u32)]);
        let mut panes = HashMap::new();
        let mut pane = PaneState::new(1, 60, 20);
        pane.feed(b"HELLO");
        panes.insert(1u32, pane);
        let locks = HashMap::new();
        let model = RenderModel {
            layout: &layout,
            terminals: &terminals,
            channels: &channels,
            panes: &panes,
            prefix: false,
            show_help: false,
            status: None,
            notice: None,
            jarvis_configured: false,
            jarvis_connected: false,
            jarvis_me: None,
            jarvis_locks: &locks,
            config: &config,
            zoomed: false,
            workspace_picker: None,
        };
        let (buffer, output) = draw_model(100, 30, &model);
        let text = buffer_text(&buffer);
        assert_eq!(output.pane_areas, vec![("t1".to_string(), Rect::new(18, 0, 82, 29))]);
        assert!(!text.contains("[1:"), "single tab bar must be hidden:\n{text}");
        assert_eq!(buffer[(0, 0)].bg, config.theme.sidebar_bg);
        assert_eq!(buffer[(18, 0)].bg, config.theme.bg);
        assert_eq!(buffer[(18, 0)].fg, config.theme.fg);
        assert_eq!(buffer[(18, 0)].symbol(), "H");
        assert!(text.contains('▶'), "symbols indicator missing:\n{text}");
        let pi_cell = buffer.content().iter().find(|cell| cell.symbol() == "p").expect("pi label");
        assert_eq!(pi_cell.fg, Color::Rgb(0x88, 0x39, 0xef));
    }

    #[test]
    fn borderless_split_uses_one_cell_hairline_dividers() {
        let config = Config::from_toml_str(
            r##"
[ui]
sidebar_width = 18
pane_borders = "off"
pane_outer_borders = false
hide_tab_bar_when_single_tab = true
"##,
        )
        .unwrap();
        let mut layout = LayoutState::default();
        let mut tab = Tab::new("t1", "main", "t1");
        tab.root = Node::split(Axis::Vertical, 50, Node::pane("t1"), Node::pane("t2"));
        tab.focused = "t1".into();
        let mut workspace = Workspace::new("main", "main", tab);
        workspace.tabs.push(Tab::new("t2", "logs", "t2"));
        layout.workspaces.push(workspace);
        layout.show_sidebar = false;
        let terminals = HashMap::new();
        let channels = HashMap::new();
        let panes = HashMap::new();
        let locks = HashMap::new();
        let model = RenderModel {
            layout: &layout,
            terminals: &terminals,
            channels: &channels,
            panes: &panes,
            prefix: false,
            show_help: false,
            status: None,
            notice: None,
            jarvis_configured: false,
            jarvis_connected: false,
            jarvis_me: None,
            jarvis_locks: &locks,
            config: &config,
            zoomed: false,
            workspace_picker: None,
        };
        let (buffer, output) = draw_model(80, 24, &model);
        let left = output.pane_areas.iter().find(|(t, _)| t == "t1").unwrap().1;
        let right = output.pane_areas.iter().find(|(t, _)| t == "t2").unwrap().1;
        assert_eq!(left, Rect::new(0, 1, 39, 22));
        assert_eq!(right, Rect::new(40, 1, 40, 22));
        assert_eq!(buffer[(39, 1)].symbol(), "│");
        assert_eq!(buffer[(39, 1)].fg, config.theme.accent);
    }

    #[test]
    fn zoomed_pane_fills_area_and_picker_overlay_lists_workspaces() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::default();
        let picker = WorkspacePickerState { selected: 1 };
        let model = RenderModel {
            layout: &fixture.layout,
            terminals: &fixture.terminals,
            channels: &fixture.channels,
            panes: &fixture.panes,
            prefix: false,
            show_help: false,
            status: None,
            notice: None,
            jarvis_configured: false,
            jarvis_connected: false,
            jarvis_me: None,
            jarvis_locks: &locks,
            config: &config,
            zoomed: true,
            workspace_picker: Some(&picker),
        };
        let (buffer, output) = draw_model(100, 30, &model);
        let text = buffer_text(&buffer);
        assert_eq!(output.pane_areas.len(), 1, "zoomed view renders only focused pane");
        assert_eq!(output.pane_areas[0].0, "t1");
        assert!(text.contains("[ZOOM]"), "{text}");
        assert!(text.contains("Workspaces"), "{text}");
        assert!(text.contains("main"));
        assert!(text.contains("Jarvis"));
        assert!(text.contains("Enter switch"));
    }
}
