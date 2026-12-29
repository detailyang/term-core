//! Integration test: parse a copy of the maintainer's real Herdr config and
//! verify theme, UI geometry, keybindings and borderless light-theme rendering.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use std::collections::{BTreeMap, HashMap};
use term_ui::client::TerminalMeta;
use term_ui::config::Config;
use term_ui::input::KeyAction;
use term_ui::layout::{LayoutState, Tab, Workspace};
use term_ui::render::{PaneState, RenderModel, RenderOutput, SidebarAction, render};

const HERDR_CONFIG: &str = r##"
onboarding = false

[remote]
manage_ssh_config = true

[theme]
name = "catppuccin-latte"

# Subtle Latte surfaces keep the borderless sidebar distinct from panes.
[theme.custom]
sidebar_bg = "#e6e9ef"
active_row_bg = "#dce0e8"
selection_bg = "#ccd0da"

[terminal]
default_shell = "fish"
shell_mode = "login"

[keys]
# Match the tmux prefix in ~/.tmux.conf.
prefix = "ctrl+a"
detach = "prefix+d"

# tmux-like pane navigation.
focus_pane_left = "prefix+h"
focus_pane_down = "prefix+j"
focus_pane_up = "prefix+k"
focus_pane_right = "prefix+l"

# tmux-like tab/window lifecycle.
# In your tmux config: prefix+t creates a window, prefix+c kills a window.
new_tab = "prefix+t"
close_tab = "prefix+c"

# tmux-like splits.
# In your tmux config: prefix+| splits left/right, prefix+- splits top/bottom.
split_vertical = "prefix+|"
split_horizontal = "prefix+minus"

# Workspace/spaces and agent navigation.
workspace_picker = ["prefix+w", "ctrl+w"]
goto = "prefix+g"
switch_workspace = ["prefix+shift+1..9", "ctrl+1..9"]
focus_agent = "prefix+alt+1..9"
previous_workspace = "prefix+shift+left"
next_workspace = "prefix+shift+right"

# Navigation keys used after entering workspace navigation mode with prefix+w.
navigate_workspace_up = "k"
navigate_workspace_down = "j"
navigate_pane_left = "h"
navigate_pane_down = "ctrl+j"
navigate_pane_up = "ctrl+k"
navigate_pane_right = "l"

# Keep common Herdr actions available without stealing your tmux-like keys.
reload_config = "prefix+r"
zoom = "prefix+z"
close_pane = "prefix+x"
resize_mode = "prefix+shift+r"
toggle_sidebar = "prefix+shift+b"

# Avoid default bindings that conflict with your tmux habits.
next_tab = "prefix+n"
previous_tab = "prefix+p"

[[keys.command]]
# Approximation of your tmux popup snippet binding: opens as a temporary Herdr pane.
key = "prefix+o"
type = "pane"
command = "$HOME/bin/snippet"

[ui]
# Narrower default while still fitting two-line agent/space rows.
sidebar_width = 18
sidebar_min_width = 14
# Keep auto-scaling from widening beyond this on long workspace names.
sidebar_max_width = 22

prompt_new_tab_name = false
# No borders, outer frame, or gaps around panes: no empty space at all.
pane_borders = "off"
pane_outer_borders = false
pane_gaps = false
agent_panel_sort = "priority"
# Reclaim the scrollbar column; wheel and keyboard scrolling still work.
pane_scrollbars = false
# Single-tab workspaces do not need a tab row.
hide_tab_bar_when_single_tab = true
# Use distinct glyphs instead of color-only dots for agent state.
status_indicators = "symbols"
# Match the blue used for workspace labels in sidebar rows.
accent = "#1e66f5"

# Keep status colors dynamic while emphasizing identity and de-emphasizing context.
[ui.sidebar.agents]
row_gap = 0
rows = [
  [
    { token = "state_icon", bold = true, dim = false },
    { token = "workspace", fg = "#1e66f5", bold = true, dim = false },
    { token = "tab", fg = "#7c7f93", bold = false, dim = true },
  ],
  [
    { token = "agent", fg = "#8839ef", bold = true, dim = false },
  ],
]

# Agent overrides replace the full layout, so keep these rows in sync with rows above.
[ui.sidebar.agents.rows_by_agent]
pi = [
  [
    { token = "state_icon", bold = true, dim = false },
    { token = "workspace", fg = "#1e66f5", bold = true, dim = false },
    { token = "tab", fg = "#7c7f93", bold = false, dim = true },
  ],
  [
    { token = "agent", fg = "#8839ef", bold = true, dim = false },
  ],
]
claude = [
  [
    { token = "state_icon", bold = true, dim = false },
    { token = "workspace", fg = "#1e66f5", bold = true, dim = false },
    { token = "tab", fg = "#7c7f93", bold = false, dim = true },
  ],
  [
    { token = "agent", fg = "#1e66f5", bold = true, dim = false },
  ],
]
codex = [
  [
    { token = "state_icon", bold = true, dim = false },
    { token = "workspace", fg = "#1e66f5", bold = true, dim = false },
    { token = "tab", fg = "#7c7f93", bold = false, dim = true },
  ],
  [
    { token = "agent", fg = "#d20f39", bold = true, dim = false },
  ],
]

[ui.sidebar.spaces]
row_gap = 0
rows = [
  [
    { token = "state_icon", bold = true, dim = false },
    { token = "workspace", fg = "#1e66f5", bold = true, dim = false },
  ],
  [
    { token = "branch", fg = "#179299", bold = false, dim = true },
    { token = "git_status", bold = false, dim = true },
  ],
]

# Visual feedback for background agents while sound stays off.
[ui.toast]
delivery = "herdr"
delay_seconds = 1

[ui.toast.herdr]
position = "bottom-right"

[ui.sound]
enabled = false

[experimental]
# Let prefix mode switch the host input source so Ctrl+A works with an IME.
switch_ascii_input_source_in_prefix = true
# Keep the macOS IME candidate window anchored in agent TUIs.
reveal_hidden_cursor_for_cjk_ime = true
cjk_ime_agents = ["pi", "claude", "codex", "agy"]
"##;

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn rgb(hex: u32) -> Color {
    Color::Rgb(((hex >> 16) & 0xff) as u8, ((hex >> 8) & 0xff) as u8, (hex & 0xff) as u8)
}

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

fn draw(width: u16, height: u16, model: &RenderModel<'_>) -> (ratatui::buffer::Buffer, RenderOutput) {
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
fn parses_real_herdr_config_and_matches_every_keybinding_and_color() {
    let config = Config::from_toml_str(HERDR_CONFIG).expect("real Herdr config parses");
    let theme = &config.theme;
    assert_eq!(theme.bg, rgb(0xeff1f5));
    assert_eq!(theme.sidebar_bg, rgb(0xe6e9ef));
    assert_eq!(theme.active_row_bg, rgb(0xdce0e8));
    assert_eq!(theme.selection_bg, rgb(0xccd0da));
    assert_eq!(theme.bar_bg, rgb(0xe6e9ef));
    assert_eq!(theme.fg, rgb(0x4c4f69));
    assert_eq!(theme.muted, rgb(0x7c7f93));
    assert_eq!(theme.border, rgb(0xbcc0cc));
    assert_eq!(theme.accent, rgb(0x1e66f5));
    assert_eq!(theme.green, rgb(0x40a02b));
    assert_eq!(theme.amber, rgb(0xdf8e1d));
    assert_eq!(theme.red, rgb(0xd20f39));
    assert_eq!(theme.purple, rgb(0x8839ef));
    assert_eq!(theme.teal, rgb(0x179299));

    assert_eq!(config.terminal.default_shell.as_deref(), Some("fish"));
    assert_eq!(config.terminal.shell_mode.as_deref(), Some("login"));
    assert_eq!(config.terminal.shell_args(), vec!["-l".to_string()]);

    assert_eq!(config.ui.sidebar_width, 18);
    assert_eq!(config.ui.pane_borders, "off");
    assert!(!config.ui.pane_outer_borders);
    assert!(!config.ui.pane_gaps);
    assert!(config.ui.hide_tab_bar_when_single_tab);
    assert_eq!(config.ui.status_indicators, "symbols");
    assert!(config.ui.borderless());
    assert!(config.ui.symbols());

    assert_eq!(config.agent_color("pi"), Some(rgb(0x8839ef)));
    assert_eq!(config.agent_color("claude"), Some(rgb(0x1e66f5)));
    assert_eq!(config.agent_color("codex"), Some(rgb(0xd20f39)));

    assert_eq!(config.keys.command.len(), 1);
    assert_eq!(config.keys.command[0].key, "prefix+o");
    assert_eq!(config.keys.command[0].r#type.as_deref(), Some("pane"));
    assert_eq!(config.keys.command[0].command, "$HOME/bin/snippet");
    if let Some(home) = std::env::var("HOME").ok().filter(|home| !home.is_empty()) {
        assert_eq!(term_ui::config::expand_command("$HOME/bin/snippet"), format!("{home}/bin/snippet"));
    }

    let keymap = &config.keymap;
    assert_eq!(keymap.prefix_label(), "^A");
    assert_eq!(keymap.prefix_byte, 0x01);
    assert!(keymap.prefix_matches(&key(KeyCode::Char('a'), KeyModifiers::CONTROL)));
    assert!(!keymap.prefix_matches(&key(KeyCode::Char('b'), KeyModifiers::CONTROL)));
    assert_eq!(keymap.navigate_workspace_up.code, KeyCode::Char('k'));
    assert_eq!(keymap.navigate_workspace_down.code, KeyCode::Char('j'));

    let prefix = |code, modifiers| keymap.action_for(&key(code, modifiers), true);
    let global = |code, modifiers| keymap.action_for(&key(code, modifiers), false);
    assert_eq!(prefix(KeyCode::Char('d'), KeyModifiers::NONE), Some(KeyAction::Detach));
    assert_eq!(prefix(KeyCode::Char('h'), KeyModifiers::NONE), Some(KeyAction::FocusLeft));
    assert_eq!(prefix(KeyCode::Char('j'), KeyModifiers::NONE), Some(KeyAction::FocusDown));
    assert_eq!(prefix(KeyCode::Char('k'), KeyModifiers::NONE), Some(KeyAction::FocusUp));
    assert_eq!(prefix(KeyCode::Char('l'), KeyModifiers::NONE), Some(KeyAction::FocusRight));
    assert_eq!(prefix(KeyCode::Char('t'), KeyModifiers::NONE), Some(KeyAction::NewTab));
    assert_eq!(prefix(KeyCode::Char('c'), KeyModifiers::NONE), Some(KeyAction::CloseTab));
    assert_eq!(prefix(KeyCode::Char('n'), KeyModifiers::NONE), Some(KeyAction::NextTab));
    assert_eq!(prefix(KeyCode::Char('p'), KeyModifiers::NONE), Some(KeyAction::PreviousTab));
    assert_eq!(prefix(KeyCode::Char('|'), KeyModifiers::SHIFT), Some(KeyAction::SplitVertical));
    assert_eq!(prefix(KeyCode::Char('-'), KeyModifiers::NONE), Some(KeyAction::SplitHorizontal));
    assert_eq!(prefix(KeyCode::Char('z'), KeyModifiers::NONE), Some(KeyAction::Zoom));
    assert_eq!(prefix(KeyCode::Char('x'), KeyModifiers::NONE), Some(KeyAction::ClosePane));
    assert_eq!(prefix(KeyCode::Char('r'), KeyModifiers::NONE), Some(KeyAction::ReloadConfig));
    assert_eq!(prefix(KeyCode::Char('B'), KeyModifiers::SHIFT), Some(KeyAction::ToggleSidebar));
    assert_eq!(prefix(KeyCode::Char('w'), KeyModifiers::NONE), Some(KeyAction::WorkspacePicker));
    assert_eq!(global(KeyCode::Char('w'), KeyModifiers::CONTROL), Some(KeyAction::WorkspacePicker));
    assert_eq!(prefix(KeyCode::Left, KeyModifiers::SHIFT), Some(KeyAction::PreviousWorkspace));
    assert_eq!(prefix(KeyCode::Right, KeyModifiers::SHIFT), Some(KeyAction::NextWorkspace));
    assert_eq!(prefix(KeyCode::Char('1'), KeyModifiers::SHIFT), Some(KeyAction::SwitchWorkspace(1)));
    assert_eq!(prefix(KeyCode::Char('9'), KeyModifiers::SHIFT), Some(KeyAction::SwitchWorkspace(9)));
    assert_eq!(prefix(KeyCode::Char('!'), KeyModifiers::SHIFT), Some(KeyAction::SwitchWorkspace(1)));
    assert_eq!(global(KeyCode::Char('1'), KeyModifiers::CONTROL), Some(KeyAction::SwitchWorkspace(1)));
    assert_eq!(global(KeyCode::Char('9'), KeyModifiers::CONTROL), Some(KeyAction::SwitchWorkspace(9)));
    assert_eq!(prefix(KeyCode::Char('o'), KeyModifiers::NONE), Some(KeyAction::Command(0)));
    assert_eq!(prefix(KeyCode::Char('T'), KeyModifiers::SHIFT), Some(KeyAction::JarvisTakeover));
    assert_eq!(prefix(KeyCode::Char('u'), KeyModifiers::NONE), Some(KeyAction::JarvisRelease));
    assert_eq!(prefix(KeyCode::Char('?'), KeyModifiers::SHIFT), Some(KeyAction::Help));
    assert_ne!(
        prefix(KeyCode::Char('R'), KeyModifiers::SHIFT),
        Some(KeyAction::JarvisRelease),
        "Herdr resize_mode prefix+shift+r must not collide with Jarvis release"
    );
}

#[test]
fn renders_real_herdr_config_as_borderless_light_theme() {
    let config = Config::from_toml_str(HERDR_CONFIG).unwrap();
    let mut layout = LayoutState::default();
    layout.workspaces.push(Workspace::new("ws-main", "main", Tab::new("tab-1", "pi", "t1")));
    let terminals = HashMap::from([(
        "t1".to_string(),
        TerminalMeta {
            address: "t1".into(),
            title: "pi".into(),
            status: Some("working".into()),
            state: "live".into(),
            labels: BTreeMap::new(),
            ..Default::default()
        },
    )]);
    let channels = HashMap::from([("t1".to_string(), 1u32)]);
    let mut panes = HashMap::new();
    let mut pane = PaneState::new(1, 60, 20);
    pane.feed(b"LATTE_TEXT");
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
        clock: "12:34:56",
        zoomed: false,
        workspace_picker: None,
        context_menu: None,
        rename: None,
    };
    let (buffer, output) = draw(100, 30, &model);
    let text = buffer_text(&buffer);
    let theme = &config.theme;
    assert_eq!(
        output.pane_areas,
        vec![("t1".to_string(), Rect::new(18, 2, 82, 28))],
        "borderless pane fills the right column below the independent top bar"
    );
    assert!(text.contains("[1: pi ● ]"), "top bar shows the active tab chip:\n{text}");
    assert!(text.contains("[ + ]"), "clickable new-tab chip missing:\n{text}");
    assert!(text.contains("12:34:56"), "right-aligned clock missing:\n{text}");
    assert!(text.contains(" term"), "sidebar header missing:\n{text}");
    assert!(text.contains("WORKSPACES"), "sidebar section header missing:\n{text}");
    assert!(text.contains("▾"), "active workspace marker missing:\n{text}");
    assert!(text.contains("└─"), "tree connector missing:\n{text}");
    assert!(text.contains(" + workspace"), "workspace footer missing:\n{text}");
    assert!(!text.contains('┌') && !text.contains('┐'), "no pane frame:\n{text}");
    assert!(!text.contains('▶'), "new layout uses status dots:\n{text}");
    assert!(text.contains('●'), "status dot missing:\n{text}");

    // Full-height sidebar chrome and tree rows.
    assert_eq!(buffer[(0, 0)].bg, theme.sidebar_bg);
    assert_eq!(buffer[(1, 0)].symbol(), "t");
    assert_eq!(buffer[(1, 0)].fg, theme.fg);
    assert!(buffer[(1, 0)].modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(0, 1)].symbol(), "─");
    assert_eq!(buffer[(0, 1)].fg, theme.border);
    assert_eq!(buffer[(17, 0)].symbol(), "│");
    assert_eq!(buffer[(17, 1)].symbol(), "┼");
    assert_eq!(buffer[(17, 15)].symbol(), "◂");
    assert_eq!(buffer[(17, 15)].fg, theme.muted);
    assert_eq!(buffer[(17, 29)].symbol(), "│");
    assert_eq!(buffer[(13, 2)].symbol(), "+");
    assert_eq!(buffer[(15, 2)].symbol(), "◂");
    assert!(
        output.sidebar_actions.contains(&(SidebarAction::NewWorkspace, Rect::new(13, 2, 1, 1))),
        "narrow header new-workspace target"
    );
    assert!(
        output.sidebar_actions.contains(&(SidebarAction::ToggleSidebar, Rect::new(15, 2, 1, 1))),
        "narrow header collapse target"
    );
    assert!(
        output.sidebar_actions.contains(&(SidebarAction::ToggleSidebar, Rect::new(17, 15, 1, 1))),
        "divider collapse target"
    );
    assert!(
        output.sidebar_actions.contains(&(SidebarAction::NewWorkspace, Rect::new(0, 5, 17, 1))),
        "footer new-workspace target"
    );
    assert_eq!(buffer[(0, 3)].bg, theme.active_row_bg);
    assert_eq!(buffer[(1, 3)].symbol(), "▾");
    assert_eq!(buffer[(3, 3)].symbol(), "m");
    let workspace_cell = buffer
        .content()
        .iter()
        .find(|cell| cell.symbol() == "m" && cell.bg == theme.active_row_bg)
        .expect("workspace label in sidebar");
    assert_eq!(workspace_cell.fg, theme.teal);
    assert!(workspace_cell.modifier.contains(Modifier::BOLD));
    assert_ne!(workspace_cell.fg, theme.accent, "workspace teal differs from the active tab accent");
    assert_eq!(buffer[(0, 4)].bg, theme.selection_bg, "active tab row uses selection background");
    assert_eq!(buffer[(1, 4)].symbol(), "└");
    assert_eq!(buffer[(2, 4)].symbol(), "─");
    assert_eq!(buffer[(4, 4)].symbol(), "●");
    assert_eq!(buffer[(4, 4)].fg, theme.green);
    let agent_cell = buffer
        .content()
        .iter()
        .find(|cell| cell.symbol() == "p" && cell.fg == rgb(0x8839ef))
        .expect("pi agent row uses per-agent purple");
    assert_eq!(agent_cell.bg, theme.selection_bg);
    assert_ne!(workspace_cell.fg, agent_cell.fg, "workspace teal differs from the per-agent active tab color");
    assert_eq!(buffer[(1, 5)].symbol(), "+");

    // Default terminal cells use Latte ink on Latte background.
    assert_eq!(buffer[(18, 2)].symbol(), "L");
    assert_eq!(buffer[(18, 2)].fg, theme.fg);
    assert_eq!(buffer[(18, 2)].bg, theme.bg);
    assert_eq!(buffer[(99, 29)].bg, theme.bg);
    assert_eq!(buffer[(18, 0)].bg, theme.bg);
    assert_eq!(buffer[(18, 1)].symbol(), "─");
    assert_eq!(buffer[(18, 1)].fg, theme.border);
    assert_eq!(buffer[(18, 1)].bg, theme.bg);
    assert_eq!(buffer[(91, 0)].symbol(), "1");
    assert_eq!(buffer[(91, 0)].fg, theme.muted);
    assert_eq!(buffer[(91, 0)].bg, theme.bg);

    // With a second tab, chips appear in the top bar and panes stay below it.
    layout.workspaces[0].tabs.push(Tab::new("tab-2", "logs", "t2"));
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
        clock: "12:34:56",
        zoomed: false,
        workspace_picker: None,
        context_menu: None,
        rename: None,
    };
    let (buffer, output) = draw(100, 30, &model);
    let text = buffer_text(&buffer);
    assert!(text.contains("[1: pi ● ]"), "{text}");
    assert!(text.contains("[2: logs]"), "{text}");
    assert!(text.contains(" [ + ] "), "clickable new-tab chip after the last tab:\n{text}");
    assert!(text.contains("├─") && text.contains("└─"), "tree connectors for both tabs:\n{text}");
    assert_eq!(buffer[(0, 0)].bg, theme.sidebar_bg);
    assert_eq!(buffer[(0, 1)].bg, theme.sidebar_bg);
    assert_eq!(buffer[(0, 3)].bg, theme.active_row_bg, "sidebar tree starts at row 3");
    assert_eq!(buffer[(3, 3)].fg, theme.teal, "workspace row keeps teal styling");
    assert_eq!(buffer[(6, 5)].symbol(), "2");
    assert_eq!(buffer[(6, 5)].fg, theme.fg, "inactive tab uses foreground color");
    assert_ne!(buffer[(3, 3)].fg, buffer[(6, 5)].fg, "workspace and inactive tab colors differ");
    assert_eq!(buffer[(18, 0)].bg, theme.bg);
    assert_eq!(buffer[(18, 1)].symbol(), "─");
    assert_eq!(buffer[(18, 1)].bg, theme.bg);
    assert_eq!(output.pane_areas, vec![("t1".to_string(), Rect::new(18, 2, 82, 28))]);
}
