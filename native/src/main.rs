#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use eframe::egui::{self, Event, Key, ViewportCommand};
use spacevibe_deck::terminal::Session;

fn contents(session: &Session) -> String {
    let snapshot = session.engine().snapshot();
    (0..snapshot.lines.len())
        .map(|row| snapshot.line_text(row))
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Default)]
struct Deck {
    panes: Vec<Session>,
    active: usize,
    error: Option<String>,
    confirm_exit: bool,
    exiting: bool,
}

impl Deck {
    fn open(&mut self, ctx: &egui::Context) {
        let repaint = ctx.clone();
        match Session::spawn(24, 80, move || repaint.request_repaint()) {
            Ok(pane) => {
                self.active = self.panes.len();
                self.panes.push(pane);
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Could not open terminal: {error}")),
        }
    }
}

fn input_bytes(event: &Event) -> Option<Vec<u8>> {
    match event {
        Event::Text(text) | Event::Paste(text) => Some(text.as_bytes().to_vec()),
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => {
            if modifiers.ctrl {
                let name = key.name().as_bytes();
                if name.len() == 1 && name[0].is_ascii_alphabetic() {
                    return Some(vec![name[0].to_ascii_uppercase() - b'A' + 1]);
                }
            }
            let bytes: &[u8] = match key {
                Key::Enter => b"\r",
                Key::Backspace => b"\x7f",
                Key::Tab => b"\t",
                Key::Escape => b"\x1b",
                Key::ArrowUp => b"\x1b[A",
                Key::ArrowDown => b"\x1b[B",
                Key::ArrowRight => b"\x1b[C",
                Key::ArrowLeft => b"\x1b[D",
                Key::Delete => b"\x1b[3~",
                _ => return None,
            };
            Some(bytes.to_vec())
        }
        _ => None,
    }
}

impl eframe::App for Deck {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.exiting && !self.panes.is_empty()
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.confirm_exit = true;
        }
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            if ui.button("New terminal").clicked() {
                self.open(ctx);
            }
            if let Some(error) = &self.error {
                ui.label(error);
            }
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            let count = self.panes.len();
            if count == 0 {
                return;
            }
            ui.columns(count, |columns| {
                for (index, (ui, pane)) in columns.iter_mut().zip(&mut self.panes).enumerate() {
                    if ui
                        .selectable_label(index == self.active, format!("Terminal {}", index + 1))
                        .clicked()
                    {
                        self.active = index;
                    }
                    let font = egui::FontId::monospace(14.0);
                    let cell = ui
                        .painter()
                        .layout_no_wrap("M".into(), font.clone(), ui.visuals().text_color())
                        .size();
                    let (rect, response) =
                        ui.allocate_exact_size(ui.available_size(), egui::Sense::click());
                    if response.clicked() {
                        self.active = index;
                    }
                    let rows = (rect.height() / cell.y).clamp(1., 512.) as u16;
                    let cols = (rect.width() / cell.x).clamp(1., 1024.) as u16;
                    if let Err(error) = pane.resize(rows, cols) {
                        self.error = Some(error.to_string());
                    }
                    ui.painter().with_clip_rect(rect).text(
                        rect.min,
                        egui::Align2::LEFT_TOP,
                        contents(pane),
                        font,
                        ui.visuals().text_color(),
                    );
                }
            });
        });
        if self.confirm_exit {
            egui::Window::new("Close all terminal sessions?")
                .collapsible(false)
                .show(ctx, |ui| {
                    if ui.button("Keep open").clicked() {
                        self.confirm_exit = false;
                    }
                    if ui.button("Close sessions and quit").clicked() {
                        self.exiting = true;
                        ctx.send_viewport_cmd(ViewportCommand::Close);
                    }
                });
        } else if let Some(pane) = self.panes.get(self.active) {
            // Collected first: sending must not happen under egui's input lock.
            let input: Vec<Vec<u8>> =
                ctx.input(|input| input.events.iter().filter_map(input_bytes).collect());
            for bytes in input {
                if let Err(error) = pane.send(&bytes) {
                    self.error = Some(error.to_string());
                    break;
                }
            }
        }
    }
}

fn main() -> eframe::Result {
    eframe::run_native(
        "SpaceVibe Deck",
        eframe::NativeOptions::default(),
        Box::new(|cc| {
            let mut deck = Deck::default();
            deck.open(&cc.egui_ctx);
            Ok(Box::new(deck))
        }),
    )
}
