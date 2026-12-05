use eframe::egui::{Event, ImeEvent, Key, Modifiers};
use spacevibe_deck::input::encode_paste;
use spacevibe_deck::terminal::Modes;
use spacevibe_deck::ui::keys::{translate, Action, Keyboard};

const NONE: Modifiers = Modifiers::NONE;
const CTRL: Modifiers = Modifiers::CTRL;
const ALT: Modifiers = Modifiers::ALT;
const SHIFT: Modifiers = Modifiers::SHIFT;

fn ctrl_alt() -> Modifiers {
    Modifiers {
        ctrl: true,
        command: true,
        alt: true,
        ..Modifiers::NONE
    }
}

fn press(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn release(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: false,
        repeat: false,
        modifiers,
    }
}

fn text(text: &str) -> Event {
    Event::Text(text.into())
}

fn ime(event: ImeEvent) -> Event {
    Event::Ime(event)
}

fn send(bytes: impl AsRef<[u8]>) -> Vec<Action> {
    vec![Action::Send(bytes.as_ref().to_vec())]
}

fn plain(events: &[Event]) -> Vec<Action> {
    translate(events, &Modes::default(), false)
}

#[test]
fn copy_with_a_selection_copies_it() {
    assert_eq!(
        translate(&[Event::Copy], &Modes::default(), true),
        [Action::Copy]
    );
}

#[test]
fn copy_without_a_selection_interrupts() {
    assert_eq!(plain(&[Event::Copy]), send([3]));
}

#[test]
fn cut_sends_ctrl_x() {
    assert_eq!(plain(&[Event::Cut]), send([0x18]));
    assert_eq!(
        translate(&[Event::Cut], &Modes::default(), true),
        send([0x18])
    );
}

#[test]
fn paste_is_encoded_for_the_paste_mode() {
    let pasted = "one\ntwo\x1b[201~";
    let bracketed = Modes {
        bracketed_paste: true,
        ..Modes::default()
    };
    assert_eq!(
        plain(&[Event::Paste(pasted.into())]),
        send(encode_paste(pasted, false))
    );
    assert_eq!(
        translate(&[Event::Paste(pasted.into())], &bracketed, false),
        send(encode_paste(pasted, true))
    );
}

#[test]
fn a_ctrl_alt_chord_that_types_text_sends_only_the_text() {
    // AltGr on Windows arrives as Ctrl+Alt.
    let events = [
        press(Key::Q, ctrl_alt()),
        text("@"),
        release(Key::Q, ctrl_alt()),
    ];
    assert_eq!(plain(&events), send("@"));
    let released_between = [
        press(Key::E, ctrl_alt()),
        release(Key::E, ctrl_alt()),
        text("€"),
    ];
    assert_eq!(plain(&released_between), send("€"));
}

#[test]
fn a_ctrl_alt_chord_without_text_is_a_meta_control_key() {
    assert_eq!(plain(&[press(Key::A, ctrl_alt())]), send([0x1b, 1]));
}

#[test]
fn alt_and_a_letter_send_escape_and_the_typed_text_once() {
    assert_eq!(plain(&[press(Key::X, ALT), text("x")]), send("\x1bx"));
    let shifted = Modifiers {
        alt: true,
        shift: true,
        ..Modifiers::NONE
    };
    assert_eq!(plain(&[press(Key::X, shifted), text("X")]), send("\x1bX"));
    // No text: the key alone decides.
    assert_eq!(plain(&[press(Key::B, ALT)]), send("\x1bb"));
}

#[test]
fn a_printable_key_sends_its_text_once() {
    let events = [press(Key::A, NONE), text("a"), release(Key::A, NONE)];
    assert_eq!(plain(&events), send("a"));
    let shifted = [press(Key::A, SHIFT), text("A")];
    assert_eq!(plain(&shifted), send("A"));
    assert_eq!(plain(&[press(Key::Space, NONE), text(" ")]), send(" "));
}

#[test]
fn ctrl_and_a_letter_send_a_control_code() {
    assert_eq!(plain(&[press(Key::D, CTRL)]), send([4]));
}

#[test]
fn special_keys_follow_the_cursor_mode() {
    let app = Modes {
        app_cursor: true,
        ..Modes::default()
    };
    assert_eq!(plain(&[press(Key::ArrowUp, NONE)]), send("\x1b[A"));
    assert_eq!(
        translate(&[press(Key::ArrowUp, NONE)], &app, false),
        send("\x1bOA")
    );
    assert_eq!(plain(&[press(Key::Enter, NONE)]), send("\r"));
    assert_eq!(plain(&[press(Key::F5, NONE)]), send("\x1b[15~"));
}

#[test]
fn released_keys_send_nothing() {
    assert_eq!(plain(&[release(Key::Enter, NONE)]), []);
}

#[test]
fn backspace_and_injected_text_keep_their_order() {
    // Unikey and EVKey replace a typed letter with a real Backspace and the
    // composed character.
    let events = [
        press(Key::Backspace, NONE),
        release(Key::Backspace, NONE),
        text("ệ"),
    ];
    assert_eq!(plain(&events), send("\x7fệ"));
}

#[test]
fn an_ime_commit_sends_its_text_once() {
    // As egui-winit reports Windows IME messages: the empty preedit before the
    // commit becomes `Disabled`.
    let events = [
        ime(ImeEvent::Enabled),
        ime(ImeEvent::Preedit("vie".into())),
        ime(ImeEvent::Preedit("việt".into())),
        ime(ImeEvent::Disabled),
        ime(ImeEvent::Commit("việt".into())),
        ime(ImeEvent::Disabled),
    ];
    assert_eq!(plain(&events), send("việt"));
}

#[test]
fn keys_during_composition_send_nothing() {
    let events = [
        press(Key::V, NONE),
        ime(ImeEvent::Enabled),
        ime(ImeEvent::Preedit("v".into())),
        press(Key::I, NONE),
        press(Key::Backspace, NONE),
        press(Key::Enter, NONE),
        press(Key::ArrowLeft, NONE),
        press(Key::C, CTRL),
        ime(ImeEvent::Preedit("vi".into())),
        ime(ImeEvent::Disabled),
        ime(ImeEvent::Commit("vi".into())),
        ime(ImeEvent::Disabled),
        press(Key::Enter, NONE),
    ];
    assert_eq!(plain(&events), send("vi\r"));
}

#[test]
fn composition_spans_frames() {
    let modes = Modes::default();
    let mut keyboard = Keyboard::default();
    let first = [ime(ImeEvent::Enabled), ime(ImeEvent::Preedit("a".into()))];
    assert_eq!(keyboard.translate(&first, &modes, false), []);
    assert_eq!(keyboard.preedit(), "a");
    // The key that edits the preedit comes a frame before the IME's answer.
    assert_eq!(
        keyboard.translate(&[press(Key::Backspace, NONE)], &modes, false),
        []
    );
    let ended = [ime(ImeEvent::Disabled)];
    assert_eq!(keyboard.translate(&ended, &modes, false), []);
    assert_eq!(keyboard.preedit(), "");
    assert_eq!(
        keyboard.translate(&[press(Key::Backspace, NONE)], &modes, false),
        send([0x7f])
    );
}

#[test]
fn losing_the_window_ends_a_composition() {
    let modes = Modes::default();
    let mut keyboard = Keyboard::default();
    let events = [
        ime(ImeEvent::Preedit("ơ".into())),
        Event::WindowFocused(false),
    ];
    assert_eq!(keyboard.translate(&events, &modes, false), []);
    assert_eq!(keyboard.preedit(), "");
    assert_eq!(
        keyboard.translate(&[press(Key::Enter, NONE)], &modes, false),
        send("\r")
    );
}

#[test]
fn preedit_text_is_never_sent() {
    let events = [ime(ImeEvent::Preedit("ư".into())), ime(ImeEvent::Disabled)];
    assert_eq!(plain(&events), []);
}
