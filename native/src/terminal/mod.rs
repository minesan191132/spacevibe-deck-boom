//! The terminal core: an emulator ([`Engine`]) and a shell running in a PTY ([`Session`]).

mod colors;
mod engine;
mod input;
mod session;

pub use colors::{ColorScheme, Rgb};
pub use engine::{Attrs, Cell, Color, Cursor, CursorShape, Engine, Modes, Snapshot};
pub use session::{Session, SCROLLBACK_LINES};
