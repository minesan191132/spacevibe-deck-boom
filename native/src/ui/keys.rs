//! egui's input events, as the bytes a terminal program reads.
//!
//! What egui-winit 0.31 delivers on Windows shapes this:
//! - Ctrl+C, Ctrl+V and Ctrl+X (and Ctrl+Insert, Shift+Insert, Shift+Delete)
//!   arrive as `Copy`, `Paste` and `Cut` with no key event.
//! - Text is dropped whenever Ctrl is down. Real AltGr reaches egui with
//!   neither Ctrl nor Alt; a layout winit cannot tell has AltGr reports Ctrl+Alt.
//! - Alt and a letter give the key and then its text.
//! - A key an input method handles reports the physical key, often a frame
//!   before the composition changes, so a composition is tracked across frames.

use eframe::egui::{self, Event, ImeEvent};

use crate::input::{encode_key, encode_paste, Key, Mods};
use crate::terminal::Modes;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Send(Vec<u8>),
    /// Put the selection on the clipboard.
    Copy,
    ClearSelection,
}

/// The state that outlives one frame: an input method's composition.
#[derive(Clone, Debug, Default)]
pub struct Keyboard {
    preedit: String,
}

impl Keyboard {
    /// The events of one frame, in order. Consecutive bytes are merged.
    pub fn translate(
        &mut self,
        events: &[Event],
        modes: &Modes,
        has_selection: bool,
        held: egui::Modifiers,
    ) -> Vec<Action> {
        let mut actions = Actions::default();
        let mut has_selection = has_selection;
        let mut index = 0;
        while index < events.len() {
            match &events[index] {
                // Ctrl+Shift+C is the plain copy: it never interrupts and
                // keeps the highlight. `Copy` carries no modifiers, so the
                // ones held in this frame decide.
                Event::Copy if held.shift => {
                    if has_selection {
                        actions.push(Action::Copy);
                    }
                }
                // Ctrl+C copies a selection and drops it, so the next press
                // interrupts.
                Event::Copy if has_selection => {
                    actions.push(Action::Copy);
                    actions.push(Action::ClearSelection);
                    has_selection = false;
                }
                Event::Copy => actions.send(&[0x03]),
                Event::Cut => actions.send(&[0x18]),
                Event::Paste(text) => actions.send(&encode_paste(text, modes.bracketed_paste)),
                Event::Text(text) => actions.send(text.as_bytes()),
                // The preedit is shown, never sent; the commit is the text.
                // egui-winit reports `Disabled` before a Windows commit, so a
                // commit counts whatever state came before it.
                Event::Ime(ImeEvent::Preedit(text)) => self.preedit.clone_from(text),
                Event::Ime(ImeEvent::Commit(text)) => {
                    self.preedit.clear();
                    actions.send(text.as_bytes());
                }
                // A composition left behind would swallow every key after it.
                Event::Ime(ImeEvent::Disabled) | Event::WindowFocused(false) => {
                    self.preedit.clear()
                }
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if self.preedit.is_empty() => {
                    if let Some(skip) =
                        key_press(*key, *modifiers, &events[index + 1..], modes, &mut actions)
                    {
                        index += skip;
                    }
                }
                _ => {}
            }
            index += 1;
        }
        actions.0
    }

    /// The text an input method is composing, empty when it is not.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }
}

/// [`Keyboard::translate`] for events that hold a whole composition.
pub fn translate(events: &[Event], modes: &Modes, has_selection: bool) -> Vec<Action> {
    Keyboard::default().translate(events, modes, has_selection, egui::Modifiers::NONE)
}

#[derive(Default)]
struct Actions(Vec<Action>);

impl Actions {
    fn send(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self.0.last_mut() {
            Some(Action::Send(queued)) => queued.extend_from_slice(bytes),
            _ => self.0.push(Action::Send(bytes.to_vec())),
        }
    }

    fn push(&mut self, action: Action) {
        self.0.push(action);
    }
}

/// Shift+Enter alone sends ESC CR, which agent CLIs such as Claude Code read
/// as a newline in their prompt, as the Electron app does
/// (`src/terminal/shift-enter.ts`). xterm itself drops the Shift.
const SHIFT_ENTER: &[u8] = b"\x1b\r";

/// Sends what a key press means. Returns how many of the `following` events
/// it used up.
fn key_press(
    key: egui::Key,
    modifiers: egui::Modifiers,
    following: &[Event],
    modes: &Modes,
    actions: &mut Actions,
) -> Option<usize> {
    let mods = Mods {
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        shift: modifiers.shift,
    };
    let key = match terminal_key(key)? {
        Key::Enter
            if modifiers.shift
                && !(modifiers.ctrl || modifiers.alt || modifiers.command || modifiers.mac_cmd) =>
        {
            actions.send(SHIFT_ENTER);
            return None;
        }
        // Ctrl+_ arrives as the Minus key on US layouts: egui has no key for
        // the underscore and falls back to the physical one.
        Key::Char('-') if mods.ctrl => Key::Char('_'),
        key => key,
    };
    if mods.alt && matches!(key, Key::Char(_) | Key::Space) {
        if let Some((used, text)) = typed_text(following) {
            if mods.ctrl {
                // AltGr that typed a character: the character is all it means.
                actions.send(text.as_bytes());
            } else {
                // The layout's own character, behind the escape Alt adds.
                actions.send(&[0x1b]);
                actions.send(text.as_bytes());
            }
            return Some(used);
        }
    }
    if let Some(bytes) = encode_key(key, mods, modes) {
        actions.send(&bytes);
    }
    None
}

/// The text a key press typed: the next event, past key releases, if it is
/// text. Returns how many events that spans.
fn typed_text(following: &[Event]) -> Option<(usize, &str)> {
    for (index, event) in following.iter().enumerate() {
        match event {
            Event::Key { pressed: false, .. } => continue,
            Event::Text(text) => return Some((index + 1, text)),
            _ => return None,
        }
    }
    None
}

/// [`Key::Char`] holds the character the layout produces; letters come in
/// lower case, and [`encode_key`] applies Shift to them itself.
fn terminal_key(key: egui::Key) -> Option<Key> {
    use egui::Key as K;
    let char = |c| Some(Key::Char(c));
    match key {
        K::Enter => Some(Key::Enter),
        K::Tab => Some(Key::Tab),
        K::Backspace => Some(Key::Backspace),
        K::Escape => Some(Key::Escape),
        K::Space => Some(Key::Space),
        K::ArrowUp => Some(Key::Up),
        K::ArrowDown => Some(Key::Down),
        K::ArrowLeft => Some(Key::Left),
        K::ArrowRight => Some(Key::Right),
        K::Home => Some(Key::Home),
        K::End => Some(Key::End),
        K::PageUp => Some(Key::PageUp),
        K::PageDown => Some(Key::PageDown),
        K::Insert => Some(Key::Insert),
        K::Delete => Some(Key::Delete),
        K::F1 => Some(Key::F(1)),
        K::F2 => Some(Key::F(2)),
        K::F3 => Some(Key::F(3)),
        K::F4 => Some(Key::F(4)),
        K::F5 => Some(Key::F(5)),
        K::F6 => Some(Key::F(6)),
        K::F7 => Some(Key::F(7)),
        K::F8 => Some(Key::F(8)),
        K::F9 => Some(Key::F(9)),
        K::F10 => Some(Key::F(10)),
        K::F11 => Some(Key::F(11)),
        K::F12 => Some(Key::F(12)),
        K::Colon => char(':'),
        K::Comma => char(','),
        K::Backslash => char('\\'),
        K::Slash => char('/'),
        K::Pipe => char('|'),
        K::Questionmark => char('?'),
        K::Exclamationmark => char('!'),
        K::OpenBracket => char('['),
        K::CloseBracket => char(']'),
        K::OpenCurlyBracket => char('{'),
        K::CloseCurlyBracket => char('}'),
        K::Backtick => char('`'),
        K::Minus => char('-'),
        K::Period => char('.'),
        K::Plus => char('+'),
        K::Equals => char('='),
        K::Semicolon => char(';'),
        K::Quote => char('\''),
        _ => {
            // Digits and letters name themselves with one character.
            let mut name = key.name().chars();
            match (name.next(), name.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => char(c.to_ascii_lowercase()),
                _ => None,
            }
        }
    }
}
