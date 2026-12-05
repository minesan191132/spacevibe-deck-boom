//! The terminal emulator: bytes from a program in, a grid of cells out.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell as GridCell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode, MIN_COLUMNS, MIN_SCREEN_LINES};
use alacritty_terminal::vte::ansi;

use super::ColorScheme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Color {
    /// The theme's foreground or background, depending on where it is used.
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attrs {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub hidden: bool,
    pub strikeout: bool,
    /// The first of the two cells a wide character covers.
    pub wide: bool,
    /// The second of them, which draws nothing.
    pub wide_spacer: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub c: char,
    pub zerowidth: Vec<char>,
    pub fg: Color,
    pub bg: Color,
    pub attrs: Attrs,
    pub selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
    HollowBlock,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    pub shape: CursorShape,
}

/// The visible part of the terminal at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub rows: u16,
    pub cols: u16,
    pub lines: Vec<Vec<Cell>>,
    /// `None` when the program hides it or the view is scrolled away from it.
    pub cursor: Option<Cursor>,
    /// How many lines the view is scrolled into history.
    pub display_offset: usize,
}

impl Snapshot {
    /// The text of one visible row, padded with blanks to the full width.
    pub fn line_text(&self, row: usize) -> String {
        let mut text = String::new();
        for cell in self.lines.get(row).into_iter().flatten() {
            if !cell.attrs.wide_spacer {
                text.push(cell.c);
                text.extend(&cell.zerowidth);
            }
        }
        text
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub bracketed_paste: bool,
    pub alt_screen: bool,
}

type ColorReply = Arc<dyn Fn(ansi::Rgb) -> String + Send + Sync>;

/// A colour query waiting for its answer: where in `replies` the answer goes,
/// the colour slot asked about, and how to word the reply.
struct ColorRequest {
    at: usize,
    slot: usize,
    reply: ColorReply,
}

#[derive(Default)]
struct Outbox {
    replies: Vec<u8>,
    color_requests: Vec<ColorRequest>,
    title: Option<String>,
}

/// Collects what the emulator reports back while it parses.
#[derive(Clone, Default)]
struct Listener(Arc<Mutex<Outbox>>);

impl Listener {
    fn outbox(&self) -> MutexGuard<'_, Outbox> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => self.outbox().replies.extend_from_slice(text.as_bytes()),
            Event::Title(title) => self.outbox().title = Some(title),
            Event::ResetTitle => self.outbox().title = None,
            // The listener cannot see the emulator, which knows whether the
            // program has set the colour itself, so the answer is written
            // after parsing, in the place the query had.
            Event::ColorRequest(slot, reply) => {
                let mut outbox = self.outbox();
                let at = outbox.replies.len();
                outbox.color_requests.push(ColorRequest { at, slot, reply });
            }
            _ => {}
        }
    }
}

pub struct Engine {
    term: Term<Listener>,
    parser: ansi::Processor,
    listener: Listener,
    colors: ColorScheme,
}

/// The visible size, as the emulator asks for it.
struct GridSize {
    lines: usize,
    columns: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.lines
    }

    fn screen_lines(&self) -> usize {
        self.lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

fn grid_size(rows: u16, cols: u16) -> GridSize {
    GridSize {
        lines: usize::from(rows).max(MIN_SCREEN_LINES),
        columns: usize::from(cols).max(MIN_COLUMNS),
    }
}

impl Engine {
    pub fn new(rows: u16, cols: u16, scrollback: usize) -> Engine {
        let listener = Listener::default();
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        Engine {
            term: Term::new(config, &grid_size(rows, cols), listener.clone()),
            parser: ansi::Processor::new(),
            listener,
            colors: ColorScheme::default(),
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.flush_expired_sync();
        self.parser.advance(&mut self.term, bytes);
        self.answer_color_requests();
    }

    fn answer_color_requests(&mut self) {
        let mut outbox = self.listener.outbox();
        let requests = std::mem::take(&mut outbox.color_requests);
        // From the last, so that every earlier position stays valid.
        for request in requests.into_iter().rev() {
            let set_by_program = self.term.colors()[request.slot];
            let [r, g, b] = set_by_program
                .map(|rgb| [rgb.r, rgb.g, rgb.b])
                .unwrap_or_else(|| self.colors.slot(request.slot));
            let answer = (request.reply)(ansi::Rgb { r, g, b });
            outbox
                .replies
                .splice(request.at..request.at, answer.into_bytes());
        }
    }

    /// Applies a synchronized update (`ESC[?2026h`) that the program never
    /// ended. The parser holds such output back and does not watch the clock
    /// itself.
    pub fn flush_expired_sync(&mut self) {
        let deadline = self.parser.sync_timeout().sync_timeout();
        if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
            self.parser.stop_sync(&mut self.term);
            self.answer_color_requests();
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.term.resize(grid_size(rows, cols));
    }

    pub fn snapshot(&self) -> Snapshot {
        let content = self.term.renderable_content();
        let grid = self.term.grid();
        let (rows, cols) = (grid.screen_lines(), grid.columns());
        let offset = content.display_offset as i32;
        let lines = (0..rows)
            .map(|row| {
                let line = Line(row as i32 - offset);
                (0..cols)
                    .map(|col| {
                        let point = Point::new(line, Column(col));
                        cell(&grid[point], point, content.selection)
                    })
                    .collect()
            })
            .collect();

        let cursor_row = content.cursor.point.line.0 + offset;
        let cursor = cursor_shape(content.cursor.shape)
            .filter(|_| (0..rows as i32).contains(&cursor_row))
            .map(|shape| Cursor {
                row: cursor_row as u16,
                col: content.cursor.point.column.0 as u16,
                shape,
            });

        Snapshot {
            rows: rows as u16,
            cols: cols as u16,
            lines,
            cursor,
            display_offset: content.display_offset,
        }
    }

    pub fn modes(&self) -> Modes {
        let mode = self.term.mode();
        Modes {
            app_cursor: mode.contains(TermMode::APP_CURSOR),
            app_keypad: mode.contains(TermMode::APP_KEYPAD),
            bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
            alt_screen: mode.contains(TermMode::ALT_SCREEN),
        }
    }

    /// Moves the view; positive goes into history.
    pub fn scroll(&mut self, lines: i32) {
        // The grid adds the delta to its offset, so an unbounded one overflows.
        let history = self.term.grid().history_size() as i32;
        self.term
            .scroll_display(Scroll::Delta(lines.clamp(-history, history)));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// Anchors a selection at a visible cell. Nothing is selected until
    /// [`Engine::update_selection`] names the other end.
    pub fn start_selection(&mut self, row: u16, col: u16) {
        let point = self.visible_point(row, col);
        self.term.selection = Some(Selection::new(SelectionType::Simple, point, Side::Left));
    }

    /// Extends the selection to a visible cell, both end cells included.
    pub fn update_selection(&mut self, row: u16, col: u16) {
        let point = self.visible_point(row, col);
        if let Some(selection) = self.term.selection.as_mut() {
            selection.update(point, Side::Right);
            selection.include_all();
        }
    }

    pub fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    pub fn selection_text(&self) -> Option<String> {
        self.term
            .selection_to_string()
            .filter(|text| !text.is_empty())
    }

    /// Bytes the emulator owes the program, such as cursor position reports.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.listener.outbox().replies)
    }

    pub fn title(&self) -> Option<String> {
        self.listener.outbox().title.clone()
    }

    /// The colours reported to programs that ask for them (OSC 4, 10, 11, 12).
    pub fn set_colors(&mut self, colors: ColorScheme) {
        self.colors = colors;
    }

    /// When an open synchronized update will be applied even if the program
    /// never ends it; see [`Engine::flush_expired_sync`].
    pub fn sync_deadline(&self) -> Option<Instant> {
        self.parser.sync_timeout().sync_timeout()
    }

    /// The visible cell the cursor is in, shown or not; `None` when the view
    /// is scrolled away from it. An input method places its window here.
    pub fn cursor_position(&self) -> Option<(u16, u16)> {
        let grid = self.term.grid();
        let point = grid.cursor.point;
        let row = point.line.0 + grid.display_offset() as i32;
        (0..grid.screen_lines() as i32)
            .contains(&row)
            .then_some((row as u16, point.column.0 as u16))
    }

    fn visible_point(&self, row: u16, col: u16) -> Point {
        let grid = self.term.grid();
        let row = usize::from(row).min(grid.screen_lines() - 1);
        let col = usize::from(col).min(grid.columns() - 1);
        Point::new(Line(row as i32 - grid.display_offset() as i32), Column(col))
    }
}

fn cell(source: &GridCell, point: Point, selection: Option<SelectionRange>) -> Cell {
    let has = |flags| source.flags.intersects(flags);
    let attrs = Attrs {
        bold: has(Flags::BOLD),
        dim: has(Flags::DIM),
        italic: has(Flags::ITALIC),
        underline: has(Flags::ALL_UNDERLINES),
        inverse: has(Flags::INVERSE),
        hidden: has(Flags::HIDDEN),
        strikeout: has(Flags::STRIKEOUT),
        wide: has(Flags::WIDE_CHAR),
        wide_spacer: has(Flags::WIDE_CHAR_SPACER),
    };
    // Both halves of a wide character highlight together.
    let selected = selection.is_some_and(|range| {
        let column = point.column.0;
        range.contains(point)
            || (attrs.wide && range.contains(Point::new(point.line, Column(column + 1))))
            || (attrs.wide_spacer
                && column > 0
                && range.contains(Point::new(point.line, Column(column - 1))))
    });
    Cell {
        // The grid keeps the tab itself where one was typed.
        c: if source.c == '\t' { ' ' } else { source.c },
        zerowidth: source.zerowidth().map(<[char]>::to_vec).unwrap_or_default(),
        fg: color(source.fg),
        bg: color(source.bg),
        attrs,
        selected,
    }
}

fn color(color: ansi::Color) -> Color {
    match color {
        // Named colors past the 16 ANSI ones are the theme's own.
        ansi::Color::Named(named) => match u8::try_from(named as usize) {
            Ok(index) if index < 16 => Color::Indexed(index),
            _ => Color::Default,
        },
        ansi::Color::Indexed(index) => Color::Indexed(index),
        ansi::Color::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
    }
}

fn cursor_shape(shape: ansi::CursorShape) -> Option<CursorShape> {
    match shape {
        ansi::CursorShape::Block => Some(CursorShape::Block),
        ansi::CursorShape::Underline => Some(CursorShape::Underline),
        ansi::CursorShape::Beam => Some(CursorShape::Beam),
        ansi::CursorShape::HollowBlock => Some(CursorShape::HollowBlock),
        ansi::CursorShape::Hidden => None,
    }
}
