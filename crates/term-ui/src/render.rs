//! Styled ratatui rendering for panes, sidebar, bars, overlays and the
//! terminal raw-mode guard.

use crate::app::{ContextMenuState, RenameState, WorkspacePickerState};
use crate::bus::{LockInfo, plain_holder};
use crate::client::TerminalMeta;
use crate::config::{Config, ThemePalette};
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
    pub bus_configured: bool,
    pub bus_connected: bool,
    pub bus_me: Option<&'a str>,
    pub session_locks: &'a HashMap<String, LockInfo>,
    pub config: &'a Config,
    pub clock: &'a str,
    pub zoomed: bool,
    pub workspace_picker: Option<&'a WorkspacePickerState>,
    pub context_menu: Option<&'a ContextMenuState>,
    pub rename: Option<&'a RenameState>,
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

/// One-click sidebar affordances: the `+` on a workspace row and the
/// `+ workspace` row under the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarAction {
    NewTab(usize),
    NewWorkspace,
    ToggleSidebar,
}

#[derive(Clone, Debug, Default)]
pub struct RenderOutput {
    pub pane_areas: Vec<(String, Rect)>,
    pub tab_hits: Vec<(usize, Rect)>,
    pub sidebar_hits: Vec<SidebarHit>,
    pub sidebar_actions: Vec<(SidebarAction, Rect)>,
    pub new_tab_hit: Option<Rect>,
    pub menu_hits: Vec<(usize, Rect)>,
}

pub fn screen_areas(area: Rect, show_sidebar: bool) -> ScreenAreas {
    screen_areas_with(area, show_sidebar, &Config::default(), 2)
}

pub fn screen_areas_with(area: Rect, show_sidebar: bool, config: &Config, _tab_count: usize) -> ScreenAreas {
    let sidebar_width =
        if show_sidebar && area.height > 0 { config.ui.sidebar_width.min(area.width.saturating_sub(20)) } else { 0 };
    let sidebar = Rect::new(area.x, area.y, sidebar_width, area.height);
    let right_x = area.x.saturating_add(sidebar_width);
    let right_width = area.width.saturating_sub(sidebar_width);
    let tab_height = if area.height >= 3 {
        2
    } else if area.height >= 1 {
        1
    } else {
        0
    };
    let tab_bar = Rect::new(right_x, area.y, right_width, tab_height);
    let panes =
        Rect::new(right_x, area.y.saturating_add(tab_height), right_width, area.height.saturating_sub(tab_height));
    let body = Rect::new(area.x, area.y.saturating_add(tab_height), area.width, area.height.saturating_sub(tab_height));
    let status = Rect::default();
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

fn managed_session_label(meta: Option<&TerminalMeta>) -> Option<&str> {
    meta.and_then(|meta| {
        meta.labels
            .get("session_id")
            .filter(|session| !session.is_empty())
            .or_else(|| meta.labels.get("jarvis_session"))
    })
    .map(String::as_str)
    .filter(|session| !session.is_empty())
}

fn session_lock_pill(meta: Option<&TerminalMeta>, model: &RenderModel<'_>) -> Option<(String, Color)> {
    let theme = &model.config.theme;
    let session = managed_session_label(meta)?;
    if !model.bus_configured {
        return Some(("[managed]".to_string(), theme.amber));
    }
    if !model.bus_connected {
        return Some(("[bus:offline]".to_string(), theme.muted));
    }
    let Some(lock) = model.session_locks.get(session) else {
        return Some(("[managed]".to_string(), theme.amber));
    };
    let (label, color) = match lock.state.as_str() {
        "HUMAN_LOCKED" => {
            if model.bus_me.is_none_or(|me| me == lock.holder) {
                ("[yours]".to_string(), theme.accent)
            } else {
                (format!("[locked:{}]", plain_holder(&lock.holder)), theme.teal)
            }
        }
        "WAITING_HUMAN" => ("[needs you]".to_string(), theme.amber),
        "ASSISTANT_DRIVEN" => ("[ai]".to_string(), theme.green),
        "RE_OBSERVING" => ("[handing back]".to_string(), theme.muted),
        _ => ("[managed]".to_string(), theme.amber),
    };
    Some((label, color))
}

fn pane_title_line<'a>(
    address: &str,
    meta: Option<&TerminalMeta>,
    focused: bool,
    session_lock: Option<(String, Color)>,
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
        if let Some((label, color)) = session_lock {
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
    let pill = session_lock_pill(meta, model);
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
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);
    if area.height >= 2 {
        let line = "─".repeat(usize::from(area.width));
        let style = Style::default().fg(theme.border).bg(theme.bg);
        frame.buffer_mut().set_stringn(area.x, area.y + 1, line, usize::from(area.width), style);
    }
    let mut spans: Vec<Span<'_>> = Vec::new();
    let mut col = 0u16;
    let push = |spans: &mut Vec<Span<'_>>, col: &mut u16, text: String, style: Style| {
        let width = text.chars().count() as u16;
        spans.push(Span::styled(text, style));
        *col = col.saturating_add(width);
    };
    push(&mut spans, &mut col, " ".into(), Style::default().bg(theme.bg));
    if !model.layout.show_sidebar {
        let chip_x = col;
        if col < area.width {
            let visible = 3u16.min(area.width - col);
            output.sidebar_actions.push((SidebarAction::ToggleSidebar, Rect::new(area.x + chip_x, area.y, visible, 1)));
        }
        push(&mut spans, &mut col, "[▸]".into(), Style::default().fg(theme.muted).bg(theme.sidebar_bg));
        push(&mut spans, &mut col, " ".into(), Style::default().bg(theme.bg));
    }
    if let Some(workspace) = model.layout.active_workspace() {
        let active_tab = workspace.active_tab.min(workspace.tabs.len().saturating_sub(1));
        for (index, tab) in workspace.tabs.iter().enumerate() {
            let is_active = index == active_tab;
            let meta = model.terminals.get(&tab.focused);
            let chip_start = col;
            if is_active {
                let (_, dot_color) = tab_status_dot(meta, true, theme);
                let text_style = Style::default().fg(theme.accent).bg(theme.selection_bg).add_modifier(Modifier::BOLD);
                let prefix = format!(" [{}: {} ", index + 1, tab.title);
                let chip_width = prefix.chars().count() as u16 + 1 + 3;
                if col < area.width {
                    let visible = chip_width.min(area.width - col);
                    output.tab_hits.push((index, Rect::new(area.x + chip_start, area.y, visible, 1)));
                }
                push(&mut spans, &mut col, prefix, text_style);
                push(&mut spans, &mut col, "●".into(), Style::default().fg(dot_color).bg(theme.selection_bg));
                push(&mut spans, &mut col, " ] ".into(), text_style);
            } else {
                let text = format!(" [{}: {}] ", index + 1, tab.title);
                let chip_width = text.chars().count() as u16;
                if col < area.width {
                    let visible = chip_width.min(area.width - col);
                    output.tab_hits.push((index, Rect::new(area.x + chip_start, area.y, visible, 1)));
                }
                push(&mut spans, &mut col, text, Style::default().fg(theme.fg).bg(theme.sidebar_bg));
            }
            push(&mut spans, &mut col, " ".into(), Style::default().bg(theme.bg));
        }
    }
    let chip_start = col;
    if col < area.width {
        let visible = 7u16.min(area.width - col);
        output.new_tab_hit = Some(Rect::new(area.x + chip_start, area.y, visible, 1));
    }
    push(&mut spans, &mut col, " [ + ] ".into(), Style::default().fg(theme.muted).bg(theme.sidebar_bg));
    let row = Rect::new(area.x, area.y, area.width, 1);
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)), row);
    if !model.clock.is_empty() {
        let clock_width = model.clock.chars().count() as u16;
        if area.width.saturating_sub(col) >= clock_width.saturating_add(2) {
            let x = area.x + area.width - clock_width - 1;
            let style = Style::default().fg(theme.muted).bg(theme.bg);
            frame.buffer_mut().set_stringn(x, area.y, model.clock, usize::from(clock_width), style);
        }
    }
}

fn tab_status_dot(meta: Option<&TerminalMeta>, is_active: bool, theme: &ThemePalette) -> (&'static str, Color) {
    let state = meta.map(|meta| meta.state.as_str()).unwrap_or("live");
    let live = state.is_empty() || state == "live";
    if !live {
        return ("●", theme.red);
    }
    match meta.and_then(|meta| meta.status.as_deref()) {
        Some("error") => ("●", theme.red),
        Some("blocked" | "waiting") => ("●", theme.amber),
        Some("working" | "done") => ("●", theme.green),
        _ if is_active => ("●", theme.accent),
        _ => ("○", theme.muted),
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
    frame.render_widget(Block::default().style(Style::default().bg(theme.sidebar_bg)), area);
    let has_divider = area.width >= 2;
    let divider_x = area.x + area.width.saturating_sub(1);
    let inner_width = area.width.saturating_sub(1);
    let inner_x = area.x;
    let bottom = area.y.saturating_add(area.height);
    if has_divider {
        let collapse_y = area.y.saturating_add(area.height / 2);
        let divider_style = Style::default().fg(theme.border).bg(theme.sidebar_bg);
        let buf = frame.buffer_mut();
        for row in area.y..bottom {
            buf.set_stringn(divider_x, row, "│", 1, divider_style);
        }
        if area.height >= 3 {
            buf.set_stringn(divider_x, area.y + 1, "┼", 1, divider_style);
        }
        if collapse_y > area.y + 1 && collapse_y < bottom {
            let style = Style::default().fg(theme.muted).bg(theme.sidebar_bg);
            buf.set_stringn(divider_x, collapse_y, "◂", 1, style);
            output.sidebar_actions.push((SidebarAction::ToggleSidebar, Rect::new(divider_x, collapse_y, 1, 1)));
        }
    }
    if inner_width == 0 {
        return;
    }
    if area.height >= 1 {
        let row = Rect::new(inner_x, area.y, inner_width, 1);
        let style = Style::default().fg(theme.fg).bg(theme.sidebar_bg).add_modifier(Modifier::BOLD);
        let line = Line::from(Span::styled(truncate_chars(" term", usize::from(inner_width)), style));
        frame.render_widget(Paragraph::new(line).style(Style::default().bg(theme.sidebar_bg)), row);
    }
    if area.height >= 3 {
        let line = "─".repeat(usize::from(inner_width));
        let style = Style::default().fg(theme.border).bg(theme.sidebar_bg);
        frame.buffer_mut().set_stringn(inner_x, area.y + 1, line, usize::from(inner_width), style);
    }
    if area.height >= 3 {
        let header_y = area.y + 2;
        let wide = inner_width >= 20;
        let controls_width = if wide { 8u16 } else { 4u16 };
        let label_text = if inner_width < 16 { " WS" } else { " WORKSPACES" };
        let controls_x = inner_x + inner_width.saturating_sub(controls_width);
        let max_label = usize::from(inner_width.saturating_sub(controls_width));
        let label = truncate_chars(label_text, max_label);
        let pad = controls_x.saturating_sub(inner_x + label.chars().count() as u16);
        let label_style = Style::default().fg(theme.muted).bg(theme.sidebar_bg);
        let control_style = Style::default().fg(theme.muted).bg(theme.sidebar_bg);
        let mut spans: Vec<Span<'_>> = vec![Span::styled(label, label_style)];
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(usize::from(pad)), Style::default().bg(theme.sidebar_bg)));
        }
        if wide {
            spans.push(Span::styled("[+]", control_style));
            spans.push(Span::styled(" ", Style::default().bg(theme.sidebar_bg)));
            spans.push(Span::styled("[◂]", control_style));
            spans.push(Span::styled(" ", Style::default().bg(theme.sidebar_bg)));
            output.sidebar_actions.push((SidebarAction::NewWorkspace, Rect::new(controls_x, header_y, 3, 1)));
            output.sidebar_actions.push((SidebarAction::ToggleSidebar, Rect::new(controls_x + 4, header_y, 3, 1)));
        } else {
            spans.push(Span::styled("+", control_style));
            spans.push(Span::styled(" ", Style::default().bg(theme.sidebar_bg)));
            spans.push(Span::styled("◂", control_style));
            spans.push(Span::styled(" ", Style::default().bg(theme.sidebar_bg)));
            output.sidebar_actions.push((SidebarAction::NewWorkspace, Rect::new(controls_x, header_y, 1, 1)));
            output.sidebar_actions.push((SidebarAction::ToggleSidebar, Rect::new(controls_x + 2, header_y, 1, 1)));
        }
        let row = Rect::new(inner_x, header_y, inner_width, 1);
        frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.sidebar_bg)), row);
    }
    let mut y = area.y.saturating_add(3);
    for (wi, workspace) in model.layout.workspaces.iter().enumerate() {
        if y >= bottom {
            break;
        }
        let workspace_active = wi == model.layout.active_workspace;
        let row_bg = if workspace_active { theme.active_row_bg } else { theme.sidebar_bg };
        let style = if workspace_active {
            Style::default().fg(theme.teal).bg(row_bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.teal).bg(row_bg)
        };
        let marker = if workspace_active { " ▾ " } else { " ▸ " };
        let max_label = usize::from(inner_width).saturating_sub(marker.chars().count());
        let row = Rect::new(inner_x, y, inner_width, 1);
        let line = Line::from(vec![
            Span::styled(marker.to_string(), style),
            Span::styled(truncate_chars(&workspace.name, max_label), style),
        ]);
        frame.render_widget(Paragraph::new(line).style(Style::default().bg(row_bg)), row);
        output.sidebar_hits.push(SidebarHit { workspace: wi, tab: None, rect: row });
        y += 1;
        if !workspace_active {
            continue;
        }
        for (ti, tab) in workspace.tabs.iter().enumerate() {
            if y >= bottom {
                break;
            }
            let is_last = ti + 1 == workspace.tabs.len();
            let is_active = ti == workspace.active_tab;
            let row_bg = if is_active { theme.selection_bg } else { theme.sidebar_bg };
            let meta = model.terminals.get(&tab.focused);
            let pill = session_lock_pill(meta, model);
            let pill_width = pill.as_ref().map(|(text, _)| text.chars().count() + 1).unwrap_or(0);
            let connector = if is_last { " └─ " } else { " ├─ " };
            let (dot, dot_color) = tab_status_dot(meta, is_active, theme);
            let (label_color, bold) = match agent_color_for_meta(meta, model.config) {
                Some(color) => (color, true),
                None => (if is_active { theme.accent } else { theme.fg }, is_active),
            };
            let mut label_style = Style::default().fg(label_color).bg(row_bg);
            if bold {
                label_style = label_style.add_modifier(Modifier::BOLD);
            }
            let mut label = tab.title.clone();
            if let Some((agent_name, _)) = agent_for_meta(meta, model.config) {
                let lower = label.to_ascii_lowercase();
                let agent_lower = agent_name.to_ascii_lowercase();
                if lower != agent_lower
                    && !lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|token| token == agent_lower)
                {
                    label = agent_name.to_string();
                }
            }
            let label = format!("{}: {}", ti + 1, label);
            let used = connector.chars().count() + dot.chars().count() + 1;
            let max_label = usize::from(inner_width).saturating_sub(used + pill_width);
            let mut spans: Vec<Span<'_>> = vec![
                Span::styled(connector.to_string(), Style::default().fg(theme.border).bg(row_bg)),
                Span::styled(format!("{dot} "), Style::default().fg(dot_color).bg(row_bg)),
                Span::styled(truncate_chars(&label, max_label), label_style),
            ];
            if let Some((text, color)) = pill {
                spans.push(Span::styled(format!(" {text}"), Style::default().fg(color).bg(row_bg)));
            }
            let row = Rect::new(inner_x, y, inner_width, 1);
            frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(row_bg)), row);
            output.sidebar_hits.push(SidebarHit { workspace: wi, tab: Some(ti), rect: row });
            y += 1;
        }
    }
    if y < bottom {
        let row = Rect::new(inner_x, y, inner_width, 1);
        let style = Style::default().fg(theme.muted).bg(theme.sidebar_bg);
        let line = Line::from(Span::styled(truncate_chars(" + workspace", usize::from(inner_width)), style));
        frame.render_widget(Paragraph::new(line).style(Style::default().bg(theme.sidebar_bg)), row);
        output.sidebar_actions.push((SidebarAction::NewWorkspace, row));
    }
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Transient feedback (prefix, zoom, notice) as a pill anchored in the
/// bottom-right corner: always visible, never a permanent row.
fn render_toast(frame: &mut Frame, model: &RenderModel<'_>, area: Rect) {
    if !model.prefix && !model.zoomed && model.notice.is_none() {
        return;
    }
    if area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &model.config.theme;
    let mut spans: Vec<Span<'_>> = Vec::new();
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
    if let Some(notice) = model.notice {
        spans.push(Span::styled(
            format!(" {notice} "),
            Style::default().fg(theme.accent).bg(theme.bar_bg).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(status) = model.status {
        spans.push(Span::styled(format!(" {status} "), Style::default().fg(theme.amber).bg(theme.bar_bg)));
    }
    let width = spans.iter().map(|span| span.content.chars().count()).sum::<usize>().min(usize::from(area.width));
    let width = width as u16;
    let rect = Rect::new(area.x + area.width.saturating_sub(width), area.y + area.height.saturating_sub(1), width, 1);
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bar_bg)), rect);
}

/// Right-click menu: accent border, `theme.bg` surface and one filled row.
fn render_context_menu(
    frame: &mut Frame,
    model: &RenderModel<'_>,
    area: Rect,
    menu: &ContextMenuState,
    output: &mut RenderOutput,
) {
    if menu.items.is_empty() || area.width == 0 || area.height == 0 {
        return;
    }
    let theme = &model.config.theme;
    let label_width = menu.items.iter().map(|item| item.label.chars().count()).max().unwrap_or(0);
    let width = (label_width + 4).min(usize::from(area.width)) as u16;
    let height = (menu.items.len() + 2).min(usize::from(area.height)) as u16;
    if width < 4 || height < 3 {
        return;
    }
    let x = menu.x.min(area.x + area.width - width).max(area.x);
    let y = menu.y.min(area.y + area.height - height).max(area.y);
    let rect = Rect::new(x, y, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .style(Style::default().bg(theme.bg));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let visible = usize::from(inner.height).min(menu.items.len());
    for (index, item) in menu.items.iter().take(visible).enumerate() {
        let row = Rect::new(inner.x, inner.y + index as u16, inner.width, 1);
        let style = if index == menu.selected {
            Style::default().fg(Color::White).bg(theme.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.fg).bg(theme.bg)
        };
        let label = truncate_chars(&item.label, usize::from(inner.width).saturating_sub(1));
        let line = Line::from(Span::styled(format!(" {label}"), style));
        frame.render_widget(Paragraph::new(line).style(style), row);
        output.menu_hits.push((index, row));
    }
}

/// Compact rename prompt: `theme.bg` surface, accent border, prefilled value.
fn render_rename(frame: &mut Frame, model: &RenderModel<'_>, area: Rect, rename: &RenameState) {
    let width = area.width.saturating_sub(4).min(48);
    let height = 3u16;
    if width < 12 || area.height < height {
        return;
    }
    let theme = &model.config.theme;
    let rect = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .style(Style::default().bg(theme.bg))
        .title(Span::styled(" Rename ", Style::default().fg(theme.accent).bg(theme.bg).add_modifier(Modifier::BOLD)));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let value = tail_chars(&rename.value, usize::from(inner.width).saturating_sub(2));
    let line = Line::from(vec![
        Span::styled(format!(" {value}"), Style::default().fg(theme.fg).bg(theme.bar_bg)),
        Span::styled("▏", Style::default().fg(theme.accent).bg(theme.bar_bg)),
    ]);
    frame.render_widget(Paragraph::new(line).style(Style::default().bg(theme.bar_bg)), inner);
}

/// Last `max` chars so the caret stays visible in a long name.
fn tail_chars(text: &str, max: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(max)).collect()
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
        Line::from("  T takeover  R release   Session lock control"),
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
    render_toast(frame, model, area);
    if let Some(picker) = model.workspace_picker {
        render_workspace_picker(frame, model, area, picker);
    }
    if model.show_help {
        render_help(frame, model, area);
    }
    if let Some(menu) = model.context_menu {
        render_context_menu(frame, model, area, menu, &mut output);
    }
    if let Some(rename) = model.rename {
        render_rename(frame, model, area, rename);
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
    use crate::app::{ContextMenuAction, ContextMenuItem, RenameTarget};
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

    fn render_model<'a>(
        fixture: &'a Fixture,
        locks: &'a HashMap<String, LockInfo>,
        config: &'a Config,
        menu: Option<&'a ContextMenuState>,
        rename: Option<&'a RenameState>,
    ) -> RenderModel<'a> {
        RenderModel {
            layout: &fixture.layout,
            terminals: &fixture.terminals,
            channels: &fixture.channels,
            panes: &fixture.panes,
            prefix: false,
            show_help: false,
            status: None,
            notice: None,
            bus_configured: false,
            bus_connected: false,
            bus_me: None,
            session_locks: locks,
            config,
            clock: "12:34:56",
            zoomed: false,
            workspace_picker: None,
            context_menu: menu,
            rename,
        }
    }

    fn context_menu(x: u16, y: u16, selected: usize) -> ContextMenuState {
        ContextMenuState {
            x,
            y,
            selected,
            items: vec![
                ContextMenuItem { label: "New tab".into(), action: ContextMenuAction::NewTab(0) },
                ContextMenuItem { label: "Rename tab".into(), action: ContextMenuAction::RenameTab(0, 0) },
                ContextMenuItem { label: "Close tab".into(), action: ContextMenuAction::CloseTab(0, 0) },
            ],
        }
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
            bus_configured: false,
            bus_connected: false,
            bus_me: None,
            session_locks: &locks,
            config: &config,
            clock: "12:34:56",
            zoomed: false,
            workspace_picker: None,
            context_menu: None,
            rename: None,
        };
        let (buffer, output) = draw_model(120, 36, &model);
        let text = buffer_text(&buffer);
        assert!(text.contains("main"), "{text}");
        assert!(text.contains("[1: main ● ]"), "{text}");
        assert!(text.contains("[2: logs]"), "{text}");
        assert!(text.contains("[ + ]"), "{text}");
        assert!(text.contains("12:34:56"), "{text}");
        assert!(text.contains(" term"), "{text}");
        assert!(text.contains("WORKSPACES"), "{text}");
        assert!(text.contains("[+]"), "{text}");
        assert!(text.contains("[◂]"), "{text}");
        assert!(text.contains("▾"), "{text}");
        assert!(text.contains("├─"), "{text}");
        assert!(text.contains("└─"), "{text}");
        assert!(text.contains("○"), "{text}");
        assert!(text.contains(" + workspace"), "{text}");
        assert!(text.contains("Jarvis"));
        assert!(text.contains("build"));
        assert!(text.contains("[keep]"));
        assert!(text.contains("working"));
        assert!(text.contains("agent"));
        assert!(text.contains("[managed]"));
        assert!(text.contains("idle"));
        assert!(text.contains("HELLO_PANE_ONE"));
        assert!(text.contains("JARVIS_PANE_TWO"));

        // Full-height sidebar and right-column top bar; no permanent status line.
        let areas = screen_areas_with(Rect::new(0, 0, 120, 36), true, &config, 2);
        assert_eq!(areas.status, Rect::default());
        assert_eq!(areas.sidebar, Rect::new(0, 0, 24, 36));
        assert_eq!(areas.tab_bar, Rect::new(24, 0, 96, 2));
        assert_eq!(areas.body, Rect::new(0, 2, 120, 34));
        assert_eq!(areas.panes, Rect::new(24, 2, 96, 34));
        assert_eq!(buffer[(0, 35)].bg, theme.sidebar_bg);
        assert_eq!(buffer[(119, 35)].bg, theme.bg);
        assert_eq!(buffer[(23, 35)].symbol(), "│");
        assert_eq!(buffer[(23, 1)].symbol(), "┼");
        assert_eq!(buffer[(23, 18)].symbol(), "◂");

        assert_eq!(output.pane_areas.len(), 2);
        let left = output.pane_areas.iter().find(|(t, _)| t == "t1").unwrap().1;
        let right = output.pane_areas.iter().find(|(t, _)| t == "t2").unwrap().1;
        assert_eq!(left.y + left.height, 36, "pane reaches the bottom edge");
        assert_eq!(right.y + right.height, 36, "pane reaches the bottom edge");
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
            bus_configured: false,
            bus_connected: false,
            bus_me: None,
            session_locks: &locks,
            config: &config,
            clock: "09:08:07",
            zoomed: false,
            workspace_picker: None,
            context_menu: None,
            rename: None,
        };
        let (buffer, output) = draw_model(80, 24, &model);
        let text = buffer_text(&buffer);
        assert!(text.contains(" term"), "{text}");
        assert!(text.contains("09:08:07"), "{text}");
        assert!(text.contains("Keybindings"), "{text}");
        assert!(text.contains("toggle sidebar"));
        assert!(text.contains("detach"));
        assert!(text.contains("[PREFIX]"));
        assert!(text.contains("vertical split"));
        assert_eq!(output.pane_areas.len(), 2);
        // The prefix feedback is a pill on the last row, not a status line: the
        // sidebar still owns the left edge of that row.
        assert_eq!(buffer[(79, 23)].bg, config.theme.bar_bg, "toast pill anchored bottom-right");
        assert_eq!(buffer[(0, 23)].bg, config.theme.sidebar_bg, "sidebar reaches the last row");
    }

    #[test]
    fn renders_session_lock_pills_in_pane_header_and_sidebar() {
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
                bus_configured: true,
                bus_connected: true,
                bus_me: Some("human:me"),
                session_locks: &locks,
                config: &config,
                clock: "12:00:00",
                zoomed: false,
                workspace_picker: None,
                context_menu: None,
                rename: None,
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
    fn borderless_single_pane_uses_remaining_area_below_top_bar() {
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
            bus_configured: false,
            bus_connected: false,
            bus_me: None,
            session_locks: &locks,
            config: &config,
            clock: "12:34:56",
            zoomed: false,
            workspace_picker: None,
            context_menu: None,
            rename: None,
        };
        let (buffer, output) = draw_model(100, 30, &model);
        let text = buffer_text(&buffer);
        let theme = &config.theme;
        assert_eq!(
            output.pane_areas,
            vec![("t1".to_string(), Rect::new(18, 2, 82, 28))],
            "borderless pane fills the right column below the independent top bar"
        );
        assert!(text.contains("[1: pi ● ]"), "single-tab workspace keeps the top bar:\n{text}");
        assert!(text.contains("[ + ]"), "{text}");
        assert!(text.contains("12:34:56"), "{text}");
        assert!(text.contains(" term"), "sidebar header present:\n{text}");
        assert!(text.contains("WORKSPACES"), "{text}");
        assert!(text.contains("▾"), "{text}");
        assert!(text.contains("└─"), "{text}");
        assert!(text.contains(" + workspace"), "{text}");
        assert!(!text.contains('▶'), "new layout uses status dots:\n{text}");
        assert_eq!(buffer[(1, 0)].symbol(), "t");
        assert_eq!(buffer[(1, 0)].fg, theme.fg);
        assert!(buffer[(1, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(0, 0)].bg, theme.sidebar_bg);
        assert_eq!(buffer[(0, 1)].symbol(), "─");
        assert_eq!(buffer[(17, 1)].symbol(), "┼");
        assert_eq!(buffer[(18, 1)].symbol(), "─");
        assert_eq!(buffer[(18, 1)].bg, theme.bg);
        assert_eq!(buffer[(13, 2)].symbol(), "+");
        assert_eq!(buffer[(15, 2)].symbol(), "◂");
        assert_eq!(buffer[(0, 3)].bg, theme.active_row_bg, "active workspace row starts at row 3");
        assert_eq!(buffer[(1, 3)].symbol(), "▾");
        assert_eq!(buffer[(3, 3)].symbol(), "m");
        assert_eq!(buffer[(3, 3)].fg, theme.teal);
        assert!(buffer[(3, 3)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(0, 4)].bg, theme.selection_bg, "active tab row uses selection background");
        assert_eq!(buffer[(1, 4)].symbol(), "└");
        assert_eq!(buffer[(4, 4)].symbol(), "●");
        assert_eq!(buffer[(4, 4)].fg, theme.green);
        assert_eq!(buffer[(17, 15)].symbol(), "◂");
        assert_eq!(buffer[(17, 29)].symbol(), "│");
        assert_eq!(buffer[(18, 2)].bg, theme.bg);
        assert_eq!(buffer[(18, 2)].fg, theme.fg);
        assert_eq!(buffer[(18, 2)].symbol(), "H");
        assert_eq!(buffer[(99, 29)].bg, theme.bg);
        let pi_cell = buffer
            .content()
            .iter()
            .find(|cell| cell.symbol() == "p" && cell.fg == Color::Rgb(0x88, 0x39, 0xef))
            .expect("pi label");
        assert_eq!(pi_cell.bg, theme.selection_bg);
        assert_ne!(buffer[(3, 3)].fg, pi_cell.fg, "workspace teal differs from the per-agent active tab color");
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
            bus_configured: false,
            bus_connected: false,
            bus_me: None,
            session_locks: &locks,
            config: &config,
            clock: "12:00:00",
            zoomed: false,
            workspace_picker: None,
            context_menu: None,
            rename: None,
        };
        let (buffer, output) = draw_model(80, 24, &model);
        let text = buffer_text(&buffer);
        let left = output.pane_areas.iter().find(|(t, _)| t == "t1").unwrap().1;
        let right = output.pane_areas.iter().find(|(t, _)| t == "t2").unwrap().1;
        assert_eq!(left, Rect::new(0, 2, 39, 22));
        assert_eq!(right, Rect::new(40, 2, 40, 22));
        assert_eq!(buffer[(39, 2)].symbol(), "│");
        assert_eq!(buffer[(39, 2)].fg, config.theme.accent);
        assert_eq!(buffer[(0, 1)].symbol(), "─");
        assert_eq!(buffer[(79, 1)].symbol(), "─");
        assert!(text.contains("[▸]"), "collapsed sidebar shows reopen affordance:\n{text}");
        assert!(text.contains("[1: main ● ]"), "{text}");
        assert!(text.contains("[2: logs]"), "{text}");
        assert!(text.contains("[ + ]"), "{text}");
        assert!(
            output.sidebar_actions.contains(&(SidebarAction::ToggleSidebar, Rect::new(1, 0, 3, 1))),
            "reopen chip is clickable"
        );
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
            bus_configured: false,
            bus_connected: false,
            bus_me: None,
            session_locks: &locks,
            config: &config,
            clock: "12:00:00",
            zoomed: true,
            workspace_picker: Some(&picker),
            context_menu: None,
            rename: None,
        };
        let (buffer, output) = draw_model(100, 30, &model);
        let text = buffer_text(&buffer);
        assert_eq!(output.pane_areas.len(), 1, "zoomed view renders only focused pane");
        assert_eq!(output.pane_areas[0].0, "t1");
        assert_eq!(output.pane_areas[0].1, Rect::new(24, 2, 76, 28));
        assert!(text.contains("[ZOOM]"), "{text}");
        assert!(text.contains("Workspaces"), "{text}");
        assert!(text.contains("main"));
        assert!(text.contains("Jarvis"));
        assert!(text.contains("Enter switch"));
    }

    #[test]
    fn sidebar_renders_header_workspace_tree_and_footer_actions() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::from_toml_str("[ui]\nstatus_indicators = \"symbols\"\n").unwrap();
        let model = render_model(&fixture, &locks, &config, None, None);
        let (buffer, output) = draw_model(100, 30, &model);
        let text = buffer_text(&buffer);
        let theme = &config.theme;

        assert!(text.contains(" term"), "{text}");
        assert!(text.contains("WORKSPACES"), "{text}");
        assert!(text.contains("[+]"), "{text}");
        assert!(text.contains("[◂]"), "{text}");
        assert!(text.contains(" + workspace"), "{text}");

        // Full-height sidebar chrome: header, hairline, junction and divider.
        assert_eq!(buffer[(1, 0)].symbol(), "t");
        assert_eq!(buffer[(1, 0)].fg, theme.fg);
        assert!(buffer[(1, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(0, 0)].bg, theme.sidebar_bg);
        assert_eq!(buffer[(0, 1)].symbol(), "─");
        assert_eq!(buffer[(0, 1)].fg, theme.border);
        assert_eq!(buffer[(23, 0)].symbol(), "│");
        assert_eq!(buffer[(23, 1)].symbol(), "┼");
        assert_eq!(buffer[(23, 15)].symbol(), "◂");
        assert_eq!(buffer[(23, 15)].fg, theme.muted);
        assert_eq!(buffer[(23, 29)].symbol(), "│");
        assert_eq!(buffer[(23, 29)].bg, theme.sidebar_bg);

        // WORKSPACES header carries right-aligned [+] and [◂] controls.
        assert_eq!(buffer[(15, 2)].symbol(), "[");
        assert_eq!(buffer[(16, 2)].symbol(), "+");
        assert_eq!(buffer[(17, 2)].symbol(), "]");
        assert_eq!(buffer[(19, 2)].symbol(), "[");
        assert_eq!(buffer[(20, 2)].symbol(), "◂");
        assert_eq!(buffer[(21, 2)].symbol(), "]");
        let new_ws = output
            .sidebar_actions
            .iter()
            .find(|(action, rect)| *action == SidebarAction::NewWorkspace && rect.y == 2)
            .copied()
            .expect("header new workspace target");
        assert_eq!(new_ws, (SidebarAction::NewWorkspace, Rect::new(15, 2, 3, 1)));
        let header_collapse = output
            .sidebar_actions
            .iter()
            .find(|(action, rect)| *action == SidebarAction::ToggleSidebar && rect.y == 2)
            .copied()
            .expect("header collapse target");
        assert_eq!(header_collapse, (SidebarAction::ToggleSidebar, Rect::new(19, 2, 3, 1)));
        let divider_collapse = output
            .sidebar_actions
            .iter()
            .find(|(action, rect)| *action == SidebarAction::ToggleSidebar && rect.x == 23)
            .copied()
            .expect("divider collapse target");
        assert_eq!(divider_collapse, (SidebarAction::ToggleSidebar, Rect::new(23, 15, 1, 1)));

        // Workspace tree rows start at row 3, with tabs under the active workspace.
        assert_eq!(output.sidebar_hits.len(), 4);
        assert_eq!(output.sidebar_hits[0].rect, Rect::new(0, 3, 23, 1));
        assert_eq!(output.sidebar_hits[0].workspace, 0);
        assert_eq!(output.sidebar_hits[0].tab, None);
        assert_eq!(buffer[(1, 3)].symbol(), "▾");
        assert_eq!(buffer[(3, 3)].symbol(), "m");
        assert_eq!(buffer[(0, 3)].bg, theme.active_row_bg);
        assert_eq!(buffer[(3, 3)].fg, theme.teal);
        assert!(buffer[(3, 3)].modifier.contains(Modifier::BOLD));

        assert_eq!(output.sidebar_hits[1].rect, Rect::new(0, 4, 23, 1));
        assert_eq!(output.sidebar_hits[1].tab, Some(0));
        assert_eq!(output.sidebar_hits[2].rect, Rect::new(0, 5, 23, 1));
        assert_eq!(output.sidebar_hits[2].tab, Some(1));
        assert_eq!(output.sidebar_hits[3].rect, Rect::new(0, 6, 23, 1));
        assert_eq!(output.sidebar_hits[3].workspace, 1);

        assert_eq!(buffer[(1, 4)].symbol(), "├");
        assert_eq!(buffer[(2, 4)].symbol(), "─");
        assert_eq!(buffer[(1, 5)].symbol(), "└");
        assert_eq!(buffer[(2, 5)].symbol(), "─");
        assert_eq!(buffer[(4, 4)].symbol(), "●");
        assert_eq!(buffer[(4, 4)].fg, theme.green);
        assert_eq!(buffer[(4, 5)].symbol(), "○");
        assert_eq!(buffer[(4, 5)].fg, theme.muted);
        assert_eq!(buffer[(0, 4)].bg, theme.selection_bg);
        assert_eq!(buffer[(0, 5)].bg, theme.sidebar_bg);
        assert_eq!(buffer[(6, 4)].symbol(), "1");
        assert_eq!(buffer[(6, 4)].fg, theme.accent);
        assert!(buffer[(6, 4)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(6, 5)].symbol(), "2");
        assert_eq!(buffer[(6, 5)].fg, theme.fg);
        assert_ne!(buffer[(3, 3)].fg, buffer[(6, 4)].fg, "workspace teal differs from the active tab accent");
        assert_ne!(buffer[(3, 3)].fg, buffer[(6, 5)].fg, "workspace teal differs from inactive tab foreground");
        assert_eq!(buffer[(1, 6)].symbol(), "▸");
        assert_eq!(buffer[(3, 6)].symbol(), "J");
        assert_eq!(buffer[(3, 6)].fg, theme.teal);
        assert_eq!(buffer[(0, 6)].bg, theme.sidebar_bg);

        // `+ workspace` follows the tree without a blank row and is clickable.
        let footer = output
            .sidebar_actions
            .iter()
            .find(|(action, rect)| *action == SidebarAction::NewWorkspace && rect.y == 7)
            .copied()
            .expect("footer new workspace target");
        assert_eq!(footer, (SidebarAction::NewWorkspace, Rect::new(0, 7, 23, 1)));
        assert_eq!(buffer[(1, 7)].symbol(), "+");
        assert_eq!(buffer[(1, 7)].fg, theme.muted);
        assert_eq!(buffer[(0, 29)].bg, theme.sidebar_bg);
    }

    #[test]
    fn tab_bar_renders_pill_chips_new_tab_chip_and_right_aligned_clock() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::default();
        let theme = &config.theme;
        let model = render_model(&fixture, &locks, &config, None, None);
        let (buffer, output) = draw_model(100, 30, &model);
        let text = buffer_text(&buffer);
        let hit = output.new_tab_hit.expect("new tab button");
        assert_eq!(hit, Rect::new(52, 0, 7, 1));
        assert_eq!(hit.y, 0);
        assert_eq!(hit.height, 1);
        assert_eq!(output.tab_hits[0], (0, Rect::new(25, 0, 14, 1)));
        assert_eq!(output.tab_hits[1], (1, Rect::new(40, 0, 11, 1)));
        let last_tab = output.tab_hits.last().expect("tab hit").1;
        assert!(hit.x > last_tab.x + last_tab.width, "the button follows the last tab and its gap");
        assert_eq!(buffer[(hit.x + 3, 0)].symbol(), "+");
        assert_eq!(buffer[(hit.x + 3, 0)].fg, theme.muted);
        assert_eq!(buffer[(hit.x + 3, 0)].bg, theme.sidebar_bg);
        assert!(text.contains(" [ + ] "), "{text}");

        // Active chip uses selection background and an accent bold label.
        assert_eq!(buffer[(25, 0)].symbol(), " ");
        assert_eq!(buffer[(26, 0)].symbol(), "[");
        assert_eq!(buffer[(26, 0)].fg, theme.accent);
        assert_eq!(buffer[(26, 0)].bg, theme.selection_bg);
        assert!(buffer[(26, 0)].modifier.contains(Modifier::BOLD));
        // Inactive chip uses sidebar background and normal foreground.
        assert_eq!(buffer[(40, 0)].symbol(), " ");
        assert_eq!(buffer[(41, 0)].symbol(), "[");
        assert_eq!(buffer[(41, 0)].fg, theme.fg);
        assert_eq!(buffer[(41, 0)].bg, theme.sidebar_bg);

        // Row 1 is the full-width hairline divider; row 0 is the clean canvas.
        assert_eq!(buffer[(24, 1)].symbol(), "─");
        assert_eq!(buffer[(99, 1)].symbol(), "─");
        assert_eq!(buffer[(24, 1)].fg, theme.border);
        assert_eq!(buffer[(24, 1)].bg, theme.bg);

        // Clock is right-aligned with one trailing space.
        assert_eq!(buffer[(91, 0)].symbol(), "1");
        assert_eq!(buffer[(98, 0)].symbol(), "6");
        assert_eq!(buffer[(91, 0)].fg, theme.muted);
        assert_eq!(buffer[(91, 0)].bg, theme.bg);
        assert_eq!(buffer[(99, 0)].symbol(), " ");
        assert_eq!(buffer[(99, 0)].bg, theme.bg);
    }

    #[test]
    fn context_menu_renders_accent_border_surface_and_a_filled_selection() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::default();
        let theme = &config.theme;
        let menu = context_menu(24, 3, 1);
        let model = render_model(&fixture, &locks, &config, Some(&menu), None);
        let (buffer, output) = draw_model(80, 24, &model);
        let text = buffer_text(&buffer);
        for label in ["New tab", "Rename tab", "Close tab"] {
            assert!(text.contains(label), "missing {label} in\n{text}");
        }
        // "Rename tab" is the widest label: 10 + 1 pad + 2 border cells.
        let rect = Rect::new(24, 3, 14, 5);
        assert_eq!(output.menu_hits.len(), 3);
        assert_eq!(output.menu_hits[0].1, Rect::new(25, 4, 12, 1));
        assert_eq!(buffer[(rect.x, rect.y)].fg, theme.accent, "accent border");
        assert_eq!(buffer[(rect.x, rect.y)].bg, theme.bg);

        let plain = output.menu_hits[0].1;
        assert_eq!(buffer[(plain.x, plain.y)].bg, theme.bg, "menu interior uses theme.bg");
        assert_eq!(buffer[(plain.x + 1, plain.y)].fg, theme.fg);
        assert_eq!(buffer[(plain.x + 1, plain.y)].symbol(), "N");

        let selected = output.menu_hits[1].1;
        assert_eq!(buffer[(selected.x, selected.y)].bg, theme.accent, "selection fills the row");
        assert_eq!(buffer[(selected.x + selected.width - 1, selected.y)].bg, theme.accent);
        let label = &buffer[(selected.x + 1, selected.y)];
        assert_eq!(label.symbol(), "R");
        assert_eq!(label.fg, Color::White);
        assert!(label.modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn context_menu_is_clamped_inside_the_terminal_bounds() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::default();
        let menu = context_menu(78, 23, 0);
        let model = render_model(&fixture, &locks, &config, Some(&menu), None);
        let (buffer, output) = draw_model(80, 24, &model);
        let top = output.menu_hits[0].1;
        let bottom = output.menu_hits.last().unwrap().1;
        assert_eq!(top, Rect::new(67, 20, 12, 1), "menu shifts left and up to stay visible");
        assert_eq!(bottom, Rect::new(67, 22, 12, 1));
        assert_eq!(buffer[(66, 19)].symbol(), "┌");
        assert_eq!(buffer[(66, 19)].fg, config.theme.accent);
    }

    #[test]
    fn rename_dialog_renders_the_prefilled_value_in_an_accent_box() {
        let fixture = model_fixture();
        let locks = HashMap::new();
        let config = Config::default();
        let rename = RenameState { target: RenameTarget::Tab { workspace: 0, tab: 0 }, value: "deploy logs".into() };
        let model = render_model(&fixture, &locks, &config, None, Some(&rename));
        let (buffer, _) = draw_model(80, 24, &model);
        let text = buffer_text(&buffer);
        assert!(text.contains("Rename"), "{text}");
        assert!(text.contains("deploy logs"), "{text}");
        let rect = Rect::new((80 - 48) / 2, (24 - 3) / 2, 48, 3);
        assert_eq!(buffer[(rect.x, rect.y)].symbol(), "┌");
        assert_eq!(buffer[(rect.x, rect.y)].fg, config.theme.accent);
        assert_eq!(buffer[(rect.x, rect.y)].bg, config.theme.bg);
        assert_eq!(buffer[(rect.x + 1, rect.y + 1)].symbol(), " ");
        assert_eq!(buffer[(rect.x + 2, rect.y + 1)].symbol(), "d");
        assert_eq!(buffer[(rect.x + 2, rect.y + 1)].bg, config.theme.bar_bg);
    }
}
