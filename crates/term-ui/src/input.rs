//! Key translation to terminal VT bytes and Herdr-compatible keybindings.

use crate::config::{KeysConfig, StringOrList};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

/// `Ctrl-b` enters prefix mode, and is also the literal `Ctrl-b` escape in prefix mode.
pub fn is_prefix_key(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('b' | 'B'))
}

/// Releases only arrive on terminals with keyboard enhancement enabled; ignore them.
pub fn is_release(key: &KeyEvent) -> bool {
    key.kind == KeyEventKind::Release
}

/// Encode a key event as the bytes a program in the focused terminal expects.
pub fn encode_key(key: &KeyEvent) -> Option<Vec<u8>> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let mut bytes = match key.code {
        KeyCode::Char(c) if ctrl => {
            let byte = control_byte(c)?;
            if alt { vec![0x1b, byte] } else { vec![byte] }
        }
        KeyCode::Char(c) => {
            let mut out = Vec::new();
            if alt {
                out.push(0x1b);
            }
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            out
        }
        KeyCode::Enter => vec![b'\r'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => b"\x1b[A".to_vec(),
        KeyCode::Down => b"\x1b[B".to_vec(),
        KeyCode::Right => b"\x1b[C".to_vec(),
        KeyCode::Left => b"\x1b[D".to_vec(),
        KeyCode::Home => b"\x1b[H".to_vec(),
        KeyCode::End => b"\x1b[F".to_vec(),
        KeyCode::PageUp => b"\x1b[5~".to_vec(),
        KeyCode::PageDown => b"\x1b[6~".to_vec(),
        KeyCode::Delete => b"\x1b[3~".to_vec(),
        KeyCode::Insert => b"\x1b[2~".to_vec(),
        KeyCode::F(n) => function_key(n)?.to_vec(),
        KeyCode::Null => vec![0],
        _ => return None,
    };
    if alt && !matches!(key.code, KeyCode::Char(_)) && !bytes.starts_with(&[0x1b]) {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

fn control_byte(c: char) -> Option<u8> {
    if c.is_ascii_alphabetic() {
        return Some((c.to_ascii_lowercase() as u8) & 0x1f);
    }
    match c {
        ' ' | '@' => Some(0),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

fn function_key(n: u8) -> Option<&'static [u8]> {
    Some(match n {
        1 => b"\x1bOP",
        2 => b"\x1bOQ",
        3 => b"\x1bOR",
        4 => b"\x1bOS",
        5 => b"\x1b[15~",
        6 => b"\x1b[17~",
        7 => b"\x1b[18~",
        8 => b"\x1b[19~",
        9 => b"\x1b[20~",
        10 => b"\x1b[21~",
        11 => b"\x1b[23~",
        12 => b"\x1b[24~",
        _ => return None,
    })
}

/// Wrap pasted text in bracketed-paste markers when the focused program asked for them.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    if bracketed {
        let mut out = Vec::with_capacity(text.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(text.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.as_bytes().to_vec()
    }
}

/// A parsed key combination (code plus modifiers) used for config bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyChord {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    pub fn matches(&self, key: &KeyEvent) -> bool {
        if is_release(key) {
            return false;
        }
        let shift = KeyModifiers::SHIFT;
        if (self.modifiers & !shift) != (key.modifiers & !shift) {
            return false;
        }
        match (self.code, key.code) {
            (KeyCode::Char(sc), KeyCode::Char(ec)) => {
                if sc.is_ascii_alphabetic() && ec.is_ascii_alphabetic() {
                    let spec_shift = self.modifiers.contains(shift);
                    let event_shift = key.modifiers.contains(shift) || ec.is_ascii_uppercase();
                    spec_shift == event_shift && sc.eq_ignore_ascii_case(&ec)
                } else if sc.is_ascii_digit() {
                    if self.modifiers.contains(shift) {
                        shifted_digit_symbol(ec).map_or(sc == ec && key.modifiers.contains(shift), |digit| digit == sc)
                    } else {
                        sc == ec && !key.modifiers.contains(shift)
                    }
                } else {
                    sc == ec
                }
            }
            (sc, ec) => sc == ec,
        }
    }
}

fn shifted_digit_symbol(c: char) -> Option<char> {
    Some(match c {
        '!' => '1',
        '@' => '2',
        '#' => '3',
        '$' => '4',
        '%' => '5',
        '^' => '6',
        '&' => '7',
        '*' => '8',
        '(' => '9',
        _ => return None,
    })
}

/// Actions a configured key binding can trigger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyAction {
    Detach,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    NewTab,
    CloseTab,
    NextTab,
    PreviousTab,
    SplitVertical,
    SplitHorizontal,
    ClosePane,
    Zoom,
    ToggleSidebar,
    ReloadConfig,
    WorkspacePicker,
    PreviousWorkspace,
    NextWorkspace,
    SwitchWorkspace(usize),
    SwitchTab(usize),
    NewWorkspace,
    ToggleKeep,
    JarvisTakeover,
    JarvisRelease,
    Help,
    Command(usize),
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    pub chord: KeyChord,
    pub requires_prefix: bool,
    pub action: KeyAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    pub prefix: KeyChord,
    pub prefix_byte: u8,
    pub bindings: Vec<KeyBinding>,
    pub navigate_workspace_up: KeyChord,
    pub navigate_workspace_down: KeyChord,
}

impl Default for Keymap {
    fn default() -> Keymap {
        Keymap::from_keys(&KeysConfig::default())
    }
}

impl Keymap {
    pub fn from_keys(keys: &KeysConfig) -> Keymap {
        let prefix = keys
            .prefix
            .as_deref()
            .and_then(parse_key_spec)
            .filter(|(requires_prefix, _)| !*requires_prefix)
            .map(|(_, chord)| chord)
            .unwrap_or(KeyChord { code: KeyCode::Char('b'), modifiers: KeyModifiers::CONTROL });
        let mut keymap = Keymap {
            prefix,
            prefix_byte: chord_byte(prefix),
            bindings: Vec::new(),
            navigate_workspace_up: parse_plain_chord(keys.navigate_workspace_up.as_deref(), 'k'),
            navigate_workspace_down: parse_plain_chord(keys.navigate_workspace_down.as_deref(), 'j'),
        };
        keymap.replace_action(KeyAction::Detach, &many(&["prefix+d", "prefix+q"]));
        keymap.replace_action(KeyAction::FocusLeft, &many(&["prefix+h", "prefix+left"]));
        keymap.replace_action(KeyAction::FocusDown, &many(&["prefix+j", "prefix+down"]));
        keymap.replace_action(KeyAction::FocusUp, &many(&["prefix+k", "prefix+up"]));
        keymap.replace_action(KeyAction::FocusRight, &many(&["prefix+l", "prefix+right"]));
        keymap.replace_action(KeyAction::NewTab, &many(&["prefix+n", "prefix+c"]));
        keymap.replace_action(KeyAction::CloseTab, &many(&["prefix+shift+c"]));
        keymap.replace_action(KeyAction::SplitVertical, &many(&["prefix+|", "prefix+%"]));
        keymap.replace_action(KeyAction::SplitHorizontal, &many(&["prefix+minus", "prefix+\""]));
        keymap.replace_action(KeyAction::ClosePane, &many(&["prefix+x"]));
        keymap.replace_action(KeyAction::Zoom, &many(&["prefix+z"]));
        keymap.replace_action(KeyAction::ToggleSidebar, &many(&["prefix+b"]));
        keymap.replace_action(KeyAction::ReloadConfig, &many(&["prefix+r"]));
        keymap.replace_action(KeyAction::WorkspacePicker, &many(&["prefix+w"]));
        keymap.replace_action(KeyAction::PreviousWorkspace, &many(&["prefix+["]));
        keymap.replace_action(KeyAction::NextWorkspace, &many(&["prefix+]"]));
        keymap.replace_action(KeyAction::SwitchTab(0), &many(&["prefix+1..9"]));
        keymap.replace_action(KeyAction::ToggleKeep, &many(&["prefix+shift+k"]));
        keymap.replace_action(KeyAction::JarvisTakeover, &many(&["prefix+shift+t"]));
        keymap.replace_action(KeyAction::JarvisRelease, &many(&["prefix+u"]));
        keymap.replace_action(KeyAction::Help, &many(&["prefix+?"]));

        if let Some(specs) = &keys.detach {
            keymap.replace_action(KeyAction::Detach, specs);
        }
        if let Some(specs) = &keys.focus_pane_left {
            keymap.replace_action(KeyAction::FocusLeft, specs);
        }
        if let Some(specs) = &keys.focus_pane_down {
            keymap.replace_action(KeyAction::FocusDown, specs);
        }
        if let Some(specs) = &keys.focus_pane_up {
            keymap.replace_action(KeyAction::FocusUp, specs);
        }
        if let Some(specs) = &keys.focus_pane_right {
            keymap.replace_action(KeyAction::FocusRight, specs);
        }
        if let Some(specs) = &keys.new_tab {
            keymap.replace_action(KeyAction::NewTab, specs);
        }
        if let Some(specs) = &keys.close_tab {
            keymap.replace_action(KeyAction::CloseTab, specs);
        }
        if let Some(specs) = &keys.next_tab {
            keymap.replace_action(KeyAction::NextTab, specs);
        }
        if let Some(specs) = &keys.previous_tab {
            keymap.replace_action(KeyAction::PreviousTab, specs);
        }
        if let Some(specs) = &keys.split_vertical {
            keymap.replace_action(KeyAction::SplitVertical, specs);
        }
        if let Some(specs) = &keys.split_horizontal {
            keymap.replace_action(KeyAction::SplitHorizontal, specs);
        }
        if let Some(specs) = &keys.close_pane {
            keymap.replace_action(KeyAction::ClosePane, specs);
        }
        if let Some(specs) = &keys.zoom {
            keymap.replace_action(KeyAction::Zoom, specs);
        }
        if let Some(specs) = &keys.toggle_sidebar {
            keymap.replace_action(KeyAction::ToggleSidebar, specs);
        }
        if let Some(specs) = &keys.reload_config {
            keymap.replace_action(KeyAction::ReloadConfig, specs);
        }
        if let Some(specs) = &keys.workspace_picker {
            keymap.replace_action(KeyAction::WorkspacePicker, specs);
        }
        if let Some(specs) = &keys.previous_workspace {
            keymap.replace_action(KeyAction::PreviousWorkspace, specs);
        }
        if let Some(specs) = &keys.next_workspace {
            keymap.replace_action(KeyAction::NextWorkspace, specs);
        }
        if let Some(specs) = &keys.switch_workspace {
            keymap.replace_action(KeyAction::SwitchWorkspace(0), specs);
        }
        if let Some(specs) = &keys.switch_tab {
            keymap.replace_action(KeyAction::SwitchTab(0), specs);
        }
        if let Some(specs) = &keys.new_workspace {
            keymap.replace_action(KeyAction::NewWorkspace, specs);
        }
        if let Some(specs) = &keys.toggle_keep {
            keymap.replace_action(KeyAction::ToggleKeep, specs);
        }
        if let Some(specs) = &keys.jarvis_takeover {
            keymap.replace_action(KeyAction::JarvisTakeover, specs);
        }
        if let Some(specs) = &keys.jarvis_release {
            keymap.replace_action(KeyAction::JarvisRelease, specs);
        }
        if let Some(specs) = &keys.help {
            keymap.replace_action(KeyAction::Help, specs);
        }
        for (index, command) in keys.command.iter().enumerate() {
            if let Some((requires_prefix, chord)) = parse_key_spec(&command.key) {
                keymap.bindings.push(KeyBinding { chord, requires_prefix, action: KeyAction::Command(index) });
            }
        }
        keymap
    }

    fn replace_action(&mut self, action: KeyAction, specs: &StringOrList) {
        let family = std::mem::discriminant(&action);
        self.bindings.retain(|binding| std::mem::discriminant(&binding.action) != family);
        for spec in specs.strings() {
            for (requires_prefix, chord) in expand_spec(spec) {
                let action = match (&action, chord.code) {
                    (KeyAction::SwitchWorkspace(_), KeyCode::Char(c @ '0'..='9')) => {
                        KeyAction::SwitchWorkspace(c as usize - '0' as usize)
                    }
                    (KeyAction::SwitchTab(_), KeyCode::Char(c @ '0'..='9')) => {
                        KeyAction::SwitchTab(c as usize - '0' as usize)
                    }
                    _ => action.clone(),
                };
                self.bindings.push(KeyBinding { chord, requires_prefix, action });
            }
        }
    }

    pub fn prefix_matches(&self, key: &KeyEvent) -> bool {
        self.prefix.matches(key)
    }

    pub fn action_for(&self, key: &KeyEvent, in_prefix: bool) -> Option<KeyAction> {
        self.bindings
            .iter()
            .find(|binding| binding.requires_prefix == in_prefix && binding.chord.matches(key))
            .map(|binding| binding.action.clone())
    }

    pub fn prefix_label(&self) -> String {
        if self.prefix.modifiers == KeyModifiers::CONTROL
            && let KeyCode::Char(c) = self.prefix.code
        {
            return format!("^{}", c.to_ascii_uppercase());
        }
        let mut parts = Vec::new();
        if self.prefix.modifiers.contains(KeyModifiers::CONTROL) {
            parts.push("Ctrl".to_string());
        }
        if self.prefix.modifiers.contains(KeyModifiers::ALT) {
            parts.push("Alt".to_string());
        }
        if self.prefix.modifiers.contains(KeyModifiers::SHIFT) {
            parts.push("Shift".to_string());
        }
        if let KeyCode::Char(c) = self.prefix.code {
            parts.push(c.to_ascii_uppercase().to_string());
        } else {
            parts.push(format!("{:?}", self.prefix.code));
        }
        parts.join("-")
    }
}

fn many(specs: &[&str]) -> StringOrList {
    StringOrList::Many(specs.iter().map(|spec| (*spec).to_string()).collect())
}

fn parse_plain_chord(spec: Option<&str>, default: char) -> KeyChord {
    spec.and_then(parse_key_spec)
        .filter(|(requires_prefix, _)| !*requires_prefix)
        .map(|(_, chord)| chord)
        .unwrap_or(KeyChord { code: KeyCode::Char(default), modifiers: KeyModifiers::NONE })
}

fn chord_byte(chord: KeyChord) -> u8 {
    if chord.modifiers.contains(KeyModifiers::CONTROL)
        && let KeyCode::Char(c) = chord.code
        && let Some(byte) = control_byte(c)
    {
        return byte;
    }
    match chord.code {
        KeyCode::Char(c) => c as u8,
        KeyCode::Enter => b'\r',
        KeyCode::Tab => b'\t',
        KeyCode::Esc => 0x1b,
        KeyCode::Backspace => 0x7f,
        _ => 0,
    }
}

/// Parse one key spec (`ctrl+a`, `prefix+shift+b`, `prefix+minus`) into
/// `(requires_prefix, chord)`.
pub fn parse_key_spec(spec: &str) -> Option<(bool, KeyChord)> {
    let mut requires_prefix = false;
    let mut modifiers = KeyModifiers::NONE;
    let mut key_token: Option<&str> = None;
    for token in spec.split('+') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        match token.to_ascii_lowercase().as_str() {
            "prefix" => requires_prefix = true,
            "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
            "shift" => modifiers |= KeyModifiers::SHIFT,
            "alt" | "meta" | "option" => modifiers |= KeyModifiers::ALT,
            "super" | "cmd" | "command" => modifiers |= KeyModifiers::SUPER,
            _ => {
                if key_token.is_some() {
                    return None;
                }
                key_token = Some(token);
            }
        }
    }
    let mut code = parse_key_code(key_token?)?;
    if let KeyCode::Char(c) = code
        && c.is_ascii_uppercase()
    {
        modifiers |= KeyModifiers::SHIFT;
        code = KeyCode::Char(c.to_ascii_lowercase());
    }
    Some((requires_prefix, KeyChord { code, modifiers }))
}

fn parse_key_code(token: &str) -> Option<KeyCode> {
    let lower = token.to_ascii_lowercase();
    Some(match lower.as_str() {
        "minus" => KeyCode::Char('-'),
        "plus" => KeyCode::Char('+'),
        "space" => KeyCode::Char(' '),
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "enter" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "backspace" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        "insert" | "ins" => KeyCode::Insert,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        _ => {
            if let Some(rest) = lower.strip_prefix('f')
                && !rest.is_empty()
                && let Ok(n) = rest.parse::<u8>()
            {
                return Some(KeyCode::F(n));
            }
            let mut chars = token.chars();
            let first = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Char(first)
        }
    })
}

fn expand_spec(spec: &str) -> Vec<(bool, KeyChord)> {
    let range_split = if let Some((head, range)) = spec.rsplit_once('+') {
        range.contains("..").then_some((head, range))
    } else if spec.contains("..") {
        Some(("", spec))
    } else {
        None
    };
    let Some((head, range)) = range_split else {
        return parse_key_spec(spec).into_iter().collect();
    };
    let base_spec = if head.is_empty() { "x".to_string() } else { format!("{head}+x") };
    let Some((requires_prefix, base)) = parse_key_spec(&base_spec) else {
        return Vec::new();
    };
    let Some((start, end)) = range.split_once("..") else {
        return Vec::new();
    };
    let Some(start) = single_char(start) else {
        return Vec::new();
    };
    let Some(end) = single_char(end) else {
        return Vec::new();
    };
    if start > end {
        return Vec::new();
    }
    let mut out = Vec::new();
    for c in start..=end {
        out.push((requires_prefix, KeyChord { code: KeyCode::Char(c), modifiers: base.modifiers }));
    }
    out
}

fn single_char(token: &str) -> Option<char> {
    let mut chars = token.trim().chars();
    let first = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(first)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefixAction {
    LiteralPrefix,
    SplitVertical,
    SplitHorizontal,
    NewTab,
    NewWorkspace,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    PrevWorkspace,
    NextWorkspace,
    SwitchTab(usize),
    ToggleSidebar,
    ToggleKeep,
    JarvisTakeover,
    JarvisRelease,
    KillPane,
    Detach,
    ToggleHelp,
    Cancel,
}

/// Decode the key following `Ctrl-b` in prefix mode.
pub fn prefix_action(key: &KeyEvent) -> Option<PrefixAction> {
    if is_prefix_key(key) {
        return Some(PrefixAction::LiteralPrefix);
    }
    Some(match key.code {
        KeyCode::Char('|' | '%') => PrefixAction::SplitVertical,
        KeyCode::Char('-' | '"') => PrefixAction::SplitHorizontal,
        KeyCode::Char('n' | 'c') => PrefixAction::NewTab,
        KeyCode::Char('w') => PrefixAction::NewWorkspace,
        KeyCode::Char('h') | KeyCode::Left => PrefixAction::FocusLeft,
        KeyCode::Char('l') | KeyCode::Right => PrefixAction::FocusRight,
        KeyCode::Char('k') | KeyCode::Up => PrefixAction::FocusUp,
        KeyCode::Char('j') | KeyCode::Down => PrefixAction::FocusDown,
        KeyCode::Char('[') => PrefixAction::PrevWorkspace,
        KeyCode::Char(']') => PrefixAction::NextWorkspace,
        KeyCode::Char(c @ '1'..='9') => PrefixAction::SwitchTab(c as usize - '0' as usize),
        KeyCode::Char('b') => PrefixAction::ToggleSidebar,
        KeyCode::Char('K') => PrefixAction::ToggleKeep,
        KeyCode::Char('T') => PrefixAction::JarvisTakeover,
        KeyCode::Char('R') => PrefixAction::JarvisRelease,
        KeyCode::Char('x') => PrefixAction::KillPane,
        KeyCode::Char('d' | 'q') => PrefixAction::Detach,
        KeyCode::Char('?') => PrefixAction::ToggleHelp,
        KeyCode::Esc => PrefixAction::Cancel,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn encoded(code: KeyCode, modifiers: KeyModifiers) -> Vec<u8> {
        encode_key(&key(code, modifiers)).expect("key encodes")
    }

    #[test]
    fn normal_characters_and_utf8_encode_directly() {
        assert_eq!(encoded(KeyCode::Char('a'), KeyModifiers::NONE), b"a");
        assert_eq!(encoded(KeyCode::Char('Z'), KeyModifiers::SHIFT), b"Z");
        assert_eq!(encoded(KeyCode::Char('1'), KeyModifiers::NONE), b"1");
        assert_eq!(encoded(KeyCode::Char('é'), KeyModifiers::NONE), "é".as_bytes());
        assert_eq!(encoded(KeyCode::Char('λ'), KeyModifiers::NONE), "λ".as_bytes());
    }

    #[test]
    fn ctrl_letters_and_special_keys_map_to_vt_bytes() {
        assert_eq!(encoded(KeyCode::Char('c'), KeyModifiers::CONTROL), vec![0x03]);
        assert_eq!(encoded(KeyCode::Char('C'), KeyModifiers::CONTROL), vec![0x03]);
        assert_eq!(encoded(KeyCode::Char('a'), KeyModifiers::CONTROL), vec![0x01]);
        assert_eq!(encoded(KeyCode::Char('z'), KeyModifiers::CONTROL), vec![0x1a]);
        assert_eq!(encoded(KeyCode::Enter, KeyModifiers::NONE), b"\r");
        assert_eq!(encoded(KeyCode::Backspace, KeyModifiers::NONE), vec![0x7f]);
        assert_eq!(encoded(KeyCode::Tab, KeyModifiers::NONE), b"\t");
        assert_eq!(encoded(KeyCode::Esc, KeyModifiers::NONE), vec![0x1b]);
        assert_eq!(encoded(KeyCode::BackTab, KeyModifiers::SHIFT), b"\x1b[Z");
        assert_eq!(encoded(KeyCode::Delete, KeyModifiers::NONE), b"\x1b[3~");
        assert_eq!(encoded(KeyCode::Home, KeyModifiers::NONE), b"\x1b[H");
        assert_eq!(encoded(KeyCode::End, KeyModifiers::NONE), b"\x1b[F");
        assert_eq!(encoded(KeyCode::PageUp, KeyModifiers::NONE), b"\x1b[5~");
        assert_eq!(encoded(KeyCode::PageDown, KeyModifiers::NONE), b"\x1b[6~");
    }

    #[test]
    fn arrows_and_function_keys_use_xterm_sequences() {
        assert_eq!(encoded(KeyCode::Up, KeyModifiers::NONE), b"\x1b[A");
        assert_eq!(encoded(KeyCode::Down, KeyModifiers::NONE), b"\x1b[B");
        assert_eq!(encoded(KeyCode::Right, KeyModifiers::NONE), b"\x1b[C");
        assert_eq!(encoded(KeyCode::Left, KeyModifiers::NONE), b"\x1b[D");
        assert_eq!(encoded(KeyCode::F(1), KeyModifiers::NONE), b"\x1bOP");
        assert_eq!(encoded(KeyCode::F(5), KeyModifiers::NONE), b"\x1b[15~");
        assert_eq!(encoded(KeyCode::F(12), KeyModifiers::NONE), b"\x1b[24~");
    }

    #[test]
    fn alt_characters_prefix_escape() {
        assert_eq!(encoded(KeyCode::Char('x'), KeyModifiers::ALT), b"\x1bx");
        assert_eq!(encoded(KeyCode::Char('é'), KeyModifiers::ALT), "\x1bé".as_bytes());
        assert_eq!(encoded(KeyCode::Char('c'), KeyModifiers::CONTROL | KeyModifiers::ALT), vec![0x1b, 0x03]);
    }

    #[test]
    fn paste_uses_bracketed_markers_only_when_requested() {
        assert_eq!(encode_paste("hi", false), b"hi");
        assert_eq!(encode_paste("hi", true), b"\x1b[200~hi\x1b[201~");
    }

    #[test]
    fn prefix_key_and_actions_decode() {
        assert!(is_prefix_key(&key(KeyCode::Char('b'), KeyModifiers::CONTROL)));
        assert!(!is_prefix_key(&key(KeyCode::Char('b'), KeyModifiers::NONE)));
        let action = |code, modifiers| prefix_action(&key(code, modifiers));
        assert_eq!(action(KeyCode::Char('|'), KeyModifiers::SHIFT), Some(PrefixAction::SplitVertical));
        assert_eq!(action(KeyCode::Char('-'), KeyModifiers::NONE), Some(PrefixAction::SplitHorizontal));
        assert_eq!(action(KeyCode::Char('n'), KeyModifiers::NONE), Some(PrefixAction::NewTab));
        assert_eq!(action(KeyCode::Char('w'), KeyModifiers::NONE), Some(PrefixAction::NewWorkspace));
        assert_eq!(action(KeyCode::Char('h'), KeyModifiers::NONE), Some(PrefixAction::FocusLeft));
        assert_eq!(action(KeyCode::Char('j'), KeyModifiers::NONE), Some(PrefixAction::FocusDown));
        assert_eq!(action(KeyCode::Char('k'), KeyModifiers::NONE), Some(PrefixAction::FocusUp));
        assert_eq!(action(KeyCode::Char('l'), KeyModifiers::NONE), Some(PrefixAction::FocusRight));
        assert_eq!(action(KeyCode::Char('K'), KeyModifiers::SHIFT), Some(PrefixAction::ToggleKeep));
        assert_eq!(action(KeyCode::Char('T'), KeyModifiers::SHIFT), Some(PrefixAction::JarvisTakeover));
        assert_eq!(action(KeyCode::Char('R'), KeyModifiers::SHIFT), Some(PrefixAction::JarvisRelease));
        assert_eq!(action(KeyCode::Char('3'), KeyModifiers::NONE), Some(PrefixAction::SwitchTab(3)));
        assert_eq!(action(KeyCode::Char('?'), KeyModifiers::SHIFT), Some(PrefixAction::ToggleHelp));
        assert_eq!(action(KeyCode::Char('d'), KeyModifiers::NONE), Some(PrefixAction::Detach));
        assert_eq!(action(KeyCode::Char('q'), KeyModifiers::NONE), Some(PrefixAction::Detach));
        assert_eq!(action(KeyCode::Esc, KeyModifiers::NONE), Some(PrefixAction::Cancel));
        assert_eq!(action(KeyCode::Char('b'), KeyModifiers::CONTROL), Some(PrefixAction::LiteralPrefix));
        assert_eq!(action(KeyCode::Char('z'), KeyModifiers::NONE), None);
    }

    #[test]
    fn configurable_keymap_parses_prefix_ranges_and_commands() {
        let config = crate::config::Config::from_toml_str(
            r##"
[keys]
prefix = "ctrl+a"
split_horizontal = "prefix+minus"
toggle_sidebar = "prefix+shift+b"
switch_workspace = ["ctrl+1..9", "prefix+shift+1..9"]
[[keys.command]]
key = "prefix+o"
type = "pane"
command = "echo hi"
"##,
        )
        .unwrap();
        let keymap = &config.keymap;
        assert_eq!(keymap.prefix_byte, 0x01);
        assert_eq!(keymap.prefix_label(), "^A");
        assert!(keymap.prefix_matches(&key(KeyCode::Char('a'), KeyModifiers::CONTROL)));
        assert_eq!(
            parse_key_spec("prefix+minus"),
            Some((true, KeyChord { code: KeyCode::Char('-'), modifiers: KeyModifiers::NONE }))
        );
        assert_eq!(
            parse_key_spec("prefix+shift+b"),
            Some((true, KeyChord { code: KeyCode::Char('b'), modifiers: KeyModifiers::SHIFT }))
        );
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('-'), KeyModifiers::NONE), true),
            Some(KeyAction::SplitHorizontal)
        );
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('B'), KeyModifiers::SHIFT), true),
            Some(KeyAction::ToggleSidebar)
        );
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('1'), KeyModifiers::CONTROL), false),
            Some(KeyAction::SwitchWorkspace(1))
        );
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('9'), KeyModifiers::CONTROL), false),
            Some(KeyAction::SwitchWorkspace(9))
        );
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('1'), KeyModifiers::SHIFT), true),
            Some(KeyAction::SwitchWorkspace(1))
        );
        assert_eq!(keymap.action_for(&key(KeyCode::Char('o'), KeyModifiers::NONE), true), Some(KeyAction::Command(0)));
        assert_eq!(keymap.action_for(&key(KeyCode::Char('z'), KeyModifiers::NONE), true), Some(KeyAction::Zoom));
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('r'), KeyModifiers::NONE), true),
            Some(KeyAction::ReloadConfig)
        );
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('u'), KeyModifiers::NONE), true),
            Some(KeyAction::JarvisRelease)
        );
        assert_eq!(
            keymap.action_for(&key(KeyCode::Char('T'), KeyModifiers::SHIFT), true),
            Some(KeyAction::JarvisTakeover)
        );
        assert_eq!(keymap.action_for(&key(KeyCode::Char('?'), KeyModifiers::SHIFT), true), Some(KeyAction::Help));
    }
}
