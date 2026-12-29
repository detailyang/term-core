//! Styled ratatui rendering for panes, sidebar, bars, help overlay and the
//! terminal raw-mode guard.

use crate::client::TerminalMeta;
use crate::layout::{LayoutState, Node, pane_rects};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use std::collections::HashMap;
use std::num::NonZeroU16;

pub const FOCUS_BORDER: Color = Color::Rgb(217, 119, 87);
pub const UNFOCUSED_BORDER: Color = Color::Rgb(78, 76, 72);
pub const BACKGROUND: Color = Color::Rgb(24, 26, 31);
pub const PANEL_BG: Color = Color::Rgb(31, 34, 41);
pub const TITLE_BG: Color = Color::Rgb(38, 41, 49);
pub const TERMINAL_BG: Color = Color::Rgb(20, 22, 27);
pub const TEXT: Color = Color::Rgb(230, 225, 214);
pub const MUTED: Color = Color::Rgb(148, 145, 138);
pub const ACCENT: Color = Color::Rgb(217, 119, 87);
pub const WARM: Color = Color::Rgb(224, 181, 117);
pub const GREEN: Color = Color::Rgb(139, 181, 130);

pub const KEY_HINTS: &str =
    "^B | split-v  - split-h  n tab  w ws  h/j/k/l nav  b side  k keep  x kill  d detach  ? help";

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
    let tab_height = u16::from(area.height > 0);
    let status_height = u16::from(area.height >= 2);
    let body_height = area.height.saturating_sub(tab_height + status_height);
    let body_y = area.y.saturating_add(tab_height);
    let tab_bar = Rect::new(area.x, area.y, area.width, tab_height);
    let status =
        Rect::new(area.x, area.y.saturating_add(area.height.saturating_sub(status_height)), area.width, status_height);
    let body = Rect::new(area.x, body_y, area.width, body_height);
    let sidebar_width = if show_sidebar && body_height > 0 {
        let desired = (u32::from(area.width) * 22 / 100) as u16;
        let max_by_width = area.width.saturating_sub(20);
        desired.clamp(16, 26).min(max_by_width)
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

pub fn to_ratatui_color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(n) => Color::Indexed(n),
        vt100::Color::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn cell_style(cell: &vt100::Cell) -> Style {
    let mut style = Style::default().fg(to_ratatui_color(cell.fgcolor())).bg(to_ratatui_color(cell.bgcolor()));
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

fn render_screen(frame: &mut Frame, state: &PaneState, area: Rect) {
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
            let style = cell_style(cell);
            let remaining = usize::from(cols - col);
            buf.set_stringn(area.x + col, area.y + row, symbol, remaining, style);
            let step = if cell.is_wide() { 2 } else { 1 };
            col += step.min(cols - col).max(1);
        }
    }
}

fn pane_title_line<'a>(address: &str, meta: Option<&TerminalMeta>, focused: bool) -> Line<'a> {
    let addr_style =
        Style::default().fg(if focused { ACCENT } else { MUTED }).bg(TITLE_BG).add_modifier(Modifier::BOLD);
    let mut spans = vec![Span::styled(address.to_string(), addr_style)];
    if let Some(meta) = meta {
        spans.push(Span::styled(" · ", Style::default().fg(UNFOCUSED_BORDER).bg(TITLE_BG)));
        spans.push(Span::styled(meta.display_label(), Style::default().fg(TEXT).bg(TITLE_BG)));
        if meta.jarvis_session().is_some() {
            spans.push(Span::styled(" · [jarvis]", Style::default().fg(WARM).bg(TITLE_BG)));
        }
        if meta.keep {
            spans.push(Span::styled(" · [keep]", Style::default().fg(GREEN).bg(TITLE_BG)));
        }
        if let Some(badge) = meta.status_badge() {
            let color = match badge {
                "working" => ACCENT,
                "idle" => GREEN,
                _ => WARM,
            };
            spans.push(Span::styled(
                format!(" · {badge}"),
                Style::default().fg(color).bg(TITLE_BG).add_modifier(Modifier::BOLD),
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
    output: &mut RenderOutput,
) {
    output.pane_areas.push((terminal.to_string(), pane));
    if pane.width == 0 || pane.height == 0 {
        return;
    }
    let border_style = Style::default().fg(if focused { FOCUS_BORDER } else { UNFOCUSED_BORDER }).bg(TERMINAL_BG);
    let block =
        Block::default().borders(Borders::ALL).border_style(border_style).style(Style::default().bg(TERMINAL_BG));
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
    frame.render_widget(Block::default().style(Style::default().bg(TITLE_BG)), title_area);
    let meta = model.terminals.get(terminal);
    let title = pane_title_line(terminal, meta, focused);
    frame.render_widget(Paragraph::new(title).style(Style::default().bg(TITLE_BG)), title_area);

    let content = pane_content_rect(pane);
    if content.width == 0 || content.height == 0 {
        return;
    }
    frame.render_widget(Block::default().style(Style::default().bg(TERMINAL_BG)), content);
    let Some(channel) = model.channels.get(terminal) else {
        return;
    };
    let Some(state) = model.panes.get(channel) else {
        return;
    };
    render_screen(frame, state, content);
    if focused && !model.prefix && !model.show_help {
        let screen = state.parser.screen();
        if !screen.hide_cursor() {
            let (row, col) = screen.cursor_position();
            if row < content.height && col < content.width {
                frame.set_cursor_position((content.x + col, content.y + row));
            }
        }
    }
}

fn render_tab_bar(frame: &mut Frame, model: &RenderModel<'_>, area: Rect, output: &mut RenderOutput) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(Block::default().style(Style::default().bg(PANEL_BG)), area);
    let mut spans: Vec<Span<'_>> = Vec::new();
    let mut col = 0u16;
    let push = |spans: &mut Vec<Span<'_>>, col: &mut u16, text: String, style: Style| {
        let width = text.chars().count() as u16;
        spans.push(Span::styled(text, style));
        *col = col.saturating_add(width);
    };
    if let Some(workspace) = model.layout.active_workspace() {
        let ws_style = Style::default().fg(WARM).bg(PANEL_BG).add_modifier(Modifier::BOLD);
        push(&mut spans, &mut col, format!(" {} ", workspace.name), ws_style);
        push(&mut spans, &mut col, "│ ".into(), Style::default().fg(UNFOCUSED_BORDER).bg(PANEL_BG));
        let active_tab = workspace.active_tab.min(workspace.tabs.len().saturating_sub(1));
        for (index, tab) in workspace.tabs.iter().enumerate() {
            let label = format!("[{}: {}]", index + 1, tab.title);
            let width = label.chars().count() as u16;
            if col < area.width {
                let visible = width.min(area.width - col);
                output.tab_hits.push((index, Rect::new(area.x + col, area.y, visible, 1)));
            }
            let style = if index == active_tab {
                Style::default().fg(ACCENT).bg(PANEL_BG).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(MUTED).bg(PANEL_BG)
            };
            push(&mut spans, &mut col, label, style);
            push(&mut spans, &mut col, " ".into(), Style::default().fg(MUTED).bg(PANEL_BG));
        }
    } else {
        push(
            &mut spans,
            &mut col,
            " term-ui".into(),
            Style::default().fg(ACCENT).bg(PANEL_BG).add_modifier(Modifier::BOLD),
        );
    }
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(PANEL_BG)), area);
}

struct SidebarEntry {
    workspace: usize,
    tab: Option<usize>,
    label: String,
    active: bool,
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
        });
        if workspace_active {
            for (ti, tab) in workspace.tabs.iter().enumerate() {
                entries.push(SidebarEntry {
                    workspace: wi,
                    tab: Some(ti),
                    label: tab.title.clone(),
                    active: ti == workspace.active_tab,
                });
            }
        }
    }
    entries
}

fn render_sidebar(frame: &mut Frame, model: &RenderModel<'_>, area: Rect, output: &mut RenderOutput) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(Style::default().fg(UNFOCUSED_BORDER))
        .style(Style::default().bg(PANEL_BG));
    frame.render_widget(block, area);
    let inner_width = area.width.saturating_sub(1);
    if inner_width == 0 {
        return;
    }
    let inner = Rect::new(area.x, area.y, inner_width, area.height);
    let header =
        Line::from(Span::styled(" term-ui", Style::default().fg(ACCENT).bg(PANEL_BG).add_modifier(Modifier::BOLD)));
    frame.render_widget(
        Paragraph::new(header).style(Style::default().bg(PANEL_BG)),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let bottom = inner.y.saturating_add(inner.height);
    for (y, entry) in (inner.y.saturating_add(1)..bottom).zip(sidebar_entries(model.layout)) {
        let row = Rect::new(inner.x, y, inner.width, 1);
        let style = if entry.active {
            Style::default().fg(ACCENT).bg(PANEL_BG).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(TEXT).bg(PANEL_BG)
        };
        let (marker, label) = match entry.tab {
            Some(index) => (format!("   {}. ", index + 1), entry.label),
            None => (if entry.active { " ▸ ".into() } else { "   ".into() }, entry.label),
        };
        let line = Line::from(vec![Span::styled(marker, style), Span::styled(label, style)]);
        frame.render_widget(Paragraph::new(line).style(Style::default().bg(PANEL_BG)), row);
        output.sidebar_hits.push(SidebarHit { workspace: entry.workspace, tab: entry.tab, rect: row });
    }
}

fn render_status_bar(frame: &mut Frame, model: &RenderModel<'_>, area: Rect) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(Block::default().style(Style::default().bg(PANEL_BG)), area);
    let workspace = model.layout.active_workspace().map(|w| w.name.as_str()).unwrap_or("-");
    let focused = model.layout.focused_terminal().unwrap_or("-");
    let mut spans = vec![Span::styled(
        format!(" {workspace}:{focused} "),
        Style::default().fg(TEXT).bg(PANEL_BG).add_modifier(Modifier::BOLD),
    )];
    if model.prefix {
        spans.push(Span::styled(" [PREFIX] ", Style::default().fg(BACKGROUND).bg(ACCENT).add_modifier(Modifier::BOLD)));
    }
    if let Some(status) = model.status {
        spans.push(Span::styled(format!(" {status} "), Style::default().fg(WARM).bg(PANEL_BG)));
    }
    spans.push(Span::styled(format!(" {KEY_HINTS}"), Style::default().fg(MUTED).bg(PANEL_BG)));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(PANEL_BG)), area);
}

fn render_help(frame: &mut Frame, area: Rect) {
    let width = area.width.saturating_sub(4).min(66);
    let height = area.height.saturating_sub(2).min(20);
    if width == 0 || height == 0 {
        return;
    }
    let rect = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(ACCENT))
        .style(Style::default().bg(PANEL_BG))
        .title(Span::styled(" Keybindings ", Style::default().fg(ACCENT).bg(PANEL_BG).add_modifier(Modifier::BOLD)));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let lines = vec![
        Line::from("Prefix: Ctrl-b  (press again for a literal ^B)"),
        Line::from(""),
        Line::from("  |  /  %    vertical split (left / right)"),
        Line::from("  -  /  \"    horizontal split (top / bottom)"),
        Line::from("  n  /  c    new tab"),
        Line::from("  w          new workspace"),
        Line::from("  h j k l    move focus (arrow keys work too)"),
        Line::from("  [  /  ]    previous / next workspace"),
        Line::from("  1..9       switch tab"),
        Line::from("  b          toggle sidebar"),
        Line::from("  K          toggle terminal keep"),
        Line::from("  x          kill focused terminal and close pane"),
        Line::from("  d  /  q    detach (terminals keep running)"),
        Line::from("  ?          toggle this help"),
        Line::from("  Esc        cancel prefix mode"),
        Line::from(""),
        Line::from("Normal: keys and paste go to the focused pane; click a pane/tab/workspace."),
    ];
    let paragraph = Paragraph::new(lines).style(Style::default().fg(TEXT).bg(PANEL_BG));
    frame.render_widget(paragraph, inner);
}

/// Render one UI frame, returning clickable geometry for mouse input.
pub fn render(frame: &mut Frame, model: &RenderModel<'_>) -> RenderOutput {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(BACKGROUND)), area);
    let areas = screen_areas(area, model.layout.show_sidebar);
    let mut output = RenderOutput::default();

    render_tab_bar(frame, model, areas.tab_bar, &mut output);
    if model.layout.show_sidebar {
        render_sidebar(frame, model, areas.sidebar, &mut output);
    }
    frame.render_widget(Block::default().style(Style::default().bg(BACKGROUND)), areas.panes);
    if let Some(tab) = model.layout.active_tab() {
        for (terminal, rect) in pane_rects(&tab.root, areas.panes) {
            let focused = tab.focused == terminal;
            render_pane(frame, model, &terminal, rect, focused, &mut output);
        }
    }
    render_status_bar(frame, model, areas.status);
    if model.show_help {
        render_help(frame, area);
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
        let model = RenderModel {
            layout: &fixture.layout,
            terminals: &fixture.terminals,
            channels: &fixture.channels,
            panes: &fixture.panes,
            prefix: false,
            show_help: false,
            status: Some("ready"),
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
        assert_eq!(buffer[(left.x, left.y)].fg, FOCUS_BORDER);
        assert_eq!(buffer[(right.x, right.y)].fg, UNFOCUSED_BORDER);

        let colored = buffer.content().iter().any(|cell| cell.symbol() == "H" && cell.fg == Color::Rgb(217, 119, 87));
        assert!(colored, "expected truecolor cell from vt100 in rendered buffer");
        let bold = buffer.content().iter().any(|cell| cell.modifier.contains(Modifier::BOLD) && cell.symbol() == "b");
        assert!(bold, "expected bold cell styling");
    }

    #[test]
    fn renders_cleanly_at_80x24_with_prefix_and_help_overlay() {
        let fixture = model_fixture();
        let model = RenderModel {
            layout: &fixture.layout,
            terminals: &fixture.terminals,
            channels: &fixture.channels,
            panes: &fixture.panes,
            prefix: true,
            show_help: true,
            status: Some("hint"),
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
}
