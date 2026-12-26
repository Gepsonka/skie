//! Interactive container terminal for Skie.
//!
//! - [`session`]: a libpod `exec` session (create, hijacked start, resize) or an attached main
//!   process, pumped by threads.
//! - [`emulator`]: VT/xterm emulation (`alacritty_terminal`) producing a grid of coloured cells.
//! - [`keys`]: GPUI keystrokes → terminal bytes.
//! - `view`: the GPUI view that ties them together and paints the grid.

pub mod emulator;
pub mod keys;
pub mod session;
mod view;

pub use emulator::Palette;

/// The monospace font used for terminals, logs and code: a font that ships with each platform,
/// because a missing family silently falls back to a proportional one and breaks the cell grid.
pub const MONO_FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};
pub use session::Program;
pub use view::{Source, TerminalView};
