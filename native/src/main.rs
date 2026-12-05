#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use eframe::egui::{self, ViewportCommand};
use spacevibe_deck::terminal::Session;
use spacevibe_deck::ui::{self, palette, terminal_view};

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
                pane.engine().set_colors(palette::SCHEME);
                self.active = self.panes.len();
                self.panes.push(pane);
                self.error = None;
            }
            Err(error) => self.error = Some(format!("Could not open terminal: {error}")),
        }
    }
}

fn label(index: usize, pane: &Session) -> String {
    let mut label = format!("Terminal {}", index + 1);
    if let Some(title) = pane.engine().title().filter(|title| !title.is_empty()) {
        label = format!("{label}: {title}");
    }
    if pane.has_exited() {
        label.push_str(" (exited)");
    }
    label
}

impl eframe::App for Deck {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) && !self.exiting && !self.panes.is_empty()
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.confirm_exit = true;
        }
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("New terminal").clicked() {
                    self.open(ctx);
                }
                if let Some(error) = &self.error {
                    ui.label(error);
                }
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            let count = self.panes.len();
            if count == 0 {
                return;
            }
            let keyboard_free = !self.confirm_exit;
            if !keyboard_free {
                ui::release_keyboard(ctx);
            }
            ui.columns(count, |columns| {
                for (index, (ui, pane)) in columns.iter_mut().zip(&mut self.panes).enumerate() {
                    if ui
                        .selectable_label(index == self.active, label(index, pane))
                        .clicked()
                    {
                        self.active = index;
                    }
                    let focused = keyboard_free && index == self.active;
                    let response = terminal_view(ui, pane, focused);
                    if response.clicked {
                        self.active = index;
                    }
                    if let Some(error) = response.error {
                        self.error = Some(error);
                    }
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
        }
    }
}

impl Drop for Deck {
    /// Each session may take seconds to stop its shell, so they stop together.
    fn drop(&mut self) {
        let panes = std::mem::take(&mut self.panes);
        std::thread::scope(|scope| {
            for pane in panes {
                scope.spawn(move || drop(pane));
            }
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("SpaceVibe Deck")
            .with_inner_size([1100.0, 700.0]),
        ..Default::default()
    };
    eframe::run_native(
        "SpaceVibe Deck",
        options,
        Box::new(|cc| {
            // The terminal colours are Deck Dark's, so the chrome around them is dark too.
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            // Ctrl+Minus is Ctrl+_ to a program (undo in Claude Code), so egui
            // must not take it, or Ctrl+Plus, for zooming.
            cc.egui_ctx
                .options_mut(|options| options.zoom_with_keyboard = false);
            ui::install_fonts(&cc.egui_ctx);
            let mut deck = Deck::default();
            deck.open(&cc.egui_ctx);
            Ok(Box::new(deck))
        }),
    )
}
