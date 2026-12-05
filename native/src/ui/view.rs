//! One terminal pane: the cell grid painted, and keyboard, mouse and input
//! method events sent to its session.

use std::sync::Arc;
use std::time::Instant;

use eframe::egui::epaint::text::Fonts;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{
    self, pos2, vec2, Color32, Context, Event, EventFilter, FontId, Galley, Id, Painter,
    PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
};

use super::keys::{Action, Keyboard};
use super::palette;
use crate::input::{encode_key, Key, Mods};
use crate::terminal::{Cell, CursorShape, Modes, Session, Snapshot};

pub const FONT_SIZE: f32 = 14.0;

/// Larger sizes than any screen needs; the session takes up to `i16::MAX`.
const MAX_ROWS: f32 = 512.0;
const MAX_COLS: f32 = 1024.0;

pub struct ViewResponse {
    /// The pane was clicked, so it should become the focused one.
    pub clicked: bool,
    pub error: Option<String>,
}

/// What a pane remembers between frames.
#[derive(Clone, Default)]
struct ViewState {
    /// Wheel movement not yet worth a whole line.
    wheel: f32,
}

/// The window has one input method, so it has one composition, whichever
/// pane is focused: a pane switch in the middle of one keeps swallowing its
/// keys, and the commit lands in the pane focused when it arrives.
fn keyboard_id() -> Id {
    Id::new("deck-terminal-keyboard")
}

/// Forgets a composition while no pane has the keyboard (the input method is
/// off then, and its closing events reach no pane).
pub fn release_keyboard(ctx: &Context) {
    ctx.data_mut(|data| data.remove::<Keyboard>(keyboard_id()));
}

/// Paints `session` in all the space `ui` has left. A `focused` pane takes the
/// keyboard and the input method.
pub fn terminal_view(ui: &mut Ui, session: &mut Session, focused: bool) -> ViewResponse {
    let font = FontId::monospace(FONT_SIZE);
    let cell = cell_size(ui, &font);
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let id = response.id;
    let mut error = None;

    let rows = (rect.height() / cell.y).floor().clamp(1.0, MAX_ROWS) as u16;
    let cols = (rect.width() / cell.x).floor().clamp(1.0, MAX_COLS) as u16;
    if let Err(failure) = session.resize(rows, cols) {
        error = Some(failure.to_string());
    }

    let mut state: ViewState = ui.data_mut(|data| data.get_temp(id)).unwrap_or_default();
    let mut preedit = String::new();

    if focused {
        // Without the filter, Tab and the arrows would move egui's focus, and
        // Enter or Space could press a focused button.
        response.request_focus();
        ui.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                id,
                EventFilter {
                    tab: true,
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    escape: true,
                },
            )
        });
        let mut keyboard: Keyboard = ui
            .data_mut(|data| data.get_temp(keyboard_id()))
            .unwrap_or_default();
        if let Err(failure) = handle_keyboard(ui, session, &mut keyboard) {
            error = Some(failure);
        }
        preedit = keyboard.preedit().to_owned();
        ui.data_mut(|data| data.insert_temp(keyboard_id(), keyboard));
    }
    if let Err(failure) = handle_mouse(ui, session, &response, rect, cell, &mut state.wheel) {
        error = Some(failure);
    }

    let (snapshot, cursor_position, sync_deadline) = {
        let engine = session.engine();
        (
            engine.snapshot(),
            engine.cursor_position(),
            engine.sync_deadline(),
        )
    };

    let painter = ui.painter_at(rect);
    let pixels_per_point = ui.ctx().pixels_per_point();
    let grid = Grid {
        // On a whole pixel, like the cell size, so that no cell edge blurs.
        origin: (rect.min.to_vec2() * pixels_per_point).round().to_pos2() / pixels_per_point,
        cell,
        pixel: 1.0 / pixels_per_point,
    };
    paint_cells(ui, &painter, &grid, &font, &snapshot, focused);

    if focused {
        // The input method is on only while the pane asks for it every frame,
        // and its window goes where the cursor is, even a hidden one: full-screen
        // programs hide the cursor and draw their own.
        let (row, col) = cursor_position.unwrap_or((snapshot.rows.saturating_sub(1), 0));
        let caret = grid.cell_rect(row, col, 1);
        ui.ctx().output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                rect: caret,
                cursor_rect: caret,
            })
        });
        if !preedit.is_empty() {
            paint_preedit(ui, &painter, &font, caret.min, &preedit);
        }
    }

    // A program that opens a synchronized update and goes quiet still gets its
    // screen shown once the update expires.
    if let Some(deadline) = sync_deadline {
        ui.ctx()
            .request_repaint_after(deadline.saturating_duration_since(Instant::now()));
    }

    ui.data_mut(|data| data.insert_temp(id, state));
    ViewResponse {
        clicked: response.clicked_by(PointerButton::Primary)
            || response.drag_started_by(PointerButton::Primary),
        error,
    }
}

/// The advance of a monospace glyph and the line height, rounded to whole
/// pixels so that cell backgrounds meet without seams.
fn cell_size(ui: &Ui, font: &FontId) -> egui::Vec2 {
    let pixels_per_point = ui.ctx().pixels_per_point();
    let snap = |points: f32| (points * pixels_per_point).round().max(1.0) / pixels_per_point;
    let (width, height) = ui.fonts(|fonts| (fonts.glyph_width(font, 'M'), fonts.row_height(font)));
    vec2(snap(width), snap(height))
}

fn handle_keyboard(ui: &Ui, session: &mut Session, keyboard: &mut Keyboard) -> Result<(), String> {
    let events = ui.input(|input| input.events.clone());
    if events.is_empty() {
        return Ok(());
    }
    let wants_copy = events.iter().any(|event| matches!(event, Event::Copy));
    let (modes, selection) = {
        let engine = session.engine();
        let selection = wants_copy.then(|| engine.selection_text()).flatten();
        (engine.modes(), selection)
    };
    let held = ui.input(|input| input.modifiers);
    let actions = keyboard.translate(&events, &modes, selection.is_some(), held);

    let mut bytes = Vec::new();
    for action in actions {
        match action {
            Action::Send(chunk) => bytes.extend(chunk),
            Action::Copy => {
                if let Some(text) = selection.clone() {
                    ui.ctx().copy_text(text);
                }
            }
            Action::ClearSelection => session.engine().clear_selection(),
        }
    }
    if bytes.is_empty() {
        return Ok(());
    }
    session.engine().scroll_to_bottom();
    // Sent after the engine lock is released: the reader needs it to drain.
    session.send(&bytes).map_err(|failure| failure.to_string())
}

fn handle_mouse(
    ui: &Ui,
    session: &mut Session,
    response: &egui::Response,
    rect: Rect,
    cell: egui::Vec2,
    wheel: &mut f32,
) -> Result<(), String> {
    let cell_at = |position: Pos2| {
        let offset = position - rect.min;
        let row = (offset.y / cell.y).floor().clamp(0.0, MAX_ROWS) as u16;
        let col = (offset.x / cell.x).floor().clamp(0.0, MAX_COLS) as u16;
        (row, col)
    };

    if response.drag_started_by(egui::PointerButton::Primary) {
        if let Some(origin) = ui.input(|input| input.pointer.press_origin()) {
            let (row, col) = cell_at(origin);
            session.engine().start_selection(row, col);
        }
    }
    if response.dragged_by(egui::PointerButton::Primary) {
        if let Some(position) = response.interact_pointer_pos() {
            let (row, col) = cell_at(position);
            session.engine().update_selection(row, col);
        }
    }
    // Only a real click: egui also reports Enter and Space on a focused
    // widget as clicks.
    if response.clicked_by(PointerButton::Primary) {
        session.engine().clear_selection();
    }

    let (delta, zooming) = ui.input(|input| (input.raw_scroll_delta.y, input.modifiers.ctrl));
    if !response.hovered() || zooming || delta == 0.0 {
        return Ok(());
    }
    *wheel += delta;
    let lines = (*wheel / cell.y).trunc();
    *wheel -= lines * cell.y;
    if lines == 0.0 {
        return Ok(());
    }
    let lines = lines as i32;
    let modes = session.engine().modes();
    if modes.alt_screen {
        // The alternate screen has no history; full-screen programs scroll
        // themselves on the arrow keys, as in xterm's alternate scroll mode.
        let key = if lines > 0 { Key::Up } else { Key::Down };
        let bytes = arrow_repeat(key, lines.unsigned_abs(), &modes);
        session.send(&bytes).map_err(|failure| failure.to_string())
    } else {
        session.engine().scroll(lines);
        Ok(())
    }
}

fn arrow_repeat(key: Key, count: u32, modes: &Modes) -> Vec<u8> {
    let one = encode_key(key, Mods::default(), modes).unwrap_or_default();
    one.repeat(count as usize)
}

struct Grid {
    origin: Pos2,
    cell: egui::Vec2,
    /// One physical pixel, in points.
    pixel: f32,
}

impl Grid {
    fn cell_rect(&self, row: u16, col: u16, width: u16) -> Rect {
        Rect::from_min_size(
            self.origin + vec2(f32::from(col) * self.cell.x, f32::from(row) * self.cell.y),
            vec2(f32::from(width) * self.cell.x, self.cell.y),
        )
    }
}

struct Look {
    fg: Color32,
    bg: Color32,
}

fn look(cell: &Cell) -> Look {
    let mut fg = palette::resolve(cell.fg, true);
    let mut bg = palette::resolve(cell.bg, false);
    if cell.attrs.inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    if cell.selected {
        bg = palette::SELECTION;
    }
    if cell.attrs.dim {
        fg = mix(fg, bg, 0.4);
    }
    Look { fg, bg }
}

fn mix(from: Color32, to: Color32, amount: f32) -> Color32 {
    let channel = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * amount) as u8;
    Color32::from_rgb(
        channel(from.r(), to.r()),
        channel(from.g(), to.g()),
        channel(from.b(), to.b()),
    )
}

fn paint_cells(
    ui: &Ui,
    painter: &Painter,
    grid: &Grid,
    font: &FontId,
    snapshot: &Snapshot,
    focused: bool,
) {
    let background = palette::resolve(crate::terminal::Color::Default, false);
    painter.rect_filled(painter.clip_rect(), 0.0, background);

    let cursor = snapshot.cursor;
    for (row, line) in snapshot.lines.iter().enumerate() {
        let row = row as u16;
        let mut glyphs = Vec::new();
        for (col, cell) in line.iter().enumerate() {
            if cell.attrs.wide_spacer {
                continue;
            }
            let col = col as u16;
            let width = if cell.attrs.wide { 2 } else { 1 };
            let rect = grid.cell_rect(row, col, width);
            let mut look = look(cell);

            let block_cursor = focused
                && cursor.is_some_and(|cursor| {
                    cursor.row == row && cursor.col == col && cursor.shape == CursorShape::Block
                });
            if block_cursor {
                look = Look {
                    fg: palette::CURSOR_TEXT,
                    bg: palette::cursor(),
                };
            }
            if look.bg != background {
                painter.rect_filled(rect, 0.0, look.bg);
            }
            if !cell.attrs.hidden && (cell.c != ' ' || !cell.zerowidth.is_empty()) {
                glyphs.push((rect.min, cell, look.fg));
            }
            let line_at = |y: f32| {
                painter.hline(rect.x_range(), y, Stroke::new(grid.pixel, look.fg));
            };
            if cell.attrs.underline && !cell.attrs.hidden {
                line_at(rect.bottom() - grid.pixel * 1.5);
            }
            if cell.attrs.strikeout && !cell.attrs.hidden {
                line_at(rect.center().y);
            }
        }
        paint_glyphs(ui, painter, grid, font, &glyphs);
    }

    if let Some(cursor) = cursor {
        let wide = snapshot
            .lines
            .get(usize::from(cursor.row))
            .and_then(|line| line.get(usize::from(cursor.col)))
            .is_some_and(|cell| cell.attrs.wide);
        let rect = grid.cell_rect(cursor.row, cursor.col, if wide { 2 } else { 1 });
        let color = palette::cursor();
        let thick = (2.0 * grid.pixel).max(1.0);
        match cursor.shape {
            CursorShape::Block if focused => {}
            CursorShape::Block | CursorShape::HollowBlock => {
                painter.rect_stroke(
                    rect.shrink(grid.pixel / 2.0),
                    0.0,
                    Stroke::new(grid.pixel, color),
                    StrokeKind::Middle,
                );
            }
            CursorShape::Underline => {
                let bar = Rect::from_min_max(pos2(rect.left(), rect.bottom() - thick), rect.max);
                painter.rect_filled(bar, 0.0, color);
            }
            CursorShape::Beam => {
                let bar = Rect::from_min_max(rect.min, pos2(rect.left() + thick, rect.bottom()));
                painter.rect_filled(bar, 0.0, color);
            }
        }
    }
}

/// Each cell's glyph is laid out on its own and placed at the cell's origin,
/// so that a fallback font with other widths cannot push the rest of the row
/// off the grid.
fn paint_glyphs(
    ui: &Ui,
    painter: &Painter,
    grid: &Grid,
    font: &FontId,
    glyphs: &[(Pos2, &Cell, Color32)],
) {
    if glyphs.is_empty() {
        return;
    }
    let mut galleys: Vec<(Pos2, Arc<Galley>, Color32, bool)> = Vec::with_capacity(glyphs.len());
    ui.fonts(|fonts| {
        for &(origin, cell, color) in glyphs {
            // A combining mark with no advance (Cascadia Mono's) draws back
            // over the character before it, so it is laid out with that
            // character. One with a full advance (Consolas') is drawn on its
            // own at the cell's origin, where its outline sits.
            let mut text = String::from(cell.c);
            let mut separate = Vec::new();
            for &mark in &cell.zerowidth {
                if fonts.glyph_width(font, mark) < grid.cell.x / 2.0 {
                    text.push(mark);
                } else {
                    separate.push(mark);
                }
            }
            galleys.push((
                origin,
                layout(fonts, text, font, color, cell.attrs.italic),
                color,
                cell.attrs.bold,
            ));
            for mark in separate {
                let galley = layout(fonts, mark.into(), font, color, cell.attrs.italic);
                galleys.push((origin, galley, color, cell.attrs.bold));
            }
        }
    });
    for (origin, galley, color, bold) in galleys {
        // There is no bold face loaded; a second pass one pixel over thickens
        // the strokes instead.
        if bold {
            painter.galley(origin + vec2(grid.pixel, 0.0), galley.clone(), color);
        }
        painter.galley(origin, galley, color);
    }
}

/// One cell's text. epaint slants italic glyphs itself; the galley still
/// starts at the cell origin, so the grid stays aligned.
fn layout(fonts: &Fonts, text: String, font: &FontId, color: Color32, italic: bool) -> Arc<Galley> {
    if !italic {
        return fonts.layout_no_wrap(text, font.clone(), color);
    }
    let format = TextFormat {
        font_id: font.clone(),
        color,
        italics: true,
        ..TextFormat::default()
    };
    fonts.layout_job(LayoutJob::single_section(text, format))
}

/// The text an input method is composing, drawn over the cells from the
/// cursor on and underlined, as it would read once committed.
fn paint_preedit(ui: &Ui, painter: &Painter, font: &FontId, at: Pos2, text: &str) {
    let color = palette::resolve(crate::terminal::Color::Default, true);
    let galley = ui.fonts(|fonts| fonts.layout_no_wrap(text.to_owned(), font.clone(), color));
    let rect = Rect::from_min_size(at, galley.size());
    painter.rect_filled(
        rect,
        0.0,
        palette::resolve(crate::terminal::Color::Default, false),
    );
    painter.galley(at, galley, color);
    painter.hline(
        rect.x_range(),
        rect.bottom() - 1.0,
        Stroke::new(1.0_f32, color),
    );
}
