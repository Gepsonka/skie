//! Color tokens for the dark and light themes.
//!
//! Every token is a function (`theme::bg()`, …) that resolves against the *active* palette, so
//! call sites stay unchanged when the theme flips. The active palette is process-global and is
//! switched by [`set_dark`]; [`crate::settings::apply_appearance`] does that (and also tells
//! gpui-component, which styles inputs and scrollbars) whenever the preference or the OS
//! appearance changes.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Rgba, rgb};

static DARK: AtomicBool = AtomicBool::new(true);

pub fn is_dark() -> bool {
    DARK.load(Ordering::Relaxed)
}

pub fn set_dark(dark: bool) {
    DARK.store(dark, Ordering::Relaxed);
}

macro_rules! colors {
    ($($name:ident = $dark:literal / $light:literal),* $(,)?) => {
        $(pub fn $name() -> Rgba { rgb(if is_dark() { $dark } else { $light }) })*
    };
}

colors! {
    bg = 0x141417 / 0xf5f5f8,
    sidebar = 0x0e0e11 / 0xeaeaf0,
    surface = 0x1b1b20 / 0xffffff,
    surface_hover = 0x25252c / 0xe9e9f1,
    border = 0x2a2a32 / 0xd9d9e2,
    text = 0xe8e8ec / 0x1b1b22,
    text_dim = 0x9b9ba8 / 0x585866,
    text_faint = 0x6a6a77 / 0x7e7e8c,
    accent = 0x7c5cff / 0x6246e8,
    accent_hover = 0x927aff / 0x7a60f0,
    // Text drawn on top of `accent` (and other saturated fills) is white in both themes.
    on_accent = 0xffffff / 0xffffff,
    green = 0x3fb950 / 0x1a7f37,
    amber = 0xd29922 / 0x9a6700,
    red = 0xf85149 / 0xcf222e,
    gray = 0x6e7681 / 0x6e7681,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palettes_differ_and_switch() {
        set_dark(true);
        let dark_bg = bg();
        set_dark(false);
        let light_bg = bg();
        set_dark(true);
        assert_ne!(dark_bg, light_bg);
        assert_eq!(bg(), dark_bg);
    }
}
