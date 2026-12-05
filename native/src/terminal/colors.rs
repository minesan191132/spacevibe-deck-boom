//! The colours a program sees when it asks the terminal for them.

/// Red, green, blue.
pub type Rgb = [u8; 3];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorScheme {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    /// Colours 0 to 15; 16 to 255 are fixed.
    pub ansi: [Rgb; 16],
}

/// xterm's own defaults, for an engine nobody has given a scheme yet.
impl Default for ColorScheme {
    fn default() -> ColorScheme {
        ColorScheme {
            foreground: [229, 229, 229],
            background: [0, 0, 0],
            cursor: [229, 229, 229],
            ansi: [
                [0, 0, 0],
                [205, 0, 0],
                [0, 205, 0],
                [205, 205, 0],
                [0, 0, 238],
                [205, 0, 205],
                [0, 205, 205],
                [229, 229, 229],
                [127, 127, 127],
                [255, 0, 0],
                [0, 255, 0],
                [255, 255, 0],
                [92, 92, 255],
                [255, 0, 255],
                [0, 255, 255],
                [255, 255, 255],
            ],
        }
    }
}

impl ColorScheme {
    /// A colour of the 256-colour palette: the scheme's 16, then xterm's
    /// 6x6x6 cube (16 to 231) and its grey ramp (232 to 255).
    pub fn indexed(&self, index: u8) -> Rgb {
        match index {
            0..=15 => self.ansi[usize::from(index)],
            16..=231 => {
                let cube = index - 16;
                let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
                [level(cube / 36), level(cube / 6 % 6), level(cube % 6)]
            }
            232..=255 => {
                let grey = 8 + 10 * (index - 232);
                [grey; 3]
            }
        }
    }

    /// The colour behind an OSC colour slot: 0 to 255 for the palette, then
    /// the foreground, the background and the cursor, as the emulator numbers
    /// them.
    pub(super) fn slot(&self, slot: usize) -> Rgb {
        match slot {
            0..=255 => self.indexed(slot as u8),
            257 => self.background,
            258 => self.cursor,
            _ => self.foreground,
        }
    }
}
