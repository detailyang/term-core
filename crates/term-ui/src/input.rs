//! Key encoding to terminal VT bytes and prefix-key decoding.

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
        assert_eq!(action(KeyCode::Char('3'), KeyModifiers::NONE), Some(PrefixAction::SwitchTab(3)));
        assert_eq!(action(KeyCode::Char('?'), KeyModifiers::SHIFT), Some(PrefixAction::ToggleHelp));
        assert_eq!(action(KeyCode::Char('d'), KeyModifiers::NONE), Some(PrefixAction::Detach));
        assert_eq!(action(KeyCode::Char('q'), KeyModifiers::NONE), Some(PrefixAction::Detach));
        assert_eq!(action(KeyCode::Esc, KeyModifiers::NONE), Some(PrefixAction::Cancel));
        assert_eq!(action(KeyCode::Char('b'), KeyModifiers::CONTROL), Some(PrefixAction::LiteralPrefix));
        assert_eq!(action(KeyCode::Char('z'), KeyModifiers::NONE), None);
    }
}
