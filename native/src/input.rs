//! What the keyboard and the clipboard send to a program, as xterm encodes it.

use crate::terminal::Modes;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Enter,
    Tab,
    Backspace,
    Escape,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
    /// The character the keyboard layout produces for the key, letters in
    /// either case. Ctrl maps both cases of a letter to the same control code;
    /// with Alt and Shift an ASCII letter is sent upper case whichever case
    /// was passed. Without Ctrl or Alt it encodes to nothing: the character
    /// arrives as text.
    Char(char),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

const ESC: u8 = 0x1b;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// The bytes a key press sends, or `None` when it sends none of its own: a
/// printable key without Ctrl or Alt arrives as text instead.
pub fn encode_key(key: Key, mods: Mods, modes: &Modes) -> Option<Vec<u8>> {
    // Keys with a CSI form carry the modifiers as a parameter of it.
    let modifier = 1 + u8::from(mods.shift) + 2 * u8::from(mods.alt) + 4 * u8::from(mods.ctrl);
    let cursor = |last| Some(letter_key(last, modifier, modes.app_cursor));
    match key {
        Key::Up => cursor('A'),
        Key::Down => cursor('B'),
        Key::Right => cursor('C'),
        Key::Left => cursor('D'),
        Key::Home => cursor('H'),
        Key::End => cursor('F'),
        Key::Insert => Some(tilde_key(2, modifier)),
        Key::Delete => Some(tilde_key(3, modifier)),
        Key::PageUp => Some(tilde_key(5, modifier)),
        Key::PageDown => Some(tilde_key(6, modifier)),
        Key::F(n) => function_key(n, modifier),
        Key::Enter => Some(meta(b"\r", mods)),
        Key::Tab if mods.shift => Some(meta(b"\x1b[Z", mods)),
        Key::Tab => Some(meta(b"\t", mods)),
        Key::Backspace if mods.ctrl => Some(meta(b"\x08", mods)),
        Key::Backspace => Some(meta(b"\x7f", mods)),
        Key::Escape => Some(meta(&[ESC], mods)),
        Key::Space => character(' ', mods),
        Key::Char(c) => character(c, mods),
    }
}

/// The bytes a paste sends. Every line break becomes the carriage return that
/// Enter sends.
pub fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        [PASTE_START, &without_paste_end(&text), PASTE_END].concat()
    } else {
        text.into_bytes()
    }
}

/// Removes every end-of-paste marker, so that pasted text cannot leave the
/// brackets and be read as typed. Checking after each byte also catches a marker
/// that only forms once an inner one is gone, in a single pass.
fn without_paste_end(text: &str) -> Vec<u8> {
    let mut kept = Vec::with_capacity(text.len());
    for byte in text.bytes() {
        kept.push(byte);
        if kept.ends_with(PASTE_END) {
            kept.truncate(kept.len() - PASTE_END.len());
        }
    }
    kept
}

/// Arrows, Home, End and F1-F4. `ss3` picks the unmodified form.
fn letter_key(last: char, modifier: u8, ss3: bool) -> Vec<u8> {
    match modifier {
        1 if ss3 => format!("\x1bO{last}"),
        1 => format!("\x1b[{last}"),
        _ => format!("\x1b[1;{modifier}{last}"),
    }
    .into_bytes()
}

fn tilde_key(number: u8, modifier: u8) -> Vec<u8> {
    match modifier {
        1 => format!("\x1b[{number}~"),
        _ => format!("\x1b[{number};{modifier}~"),
    }
    .into_bytes()
}

fn function_key(n: u8, modifier: u8) -> Option<Vec<u8>> {
    let number = match n {
        1..=4 => {
            let last = char::from(b'P' + n - 1);
            return Some(letter_key(last, modifier, true));
        }
        5 => 15,
        6..=10 => n + 11,
        11 | 12 => n + 12,
        _ => return None,
    };
    Some(tilde_key(number, modifier))
}

/// A key without a CSI form says Alt with a leading escape.
fn meta(bytes: &[u8], mods: Mods) -> Vec<u8> {
    let prefix: &[u8] = if mods.alt { &[ESC] } else { &[] };
    [prefix, bytes].concat()
}

fn character(c: char, mods: Mods) -> Option<Vec<u8>> {
    if mods.ctrl {
        return control_code(c).map(|code| meta(&[code], mods));
    }
    if !mods.alt {
        return None;
    }
    let c = if mods.shift {
        c.to_ascii_uppercase()
    } else {
        c
    };
    Some(meta(c.encode_utf8(&mut [0; 4]).as_bytes(), mods))
}

/// What Ctrl turns a character into, as xterm sends it without
/// modifyOtherKeys. The digits follow the VT220 keyboard: 2 to 8 are the
/// control codes above the letters, and 1, 9 and 0 send themselves.
fn control_code(c: char) -> Option<u8> {
    match c {
        ' ' | '@' | 'a'..='z' | 'A'..='Z' | '[' | '\\' | ']' | '^' | '_' => Some(c as u8 & 0x1f),
        '2' => Some(0x00),
        '3' => Some(0x1b),
        '4' => Some(0x1c),
        '5' => Some(0x1d),
        '6' => Some(0x1e),
        '7' | '/' => Some(0x1f),
        '8' | '?' => Some(0x7f),
        '1' | '9' | '0' => Some(c as u8),
        _ => None,
    }
}
