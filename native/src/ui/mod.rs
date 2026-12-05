//! The egui side: painting a terminal and turning egui input into bytes.

pub mod keys;
pub mod palette;
pub mod view;

use std::sync::Arc;

use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};

pub use view::{release_keyboard, terminal_view, ViewResponse};

/// Puts a system monospace font first in the monospace family, ahead of
/// egui's own, and a CJK font last for what neither covers. Both Windows
/// choices cover Vietnamese.
pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let (primary, fallback) = system_fonts();
    let monospace = fonts.families.entry(FontFamily::Monospace).or_default();
    if let Some((name, bytes)) = primary {
        monospace.insert(0, name.clone());
        fonts
            .font_data
            .insert(name, Arc::new(FontData::from_owned(bytes)));
    }
    if let Some((name, bytes)) = fallback {
        monospace.push(name.clone());
        fonts
            .font_data
            .insert(name, Arc::new(FontData::from_owned(bytes)));
    }
    ctx.set_fonts(fonts);
}

type FontFile = (String, Vec<u8>);

#[cfg(windows)]
fn system_fonts() -> (Option<FontFile>, Option<FontFile>) {
    use std::path::PathBuf;

    let system = std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("Fonts"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\Fonts"));
    // Fonts installed for one user only land here.
    let user = std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join(r"Microsoft\Windows\Fonts"));
    let first = |files: &[&str]| {
        files.iter().find_map(|file| {
            [Some(system.clone()), user.clone()]
                .into_iter()
                .flatten()
                .find_map(|folder| std::fs::read(folder.join(file)).ok())
                .map(|bytes| ((*file).to_owned(), bytes))
        })
    };
    (
        first(&["CascadiaMono.ttf", "consola.ttf"]),
        // Microsoft YaHei, Yu Gothic, Malgun Gothic, SimSun.
        first(&["msyh.ttc", "YuGothM.ttc", "malgun.ttf", "simsun.ttc"]),
    )
}

#[cfg(not(windows))]
fn system_fonts() -> (Option<FontFile>, Option<FontFile>) {
    (None, None)
}
