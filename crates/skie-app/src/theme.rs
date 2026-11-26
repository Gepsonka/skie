//! Color tokens (dark theme). A light theme and runtime switching come in a later milestone.

use gpui::{Rgba, rgb};

macro_rules! colors {
    ($($name:ident = $hex:literal),* $(,)?) => {
        $(pub fn $name() -> Rgba { rgb($hex) })*
    };
}

colors! {
    bg = 0x141417,
    sidebar = 0x0e0e11,
    surface = 0x1b1b20,
    surface_hover = 0x25252c,
    border = 0x2a2a32,
    text = 0xe8e8ec,
    text_dim = 0x9b9ba8,
    text_faint = 0x6a6a77,
    accent = 0x7c5cff,
    accent_hover = 0x927aff,
    green = 0x3fb950,
    amber = 0xd29922,
    red = 0xf85149,
    gray = 0x6e7681,
}
