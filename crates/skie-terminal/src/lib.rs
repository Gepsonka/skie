//! Interactive container terminal for Skie.
//!
//! - [`session`]: a libpod `exec` session (create, hijacked start, resize) pumped by threads.
//! - [`emulator`]: VT/xterm emulation (`alacritty_terminal`) producing a grid of coloured cells.
//! - [`keys`]: GPUI keystrokes → terminal bytes.
//! - [`view`]: the GPUI view that ties them together and paints the grid.

pub mod emulator;
pub mod keys;
pub mod session;
mod view;

pub use emulator::Palette;
pub use view::TerminalView;
