//! Herdr-compatible TOML configuration for `term`.
//!
//! Unknown sections and fields are ignored on purpose: real Herdr configs carry
//! `[remote]`, `[experimental]`, `[ui.toast]`, `[ui.sound]`, onboarding flags and
//! more, and `term` should read the subset it understands without rejecting them.

use crate::input::Keymap;
use ratatui::style::Color;
use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

const DEFAULT_SIDEBAR_WIDTH: u16 = 24;

/// Resolved color palette used by every rendered surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemePalette {
    pub bg: Color,
    pub sidebar_bg: Color,
    pub active_row_bg: Color,
    pub selection_bg: Color,
    pub bar_bg: Color,
    pub fg: Color,
    pub muted: Color,
    pub border: Color,
    pub accent: Color,
    pub green: Color,
    pub amber: Color,
    pub red: Color,
    pub purple: Color,
    pub teal: Color,
}

impl ThemePalette {
    /// Warm dark palette used when no config exists.
    pub fn warm_dark() -> ThemePalette {
        ThemePalette {
            bg: rgb(0x17, 0x16, 0x14),
            sidebar_bg: rgb(0x1E, 0x1D, 0x1A),
            active_row_bg: rgb(0x26, 0x24, 0x20),
            selection_bg: rgb(0x34, 0x31, 0x2B),
            bar_bg: rgb(0x1E, 0x1D, 0x1A),
            fg: rgb(0xE6, 0xE1, 0xD6),
            muted: rgb(0x94, 0x91, 0x8A),
            border: rgb(0x4E, 0x4C, 0x48),
            accent: rgb(0xD9, 0x77, 0x57),
            green: rgb(0x8B, 0xB5, 0x82),
            amber: rgb(0xE0, 0xB5, 0x75),
            red: rgb(0xE0, 0x6C, 0x75),
            purple: rgb(0xC6, 0x78, 0xDD),
            teal: rgb(0x56, 0xB6, 0xC2),
        }
    }

    pub fn catppuccin_latte() -> ThemePalette {
        ThemePalette {
            bg: rgb(0xef, 0xf1, 0xf5),
            sidebar_bg: rgb(0xe6, 0xe9, 0xef),
            active_row_bg: rgb(0xdc, 0xe0, 0xe8),
            selection_bg: rgb(0xcc, 0xd0, 0xda),
            bar_bg: rgb(0xe6, 0xe9, 0xef),
            fg: rgb(0x4c, 0x4f, 0x69),
            muted: rgb(0x7c, 0x7f, 0x93),
            border: rgb(0xbc, 0xc0, 0xcc),
            accent: rgb(0x1e, 0x66, 0xf5),
            green: rgb(0x40, 0xa0, 0x2b),
            amber: rgb(0xdf, 0x8e, 0x1d),
            red: rgb(0xd2, 0x0f, 0x39),
            purple: rgb(0x88, 0x39, 0xef),
            teal: rgb(0x17, 0x92, 0x99),
        }
    }

    pub fn catppuccin_mocha() -> ThemePalette {
        ThemePalette {
            bg: rgb(0x1e, 0x1e, 0x2e),
            sidebar_bg: rgb(0x18, 0x18, 0x25),
            active_row_bg: rgb(0x31, 0x32, 0x44),
            selection_bg: rgb(0x45, 0x47, 0x5a),
            bar_bg: rgb(0x18, 0x18, 0x25),
            fg: rgb(0xcd, 0xd6, 0xf4),
            muted: rgb(0x7f, 0x84, 0x9c),
            border: rgb(0x45, 0x47, 0x5a),
            accent: rgb(0x89, 0xb4, 0xfa),
            green: rgb(0xa6, 0xe3, 0xa1),
            amber: rgb(0xf9, 0xe2, 0xaf),
            red: rgb(0xf3, 0x8b, 0xa8),
            purple: rgb(0xcb, 0xa6, 0xf7),
            teal: rgb(0x94, 0xe2, 0xd5),
        }
    }

    pub fn from_name(name: &str) -> ThemePalette {
        match name.trim().to_ascii_lowercase().as_str() {
            "catppuccin-latte" | "latte" => ThemePalette::catppuccin_latte(),
            "catppuccin-mocha" | "mocha" => ThemePalette::catppuccin_mocha(),
            _ => ThemePalette::warm_dark(),
        }
    }

    fn apply_custom(&mut self, custom: &ThemeCustom) {
        set_if_hex(&mut self.sidebar_bg, custom.sidebar_bg.as_deref());
        set_if_hex(&mut self.active_row_bg, custom.active_row_bg.as_deref());
        set_if_hex(&mut self.selection_bg, custom.selection_bg.as_deref());
        set_if_hex(&mut self.bg, custom.bg.as_deref());
        set_if_hex(&mut self.fg, custom.fg.as_deref());
        set_if_hex(&mut self.muted, custom.muted.as_deref());
        set_if_hex(&mut self.border, custom.border.as_deref());
        set_if_hex(&mut self.accent, custom.accent.as_deref());
        set_if_hex(&mut self.green, custom.green.as_deref());
        set_if_hex(&mut self.amber, custom.amber.as_deref());
        set_if_hex(&mut self.red, custom.red.as_deref());
        set_if_hex(&mut self.purple, custom.purple.as_deref());
        set_if_hex(&mut self.teal, custom.teal.as_deref());
    }
}

impl Default for ThemePalette {
    fn default() -> ThemePalette {
        ThemePalette::warm_dark()
    }
}

pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

pub fn parse_hex_color(input: &str) -> Option<Color> {
    let raw = input.trim().strip_prefix('#').unwrap_or(input.trim());
    let hex = match raw.len() {
        3 => raw.chars().flat_map(|c| [c, c]).collect::<String>(),
        6 => raw.to_string(),
        8 => raw[..6].to_string(),
        _ => return None,
    };
    if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(rgb(r, g, b))
}

fn set_if_hex(slot: &mut Color, value: Option<&str>) {
    if let Some(color) = value.and_then(parse_hex_color) {
        *slot = color;
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ThemeConfig {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub custom: ThemeCustom,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ThemeCustom {
    #[serde(default)]
    pub sidebar_bg: Option<String>,
    #[serde(default)]
    pub active_row_bg: Option<String>,
    #[serde(default)]
    pub selection_bg: Option<String>,
    #[serde(default)]
    pub bg: Option<String>,
    #[serde(default)]
    pub fg: Option<String>,
    #[serde(default)]
    pub muted: Option<String>,
    #[serde(default)]
    pub border: Option<String>,
    #[serde(default)]
    pub accent: Option<String>,
    #[serde(default)]
    pub green: Option<String>,
    #[serde(default)]
    pub amber: Option<String>,
    #[serde(default)]
    pub red: Option<String>,
    #[serde(default)]
    pub purple: Option<String>,
    #[serde(default)]
    pub teal: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct TerminalConfig {
    #[serde(default)]
    pub default_shell: Option<String>,
    #[serde(default)]
    pub shell_mode: Option<String>,
}

impl TerminalConfig {
    /// Arguments implied by `shell_mode`: `"login"` -> `["-l"]`, `"interactive"` -> `[]`.
    pub fn shell_args(&self) -> Vec<String> {
        match self.shell_mode.as_deref().map(str::trim) {
            Some(mode) if mode.eq_ignore_ascii_case("login") => vec!["-l".to_string()],
            Some(mode) if mode.eq_ignore_ascii_case("interactive") => Vec::new(),
            Some(mode) if mode.eq_ignore_ascii_case("login_interactive") => {
                vec!["-l".to_string(), "-i".to_string()]
            }
            _ => Vec::new(),
        }
    }

    /// Resolved shell argv, or `None` when no shell is configured or it is not
    /// found on `PATH` (in which case `term-core`'s default shell is used).
    pub fn shell_argv(&self) -> Option<Vec<String>> {
        let shell = self.default_shell.as_deref()?.trim();
        if shell.is_empty() || !executable_on_path(shell) {
            return None;
        }
        let mut argv = vec![shell.to_string()];
        argv.extend(self.shell_args());
        Some(argv)
    }
}

fn executable_on_path(program: &str) -> bool {
    let path = Path::new(program);
    if program.contains('/') || program.contains('\\') || path.is_absolute() {
        return is_executable_file(path);
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        if is_executable_file(&dir.join(program)) {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat", "com"] {
                if is_executable_file(&dir.join(format!("{program}.{ext}"))) {
                    return true;
                }
            }
        }
        false
    })
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub sidebar_width: u16,
    pub sidebar_min_width: Option<u16>,
    pub sidebar_max_width: Option<u16>,
    pub pane_borders: String,
    pub pane_outer_borders: bool,
    pub pane_gaps: bool,
    pub hide_tab_bar_when_single_tab: bool,
    pub status_indicators: String,
    pub accent: Option<String>,
    pub sidebar: SidebarConfig,
}

impl Default for UiConfig {
    fn default() -> UiConfig {
        UiConfig {
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
            sidebar_min_width: None,
            sidebar_max_width: None,
            pane_borders: "on".into(),
            pane_outer_borders: true,
            pane_gaps: false,
            hide_tab_bar_when_single_tab: false,
            status_indicators: "dots".into(),
            accent: None,
            sidebar: SidebarConfig::default(),
        }
    }
}

impl UiConfig {
    pub fn borderless(&self) -> bool {
        self.pane_borders.trim().eq_ignore_ascii_case("off") && !self.pane_outer_borders
    }

    pub fn symbols(&self) -> bool {
        self.status_indicators.trim().eq_ignore_ascii_case("symbols")
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SidebarConfig {
    #[serde(default)]
    pub agents: SidebarAgentsConfig,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SidebarAgentsConfig {
    #[serde(default)]
    pub rows: Vec<Vec<SidebarToken>>,
    #[serde(default)]
    pub rows_by_agent: HashMap<String, Vec<Vec<SidebarToken>>>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SidebarToken {
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub fg: Option<String>,
    #[serde(default)]
    pub bold: Option<bool>,
    #[serde(default)]
    pub dim: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StringOrList {
    One(String),
    Many(Vec<String>),
}

impl StringOrList {
    pub fn strings(&self) -> Vec<&str> {
        match self {
            StringOrList::One(value) => vec![value.as_str()],
            StringOrList::Many(values) => values.iter().map(String::as_str).collect(),
        }
    }
}

impl<'de> Deserialize<'de> for StringOrList {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StringOrListVisitor;

        impl<'de> Visitor<'de> for StringOrListVisitor {
            type Value = StringOrList;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string or a list of strings")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(StringOrList::One(value.to_string()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(StringOrList::One(value))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<String>()? {
                    values.push(value);
                }
                Ok(StringOrList::Many(values))
            }
        }

        deserializer.deserialize_any(StringOrListVisitor)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct KeyCommand {
    #[serde(default)]
    pub key: String,
    #[serde(default, rename = "type")]
    pub r#type: Option<String>,
    #[serde(default)]
    pub command: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct KeysConfig {
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub detach: Option<StringOrList>,
    #[serde(default)]
    pub focus_pane_left: Option<StringOrList>,
    #[serde(default)]
    pub focus_pane_down: Option<StringOrList>,
    #[serde(default)]
    pub focus_pane_up: Option<StringOrList>,
    #[serde(default)]
    pub focus_pane_right: Option<StringOrList>,
    #[serde(default)]
    pub new_tab: Option<StringOrList>,
    #[serde(default)]
    pub close_tab: Option<StringOrList>,
    #[serde(default)]
    pub next_tab: Option<StringOrList>,
    #[serde(default)]
    pub previous_tab: Option<StringOrList>,
    #[serde(default)]
    pub split_vertical: Option<StringOrList>,
    #[serde(default)]
    pub split_horizontal: Option<StringOrList>,
    #[serde(default)]
    pub close_pane: Option<StringOrList>,
    #[serde(default)]
    pub zoom: Option<StringOrList>,
    #[serde(default)]
    pub toggle_sidebar: Option<StringOrList>,
    #[serde(default)]
    pub reload_config: Option<StringOrList>,
    #[serde(default)]
    pub workspace_picker: Option<StringOrList>,
    #[serde(default)]
    pub previous_workspace: Option<StringOrList>,
    #[serde(default)]
    pub next_workspace: Option<StringOrList>,
    #[serde(default)]
    pub switch_workspace: Option<StringOrList>,
    #[serde(default)]
    pub switch_tab: Option<StringOrList>,
    #[serde(default)]
    pub new_workspace: Option<StringOrList>,
    #[serde(default)]
    pub toggle_keep: Option<StringOrList>,
    #[serde(default, alias = "jarvis_takeover")]
    pub takeover: Option<StringOrList>,
    #[serde(default, alias = "jarvis_release")]
    pub release: Option<StringOrList>,
    #[serde(default)]
    pub help: Option<StringOrList>,
    #[serde(default)]
    pub navigate_workspace_up: Option<String>,
    #[serde(default)]
    pub navigate_workspace_down: Option<String>,
    #[serde(default)]
    pub command: Vec<KeyCommand>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct RawConfig {
    theme: ThemeConfig,
    terminal: TerminalConfig,
    ui: UiConfig,
    keys: KeysConfig,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub theme: ThemePalette,
    pub terminal: TerminalConfig,
    pub ui: UiConfig,
    pub keys: KeysConfig,
    pub keymap: Keymap,
    pub agent_colors: HashMap<String, Color>,
    pub default_agent_color: Option<Color>,
}

impl Default for Config {
    fn default() -> Config {
        let keys = KeysConfig::default();
        let keymap = Keymap::from_keys(&keys);
        Config {
            theme: ThemePalette::default(),
            terminal: TerminalConfig::default(),
            ui: UiConfig::default(),
            keys,
            keymap,
            agent_colors: HashMap::new(),
            default_agent_color: None,
        }
    }
}

impl Config {
    /// Candidate default config paths in priority order:
    /// `$XDG_CONFIG_HOME/term/config.toml`, then `$XDG_CONFIG_HOME/herdr/config.toml`.
    pub fn default_config_paths() -> Vec<PathBuf> {
        let config_home =
            std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()).map(PathBuf::from).or_else(|| {
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .filter(|value| !value.is_empty())
                    .map(|home| PathBuf::from(home).join(".config"))
            });
        let Some(config_home) = config_home else {
            return Vec::new();
        };
        vec![config_home.join("term").join("config.toml"), config_home.join("herdr").join("config.toml")]
    }

    /// Load config in resolution order: explicit path (or `TERM_CONFIG_PATH`),
    /// then `term/config.toml`, then `herdr/config.toml`, then defaults.
    pub fn load(explicit: Option<&Path>) -> Result<Config, String> {
        if let Some(path) = explicit {
            return Config::load_from_path(path);
        }
        if let Some(path) = std::env::var_os("TERM_CONFIG_PATH").filter(|value| !value.is_empty()) {
            return Config::load_from_path(Path::new(&path));
        }
        if let Some(path) = Config::default_config_paths().into_iter().find(|path| path.is_file()) {
            return Config::load_from_path(&path);
        }
        Ok(Config::default())
    }

    pub fn load_from_path(path: &Path) -> Result<Config, String> {
        let text =
            std::fs::read_to_string(path).map_err(|error| format!("cannot read config {}: {error}", path.display()))?;
        Config::from_toml_str(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn from_toml_str(text: &str) -> Result<Config, String> {
        let raw: RawConfig = toml::from_str(text).map_err(|error| format!("config parse error: {error}"))?;
        let mut theme = match raw.theme.name.as_deref().map(str::trim).filter(|name| !name.is_empty()) {
            Some(name) => ThemePalette::from_name(name),
            None => ThemePalette::default(),
        };
        theme.apply_custom(&raw.theme.custom);
        let mut ui = raw.ui;
        if let Some(accent) = ui.accent.as_deref().and_then(parse_hex_color) {
            theme.accent = accent;
        }
        normalize_sidebar_width(&mut ui);
        let default_agent_color = extract_agent_color(&ui.sidebar.agents.rows);
        let mut agent_colors = HashMap::new();
        for (agent, rows) in &ui.sidebar.agents.rows_by_agent {
            if let Some(color) = extract_agent_color(rows) {
                agent_colors.insert(agent.clone(), color);
            }
        }
        let keymap = Keymap::from_keys(&raw.keys);
        Ok(Config { theme, terminal: raw.terminal, ui, keys: raw.keys, keymap, agent_colors, default_agent_color })
    }

    pub fn agent_color(&self, name: &str) -> Option<Color> {
        self.agent_colors.get(name).copied().or_else(|| {
            self.agent_colors.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, color)| *color)
        })
    }
}

fn normalize_sidebar_width(ui: &mut UiConfig) {
    let lo = ui.sidebar_min_width.unwrap_or(1).max(1);
    let hi = ui.sidebar_max_width.unwrap_or(u16::MAX).max(lo);
    ui.sidebar_width = ui.sidebar_width.clamp(lo, hi);
}

fn extract_agent_color(rows: &[Vec<SidebarToken>]) -> Option<Color> {
    for row in rows {
        for token in row {
            if token.token.eq_ignore_ascii_case("agent")
                && let Some(color) = token.fg.as_deref().and_then(parse_hex_color)
            {
                return Some(color);
            }
        }
    }
    None
}

/// Expand `$HOME`, `${HOME}` and a leading `~/` in a key command.
pub fn expand_command(command: &str) -> String {
    let Some(home) = std::env::var("HOME").ok().filter(|home| !home.is_empty()) else {
        return command.to_string();
    };
    let mut out = command.replace("${HOME}", &home).replace("$HOME", &home);
    if let Some(rest) = out.strip_prefix("~/") {
        out = format!("{home}/{rest}");
    } else if out == "~" {
        out = home;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_theme_presets_match_their_documented_palettes() {
        let latte = ThemePalette::catppuccin_latte();
        assert_eq!(latte.bg, rgb(0xef, 0xf1, 0xf5));
        assert_eq!(latte.sidebar_bg, rgb(0xe6, 0xe9, 0xef));
        assert_eq!(latte.active_row_bg, rgb(0xdc, 0xe0, 0xe8));
        assert_eq!(latte.selection_bg, rgb(0xcc, 0xd0, 0xda));
        assert_eq!(latte.bar_bg, rgb(0xe6, 0xe9, 0xef));
        assert_eq!(latte.fg, rgb(0x4c, 0x4f, 0x69));
        assert_eq!(latte.muted, rgb(0x7c, 0x7f, 0x93));
        assert_eq!(latte.border, rgb(0xbc, 0xc0, 0xcc));
        assert_eq!(latte.accent, rgb(0x1e, 0x66, 0xf5));
        assert_eq!(latte.green, rgb(0x40, 0xa0, 0x2b));
        assert_eq!(latte.amber, rgb(0xdf, 0x8e, 0x1d));
        assert_eq!(latte.red, rgb(0xd2, 0x0f, 0x39));
        assert_eq!(latte.purple, rgb(0x88, 0x39, 0xef));
        assert_eq!(latte.teal, rgb(0x17, 0x92, 0x99));

        let mocha = ThemePalette::from_name("catppuccin-mocha");
        assert_eq!(mocha.bg, rgb(0x1e, 0x1e, 0x2e));
        assert_eq!(mocha.sidebar_bg, rgb(0x18, 0x18, 0x25));
        assert_eq!(mocha.accent, rgb(0x89, 0xb4, 0xfa));
        assert_eq!(mocha.fg, rgb(0xcd, 0xd6, 0xf4));

        let warm = ThemePalette::default();
        assert_eq!(warm.bg, rgb(0x17, 0x16, 0x14));
        assert_eq!(warm.sidebar_bg, rgb(0x1E, 0x1D, 0x1A));
        assert_eq!(warm.accent, rgb(0xD9, 0x77, 0x57));
    }

    #[test]
    fn custom_overrides_ui_accent_and_unknown_sections_parse() {
        let config = Config::from_toml_str(
            r##"
onboarding = false
[remote]
manage_ssh_config = true
[experimental]
cjk_ime_agents = ["pi"]
[theme]
name = "catppuccin-latte"
[theme.custom]
sidebar_bg = "#010203"
active_row_bg = "#040506"
selection_bg = "#070809"
bg = "#0a0b0c"
fg = "#0d0e0f"
muted = "#101112"
border = "#131415"
accent = "#161718"
[ui]
accent = "#1e66f5"
sidebar_width = 99
sidebar_min_width = 14
sidebar_max_width = 22
[ui.toast]
delivery = "herdr"
[ui.sound]
enabled = false
[ui.sidebar.agents]
row_gap = 0
[ui.sidebar.agents.rows_by_agent]
pi = [[{ token = "agent", fg = "#8839ef" }]]
claude = [[{ token = "agent", fg = "#1e66f5" }]]
"##,
        )
        .expect("config parses");
        assert_eq!(config.theme.bg, rgb(0x0a, 0x0b, 0x0c));
        assert_eq!(config.theme.sidebar_bg, rgb(0x01, 0x02, 0x03));
        assert_eq!(config.theme.active_row_bg, rgb(0x04, 0x05, 0x06));
        assert_eq!(config.theme.selection_bg, rgb(0x07, 0x08, 0x09));
        assert_eq!(config.theme.fg, rgb(0x0d, 0x0e, 0x0f));
        assert_eq!(config.theme.muted, rgb(0x10, 0x11, 0x12));
        assert_eq!(config.theme.border, rgb(0x13, 0x14, 0x15));
        assert_eq!(config.theme.accent, rgb(0x1e, 0x66, 0xf5), "ui accent overrides theme.custom");
        assert_eq!(config.ui.sidebar_width, 22, "clamped to sidebar_max_width");
        assert_eq!(config.agent_color("pi"), Some(rgb(0x88, 0x39, 0xef)));
        assert_eq!(config.agent_color("claude"), Some(rgb(0x1e, 0x66, 0xf5)));
        assert_eq!(config.agent_color("missing"), None);
    }

    #[test]
    fn string_or_list_accepts_both_forms_and_ui_defaults_are_stable() {
        let config = Config::from_toml_str(
            r##"
[keys]
detach = "prefix+d"
workspace_picker = ["prefix+w", "ctrl+w"]
[ui]
pane_borders = "off"
pane_outer_borders = false
hide_tab_bar_when_single_tab = true
status_indicators = "symbols"
"##,
        )
        .unwrap();
        assert_eq!(config.keys.detach, Some(StringOrList::One("prefix+d".into())));
        assert_eq!(config.keys.workspace_picker, Some(StringOrList::Many(vec!["prefix+w".into(), "ctrl+w".into()])));
        assert_eq!(config.ui.sidebar_width, 24);
        assert_eq!(config.ui.pane_borders, "off");
        assert!(!config.ui.pane_outer_borders);
        assert!(!config.ui.pane_gaps);
        assert!(config.ui.hide_tab_bar_when_single_tab);
        assert_eq!(config.ui.status_indicators, "symbols");
        assert!(config.ui.borderless());
        assert!(config.ui.symbols());

        let defaults = Config::from_toml_str("").unwrap();
        assert_eq!(defaults.ui.sidebar_width, 24);
        assert_eq!(defaults.ui.pane_borders, "on");
        assert!(defaults.ui.pane_outer_borders);
        assert!(!defaults.ui.pane_gaps);
        assert!(!defaults.ui.hide_tab_bar_when_single_tab);
        assert_eq!(defaults.ui.status_indicators, "dots");
    }

    #[test]
    fn terminal_shell_mode_and_missing_shell_fallback() {
        let login = TerminalConfig { default_shell: Some("sh".into()), shell_mode: Some("login".into()) };
        assert_eq!(login.shell_args(), vec!["-l".to_string()]);
        assert_eq!(login.shell_argv(), Some(vec!["sh".to_string(), "-l".to_string()]));
        let interactive = TerminalConfig { default_shell: Some("sh".into()), shell_mode: Some("interactive".into()) };
        assert_eq!(interactive.shell_args(), Vec::<String>::new());
        assert_eq!(interactive.shell_argv(), Some(vec!["sh".to_string()]));
        let missing = TerminalConfig {
            default_shell: Some("definitely-not-a-real-shell-binary-xyz".into()),
            shell_mode: Some("login".into()),
        };
        assert_eq!(missing.shell_argv(), None);
    }

    #[test]
    fn load_reads_explicit_path_and_errors_on_missing() {
        let root = std::env::temp_dir().join(format!("term-ui-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("config.toml");
        std::fs::write(&path, "[theme]\nname = \"catppuccin-mocha\"\n").unwrap();
        let config = Config::load(Some(&path)).expect("explicit config loads");
        assert_eq!(config.theme.bg, rgb(0x1e, 0x1e, 0x2e));
        assert!(Config::load(Some(&root.join("missing.toml"))).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hex_parsing_and_command_expansion() {
        assert_eq!(parse_hex_color("#eff1f5"), Some(rgb(0xef, 0xf1, 0xf5)));
        assert_eq!(parse_hex_color("fff"), Some(rgb(0xff, 0xff, 0xff)));
        assert_eq!(parse_hex_color("#zzzzzz"), None);
        let home = std::env::var("HOME").unwrap_or_default();
        let expanded = expand_command("$HOME/bin/snippet");
        if !home.is_empty() {
            assert_eq!(expanded, format!("{home}/bin/snippet"));
            assert_eq!(expand_command("${HOME}/bin/snippet"), format!("{home}/bin/snippet"));
        }
    }
}
