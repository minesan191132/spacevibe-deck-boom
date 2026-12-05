use std::time::{Duration, Instant};

use spacevibe_deck::terminal::{
    Cell, Color, ColorScheme, Cursor, CursorShape, Engine, Modes, Snapshot,
};

fn engine(rows: u16, cols: u16) -> Engine {
    Engine::new(rows, cols, 10_000)
}

fn cell(snapshot: &Snapshot, row: usize, col: usize) -> &Cell {
    &snapshot.lines[row][col]
}

fn numbered_lines(engine: &mut Engine, count: usize) {
    let text: Vec<String> = (1..=count).map(|n| format!("line {n}")).collect();
    engine.feed(text.join("\r\n").as_bytes());
}

#[test]
fn snapshot_has_the_requested_shape_and_text() {
    let mut engine = engine(5, 20);
    engine.feed(b"hi");
    let snapshot = engine.snapshot();
    assert_eq!((snapshot.rows, snapshot.cols), (5, 20));
    assert_eq!(snapshot.lines.len(), 5);
    assert!(snapshot.lines.iter().all(|line| line.len() == 20));
    assert_eq!(snapshot.line_text(0).trim_end(), "hi");
    assert_eq!(
        snapshot.cursor,
        Some(Cursor {
            row: 0,
            col: 2,
            shape: CursorShape::Block
        })
    );
}

#[test]
fn sgr_16_256_and_rgb_colors_reach_cells() {
    let mut engine = engine(2, 40);
    engine.feed(b"\x1b[31;102ma\x1b[38;5;200;48;5;17mb\x1b[38;2;1;2;3;48;2;4;5;6mc\x1b[0md");
    let snapshot = engine.snapshot();
    let colors: Vec<(Color, Color)> = (0..4)
        .map(|col| (cell(&snapshot, 0, col).fg, cell(&snapshot, 0, col).bg))
        .collect();
    assert_eq!(
        colors,
        [
            (Color::Indexed(1), Color::Indexed(10)),
            (Color::Indexed(200), Color::Indexed(17)),
            (Color::Rgb(1, 2, 3), Color::Rgb(4, 5, 6)),
            (Color::Default, Color::Default),
        ]
    );
}

#[test]
fn sgr_attributes_reach_cells() {
    let mut engine = engine(2, 40);
    engine.feed(b"\x1b[1mb\x1b[0;3mi\x1b[0;7mv\x1b[0;2md\x1b[0;4mu\x1b[0;8mh\x1b[0;9ms");
    let snapshot = engine.snapshot();
    let attrs = |col| cell(&snapshot, 0, col).attrs;
    assert!(attrs(0).bold && !attrs(0).italic);
    assert!(attrs(1).italic && !attrs(1).bold);
    assert!(attrs(2).inverse);
    assert!(attrs(3).dim);
    assert!(attrs(4).underline);
    assert!(attrs(5).hidden);
    assert!(attrs(6).strikeout);
}

#[test]
fn wide_characters_take_a_spacer_and_combining_marks_stay_with_their_cell() {
    let mut engine = engine(2, 10);
    engine.feed("漢e\u{301}".as_bytes());
    let snapshot = engine.snapshot();
    assert_eq!(cell(&snapshot, 0, 0).c, '漢');
    assert!(cell(&snapshot, 0, 0).attrs.wide);
    assert!(cell(&snapshot, 0, 1).attrs.wide_spacer);
    assert_eq!(cell(&snapshot, 0, 2).c, 'e');
    assert_eq!(cell(&snapshot, 0, 2).zerowidth, ['\u{301}']);
    assert_eq!(snapshot.line_text(0).trim_end(), "漢e\u{301}");
}

#[test]
fn tabs_reach_cells_as_blanks() {
    let mut engine = engine(2, 20);
    engine.feed(b"a\tb");
    assert_eq!(engine.snapshot().line_text(0).trim_end(), "a       b");
}

#[test]
fn scrolling_back_shows_history_and_returns_to_the_bottom() {
    let mut engine = engine(5, 20);
    numbered_lines(&mut engine, 30);
    assert_eq!(engine.snapshot().line_text(0).trim_end(), "line 26");

    engine.scroll(100);
    let history = engine.snapshot();
    assert_eq!(history.line_text(0).trim_end(), "line 1");
    assert_eq!(history.display_offset, 25);
    assert_eq!(history.cursor, None);

    engine.scroll(-1);
    assert_eq!(engine.snapshot().line_text(0).trim_end(), "line 2");

    engine.scroll_to_bottom();
    assert_eq!(engine.snapshot().display_offset, 0);
}

#[test]
fn extreme_scroll_amounts_are_clamped() {
    let mut engine = engine(5, 20);
    numbered_lines(&mut engine, 30);
    engine.scroll(1);
    engine.scroll(i32::MAX);
    assert_eq!(engine.snapshot().display_offset, 25);
    engine.scroll(i32::MIN);
    assert_eq!(engine.snapshot().display_offset, 0);
}

#[test]
fn scrollback_is_limited() {
    let mut engine = Engine::new(5, 20, 10);
    numbered_lines(&mut engine, 30);
    engine.scroll(100);
    assert_eq!(engine.snapshot().line_text(0).trim_end(), "line 16");
}

#[test]
fn private_modes_are_reported() {
    let mut engine = engine(5, 20);
    assert_eq!(engine.modes(), Modes::default());
    engine.feed(b"\x1b[?1h\x1b[?2004h");
    assert!(engine.modes().app_cursor);
    assert!(engine.modes().bracketed_paste);
    engine.feed(b"\x1b=\x1b[?1049h");
    assert!(engine.modes().app_keypad);
    assert!(engine.modes().alt_screen);
}

#[test]
fn a_hidden_cursor_is_absent() {
    let mut engine = engine(5, 20);
    engine.feed(b"\x1b[?25l");
    assert_eq!(engine.snapshot().cursor, None);
}

#[test]
fn a_cursor_position_query_is_answered_once() {
    let mut engine = engine(5, 20);
    engine.feed(b"\x1b[6n");
    assert_eq!(engine.take_replies(), b"\x1b[1;1R");
    assert!(engine.take_replies().is_empty());
}

#[test]
fn the_title_follows_the_program() {
    let mut engine = engine(5, 20);
    assert_eq!(engine.title(), None);
    // Save the title, set one, then restore the saved one.
    engine.feed(b"\x1b[22t\x1b]0;deck\x07");
    assert_eq!(engine.title(), Some("deck".to_string()));
    engine.feed(b"\x1b[23t");
    assert_eq!(engine.title(), None);
}

#[test]
fn selection_returns_its_text_in_both_drag_directions() {
    let mut engine = engine(5, 20);
    engine.feed(b"hello world");
    assert_eq!(engine.selection_text(), None);

    engine.start_selection(0, 0);
    assert_eq!(engine.selection_text(), None, "a click selects nothing");
    engine.update_selection(0, 4);
    assert_eq!(engine.selection_text(), Some("hello".to_string()));
    let snapshot = engine.snapshot();
    assert!(cell(&snapshot, 0, 0).selected && cell(&snapshot, 0, 4).selected);
    assert!(!cell(&snapshot, 0, 5).selected);

    engine.start_selection(0, 10);
    engine.update_selection(0, 6);
    assert_eq!(engine.selection_text(), Some("world".to_string()));

    engine.clear_selection();
    assert_eq!(engine.selection_text(), None);
    assert!(!cell(&engine.snapshot(), 0, 6).selected);
}

#[test]
fn selection_coordinates_follow_the_scrolled_view() {
    let mut engine = engine(5, 20);
    numbered_lines(&mut engine, 30);
    engine.scroll(100);
    engine.start_selection(0, 0);
    engine.update_selection(0, 5);
    assert_eq!(engine.selection_text(), Some("line 1".to_string()));
    assert!(cell(&engine.snapshot(), 0, 0).selected);
}

#[test]
fn zero_and_tiny_sizes_are_clamped() {
    let mut engine = Engine::new(0, 0, 100);
    assert_eq!((engine.snapshot().rows, engine.snapshot().cols), (1, 2));
    engine.resize(10, 10);
    engine.resize(0, 0);
    assert_eq!((engine.snapshot().rows, engine.snapshot().cols), (1, 2));
    engine.feed("漢字 and more\r\n".as_bytes());
    engine.start_selection(u16::MAX, u16::MAX);
    engine.update_selection(u16::MAX, u16::MAX);
    engine.selection_text();
    engine.snapshot();
}

#[test]
fn resizing_between_chunks_of_output_does_not_panic() {
    let mut engine = engine(5, 20);
    let chunk = "漢字 a long line that has to wrap more than once \x1b[7m漢\x1b[0m\r\n";
    let sizes = [(1, 1), (0, 0), (200, 3), (3, 200), (24, 80), (2, 5)];
    for (round, &(rows, cols)) in sizes.iter().cycle().take(60).enumerate() {
        engine.feed(chunk.repeat(4).as_bytes());
        // Split an escape sequence and a multi-byte character across the resize.
        engine.feed(b"\x1b[3");
        engine.scroll(round as i32 % 7);
        engine.start_selection(0, 0);
        engine.update_selection(rows, cols);
        engine.resize(rows, cols);
        engine.feed(b"8;5;1mx");
        engine.feed(&"漢".as_bytes()[..1]);
        engine.resize(cols, rows);
        engine.feed(&"漢".as_bytes()[1..]);
        engine.selection_text();
        let snapshot = engine.snapshot();
        assert_eq!(snapshot.lines.len(), snapshot.rows as usize);
    }
}

#[test]
fn an_unterminated_synchronized_update_expires() {
    let mut engine = engine(5, 20);
    engine.feed(b"\x1b[?2026hheld");
    assert_eq!(engine.snapshot().line_text(0).trim_end(), "");
    // The emulator's own limit is 150 ms.
    std::thread::sleep(Duration::from_millis(250));
    engine.flush_expired_sync();
    assert_eq!(engine.snapshot().line_text(0).trim_end(), "held");
}

fn deck_like_colors() -> ColorScheme {
    ColorScheme {
        foreground: [0xe7, 0xe7, 0xe7],
        background: [0x0a, 0x0a, 0x0a],
        cursor: [0xc0, 0xff, 0xee],
        ..ColorScheme::default()
    }
}

#[test]
fn a_background_query_is_answered_from_the_colors() {
    let mut engine = engine(5, 20);
    engine.set_colors(deck_like_colors());
    engine.feed(b"\x1b]11;?\x1b\\");
    assert_eq!(engine.take_replies(), b"\x1b]11;rgb:0a0a/0a0a/0a0a\x1b\\");
    engine.feed(b"\x1b]10;?\x07\x1b]12;?\x07");
    assert_eq!(
        engine.take_replies(),
        b"\x1b]10;rgb:e7e7/e7e7/e7e7\x07\x1b]12;rgb:c0c0/ffff/eeee\x07"
    );
}

#[test]
fn a_palette_query_reports_the_scheme_or_the_program_override() {
    let mut engine = engine(5, 20);
    engine.set_colors(deck_like_colors());
    engine.feed(b"\x1b]4;196;?\x07");
    assert_eq!(engine.take_replies(), b"\x1b]4;196;rgb:ffff/0000/0000\x07");
    engine.feed(b"\x1b]4;196;rgb:12/34/56\x07\x1b]4;196;?\x07");
    assert_eq!(engine.take_replies(), b"\x1b]4;196;rgb:1212/3434/5656\x07");
}

#[test]
fn color_replies_keep_their_place_among_other_replies() {
    // Programs fence a colour query with a cursor report to learn whether the
    // terminal answers it.
    let mut engine = engine(5, 20);
    engine.set_colors(deck_like_colors());
    engine.feed(b"\x1b[6n\x1b]11;?\x07\x1b[6n");
    assert_eq!(
        engine.take_replies(),
        b"\x1b[1;1R\x1b]11;rgb:0a0a/0a0a/0a0a\x07\x1b[1;1R"
    );
}

#[test]
fn the_default_colors_follow_xterm() {
    let colors = ColorScheme::default();
    assert_eq!(colors.indexed(196), [255, 0, 0]);
    assert_eq!(colors.indexed(232), [8, 8, 8]);
    assert_eq!(colors.indexed(21), [0, 0, 255]);
    assert_eq!(colors.indexed(244), [128, 128, 128]);
}

#[test]
fn an_open_synchronized_update_reports_its_deadline() {
    let mut engine = engine(5, 20);
    assert_eq!(engine.sync_deadline(), None);
    engine.feed(b"\x1b[?2026h");
    let deadline = engine.sync_deadline().expect("an update is open");
    assert!(deadline > Instant::now());
    engine.feed(b"\x1b[?2026l");
    assert_eq!(engine.sync_deadline(), None);
}

#[test]
fn the_cursor_position_is_known_while_the_cursor_is_hidden() {
    let mut engine = engine(5, 20);
    engine.feed(b"ab\x1b[?25l");
    assert_eq!(engine.snapshot().cursor, None);
    assert_eq!(engine.cursor_position(), Some((0, 2)));
}
