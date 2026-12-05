//! Deck Dark, the default theme of the Electron app: the `terminal` block of
//! `DECK_DARK_THEME` in `src/settings/built-in-themes.ts`. Colours 16 to 255
//! are xterm's cube and grey ramp.

use eframe::egui::Color32;

use crate::terminal::{Color, ColorScheme, Rgb};

const fn hex(value: u32) -> Rgb {
    [(value >> 16) as u8, (value >> 8) as u8, value as u8]
}

pub const SCHEME: ColorScheme = ColorScheme {
    foreground: hex(0xe7e7e7),
    background: hex(0x0a0a0a),
    cursor: hex(0xe7e7e7),
    ansi: [
        hex(0x202228), // black
        hex(0xef6b73), // red
        hex(0x8ccf7e), // green
        hex(0xe5c07b), // yellow
        hex(0x6f9cff), // blue
        hex(0xc792ea), // magenta
        hex(0x63c5da), // cyan
        hex(0xd8dee9), // white
        hex(0x5d6470), // bright black
        hex(0xff7a82), // bright red
        hex(0x9bdd8d), // bright green
        hex(0xf1d18a), // bright yellow
        hex(0x86adff), // bright blue
        hex(0xd5a3f3), // bright magenta
        hex(0x7bd7ea), // bright cyan
        hex(0xffffff), // bright white
    ],
};

/// The glyph colour inside the block cursor (`cursorAccent`).
pub const CURSOR_TEXT: Color32 = rgb(hex(0x0a0a0a));
/// `selectionBackground`.
pub const SELECTION: Color32 = rgb(hex(0x303030));

const fn rgb([r, g, b]: Rgb) -> Color32 {
    Color32::from_rgb(r, g, b)
}

pub fn resolve(color: Color, is_foreground: bool) -> Color32 {
    rgb(match color {
        Color::Default if is_foreground => SCHEME.foreground,
        Color::Default => SCHEME.background,
        Color::Indexed(index) => SCHEME.indexed(index),
        Color::Rgb(r, g, b) => [r, g, b],
    })
}

pub fn cursor() -> Color32 {
    rgb(SCHEME.cursor)
}

#[cfg(test)]
mod tests {
    use super::resolve;
    use crate::terminal::Color;
    use eframe::egui::Color32;

    #[test]
    fn the_cube_and_the_grey_ramp_follow_xterm() {
        let indexed = |index| resolve(Color::Indexed(index), true);
        assert_eq!(indexed(196), Color32::from_rgb(255, 0, 0));
        assert_eq!(indexed(232), Color32::from_rgb(8, 8, 8));
        assert_eq!(indexed(16), Color32::from_rgb(0, 0, 0));
        assert_eq!(indexed(231), Color32::from_rgb(255, 255, 255));
        assert_eq!(indexed(67), Color32::from_rgb(95, 135, 175));
        assert_eq!(indexed(255), Color32::from_rgb(238, 238, 238));
    }

    #[test]
    fn the_first_sixteen_and_the_defaults_are_deck_dark() {
        let rgb = Color32::from_rgb;
        assert_eq!(resolve(Color::Indexed(1), true), rgb(0xef, 0x6b, 0x73));
        assert_eq!(resolve(Color::Indexed(15), false), rgb(0xff, 0xff, 0xff));
        assert_eq!(resolve(Color::Default, true), rgb(0xe7, 0xe7, 0xe7));
        assert_eq!(resolve(Color::Default, false), rgb(0x0a, 0x0a, 0x0a));
        assert_eq!(resolve(Color::Rgb(1, 2, 3), false), rgb(1, 2, 3));
    }
}
