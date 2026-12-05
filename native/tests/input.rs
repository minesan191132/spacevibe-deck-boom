use spacevibe_deck::input::{encode_key, encode_paste, Key, Mods};
use spacevibe_deck::terminal::Modes;

const NONE: Mods = Mods {
    ctrl: false,
    alt: false,
    shift: false,
};
const SHIFT: Mods = Mods {
    shift: true,
    ..NONE
};
const ALT: Mods = Mods { alt: true, ..NONE };
const CTRL: Mods = Mods { ctrl: true, ..NONE };
const ALT_SHIFT: Mods = Mods { shift: true, ..ALT };
const CTRL_SHIFT: Mods = Mods {
    shift: true,
    ..CTRL
};
const CTRL_ALT: Mods = Mods { alt: true, ..CTRL };
const ALL: Mods = Mods {
    ctrl: true,
    alt: true,
    shift: true,
};

/// Checks the bytes for one key with the terminal in its default modes.
#[track_caller]
fn sends(key: Key, mods: Mods, expected: &str) {
    sends_in(&Modes::default(), key, mods, expected);
}

#[track_caller]
fn sends_in(modes: &Modes, key: Key, mods: Mods, expected: &str) {
    let bytes = encode_key(key, mods, modes);
    assert_eq!(
        bytes.as_deref().map(String::from_utf8_lossy).as_deref(),
        Some(expected),
        "{key:?} {mods:?}"
    );
}

#[track_caller]
fn sends_nothing(key: Key, mods: Mods) {
    assert_eq!(
        encode_key(key, mods, &Modes::default()),
        None,
        "{key:?} {mods:?}"
    );
}

fn app_cursor() -> Modes {
    Modes {
        app_cursor: true,
        ..Modes::default()
    }
}

#[test]
fn arrows_home_and_end_use_csi() {
    sends(Key::Up, NONE, "\x1b[A");
    sends(Key::Down, NONE, "\x1b[B");
    sends(Key::Right, NONE, "\x1b[C");
    sends(Key::Left, NONE, "\x1b[D");
    sends(Key::Home, NONE, "\x1b[H");
    sends(Key::End, NONE, "\x1b[F");
}

#[test]
fn app_cursor_mode_switches_arrows_home_and_end_to_ss3() {
    let modes = app_cursor();
    sends_in(&modes, Key::Up, NONE, "\x1bOA");
    sends_in(&modes, Key::Down, NONE, "\x1bOB");
    sends_in(&modes, Key::Right, NONE, "\x1bOC");
    sends_in(&modes, Key::Left, NONE, "\x1bOD");
    sends_in(&modes, Key::Home, NONE, "\x1bOH");
    sends_in(&modes, Key::End, NONE, "\x1bOF");
}

#[test]
fn modified_arrows_carry_the_modifier_in_either_cursor_mode() {
    sends(Key::Up, SHIFT, "\x1b[1;2A");
    sends(Key::Up, ALT, "\x1b[1;3A");
    sends(Key::Up, ALT_SHIFT, "\x1b[1;4A");
    sends(Key::Up, CTRL, "\x1b[1;5A");
    sends(Key::Down, CTRL_SHIFT, "\x1b[1;6B");
    sends(Key::Right, CTRL_ALT, "\x1b[1;7C");
    sends(Key::Left, ALL, "\x1b[1;8D");
    sends(Key::Home, CTRL, "\x1b[1;5H");
    sends(Key::End, SHIFT, "\x1b[1;2F");
    sends_in(&app_cursor(), Key::Up, CTRL, "\x1b[1;5A");
    sends_in(&app_cursor(), Key::End, ALT, "\x1b[1;3F");
}

#[test]
fn editing_keys_use_numbered_csi() {
    sends(Key::Insert, NONE, "\x1b[2~");
    sends(Key::Delete, NONE, "\x1b[3~");
    sends(Key::PageUp, NONE, "\x1b[5~");
    sends(Key::PageDown, NONE, "\x1b[6~");
    sends(Key::Delete, CTRL, "\x1b[3;5~");
    sends(Key::Delete, ALT, "\x1b[3;3~");
    sends(Key::Insert, SHIFT, "\x1b[2;2~");
    sends(Key::PageUp, CTRL, "\x1b[5;5~");
    sends(Key::PageDown, ALT_SHIFT, "\x1b[6;4~");
    sends_in(&app_cursor(), Key::Delete, NONE, "\x1b[3~");
}

#[test]
fn function_keys_one_to_four_use_ss3_until_modified() {
    sends(Key::F(1), NONE, "\x1bOP");
    sends(Key::F(2), NONE, "\x1bOQ");
    sends(Key::F(3), NONE, "\x1bOR");
    sends(Key::F(4), NONE, "\x1bOS");
    sends(Key::F(1), SHIFT, "\x1b[1;2P");
    sends(Key::F(4), CTRL, "\x1b[1;5S");
}

#[test]
fn function_keys_five_to_twelve_use_numbered_csi() {
    let numbers = [15, 17, 18, 19, 20, 21, 23, 24];
    for (n, number) in (5..=12).zip(numbers) {
        sends(Key::F(n), NONE, &format!("\x1b[{number}~"));
        sends(Key::F(n), CTRL, &format!("\x1b[{number};5~"));
    }
}

#[test]
fn function_keys_outside_one_to_twelve_send_nothing() {
    sends_nothing(Key::F(0), NONE);
    sends_nothing(Key::F(13), NONE);
    sends_nothing(Key::F(255), CTRL);
}

#[test]
fn enter_tab_and_escape() {
    sends(Key::Enter, NONE, "\r");
    sends(Key::Enter, SHIFT, "\r");
    sends(Key::Enter, ALT, "\x1b\r");
    sends(Key::Tab, NONE, "\t");
    sends(Key::Tab, SHIFT, "\x1b[Z");
    sends(Key::Tab, ALT, "\x1b\t");
    sends(Key::Escape, NONE, "\x1b");
    sends(Key::Escape, ALT, "\x1b\x1b");
}

#[test]
fn backspace() {
    sends(Key::Backspace, NONE, "\x7f");
    sends(Key::Backspace, SHIFT, "\x7f");
    sends(Key::Backspace, CTRL, "\x08");
    sends(Key::Backspace, ALT, "\x1b\x7f");
    sends(Key::Backspace, CTRL_ALT, "\x1b\x08");
}

#[test]
fn control_letters_are_bytes_one_to_twenty_six() {
    for (byte, letter) in (1u8..=26).zip('a'..='z') {
        for key in [Key::Char(letter), Key::Char(letter.to_ascii_uppercase())] {
            assert_eq!(
                encode_key(key, CTRL, &Modes::default()),
                Some(vec![byte]),
                "{key:?}"
            );
        }
    }
    sends(Key::Char('c'), CTRL_SHIFT, "\x03");
    sends(Key::Char('b'), CTRL_ALT, "\x1b\x02");
}

#[test]
fn control_space_and_punctuation() {
    sends(Key::Space, CTRL, "\0");
    sends(Key::Char(' '), CTRL, "\0");
    sends(Key::Char('['), CTRL, "\x1b");
    sends(Key::Char('\\'), CTRL, "\x1c");
    sends(Key::Char(']'), CTRL, "\x1d");
    sends(Key::Char('@'), CTRL, "\0");
    sends(Key::Char('^'), CTRL, "\x1e");
    sends(Key::Char('_'), CTRL, "\x1f");
    sends(Key::Char('/'), CTRL, "\x1f");
    sends(Key::Char('?'), CTRL, "\x7f");
    sends(Key::Char('_'), CTRL_ALT, "\x1b\x1f");
    sends_nothing(Key::Char('é'), CTRL);
}

#[test]
fn control_digits_follow_xterm() {
    let codes = [
        ('2', "\0"),
        ('3', "\x1b"),
        ('4', "\x1c"),
        ('5', "\x1d"),
        ('6', "\x1e"),
        ('7', "\x1f"),
        ('8', "\x7f"),
        // xterm has no control code for these and sends the digit.
        ('1', "1"),
        ('9', "9"),
        ('0', "0"),
    ];
    for (digit, expected) in codes {
        sends(Key::Char(digit), CTRL, expected);
    }
}

#[test]
fn alt_prefixes_the_character_with_escape() {
    sends(Key::Char('b'), ALT, "\x1bb");
    sends(Key::Char('b'), ALT_SHIFT, "\x1bB");
    sends(Key::Char('B'), ALT_SHIFT, "\x1bB");
    sends(Key::Char('.'), ALT, "\x1b.");
    sends(Key::Char('é'), ALT, "\x1bé");
    sends(Key::Space, ALT, "\x1b ");
    sends(Key::Space, CTRL_ALT, "\x1b\0");
}

#[test]
fn printable_keys_are_left_to_text_input() {
    for key in [
        Key::Char('a'),
        Key::Char('['),
        Key::Char('é'),
        Key::Char(' '),
        Key::Space,
    ] {
        sends_nothing(key, NONE);
        sends_nothing(key, SHIFT);
    }
}

fn paste(text: &str, bracketed: bool) -> String {
    String::from_utf8(encode_paste(text, bracketed)).unwrap()
}

/// What the program receives between the brackets.
#[track_caller]
fn pasted_body(text: &str) -> String {
    let sent = paste(text, true);
    let body = sent
        .strip_prefix("\x1b[200~")
        .and_then(|rest| rest.strip_suffix("\x1b[201~"))
        .unwrap_or_else(|| panic!("not bracketed: {sent:?}"));
    assert!(!body.contains("\x1b[201~"), "paste escapes: {body:?}");
    body.to_string()
}

#[test]
fn paste_sends_every_line_break_as_carriage_return() {
    let text = "one\r\ntwo\nthree\rfour\n\nfive é";
    let expected = "one\rtwo\rthree\rfour\r\rfive é";
    assert_eq!(paste(text, false), expected);
    assert_eq!(pasted_body(text), expected);
}

#[test]
fn bracketed_paste_wraps_even_an_empty_string() {
    assert_eq!(paste("ls", true), "\x1b[200~ls\x1b[201~");
    assert_eq!(paste("", true), "\x1b[200~\x1b[201~");
    assert_eq!(paste("", false), "");
}

#[test]
fn unbracketed_paste_keeps_escape_sequences() {
    assert_eq!(paste("a\x1b[201~b", false), "a\x1b[201~b");
}

#[test]
fn bracketed_paste_drops_an_embedded_end_marker() {
    assert_eq!(pasted_body("a\x1b[201~rm -rf /\n"), "arm -rf /\r");
    assert_eq!(pasted_body("\x1b[201~\x1b[201~"), "");
    // Other sequences, and an unfinished marker, are the program's business.
    assert_eq!(
        pasted_body("\x1b[200~\x1b[31m\x1b[201"),
        "\x1b[200~\x1b[31m\x1b[201"
    );
}

#[test]
fn an_end_marker_cannot_re_form_from_nested_fragments() {
    assert_eq!(pasted_body("a\x1b[20\x1b[201~1~b"), "ab");
    assert_eq!(pasted_body("a\x1b[\x1b[201~201~b"), "ab");
    assert_eq!(pasted_body("a\x1b\x1b[201~[201~b"), "ab");
}

#[test]
fn deeply_nested_end_markers_are_all_removed() {
    // Quadratic removal would take minutes at this depth.
    let depth = 200_000;
    let text = format!("{}{}", "\x1b[20".repeat(depth), "1~".repeat(depth));
    assert_eq!(pasted_body(&text), "");
}
