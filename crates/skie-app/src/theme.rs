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

        /// Every token as `(name, dark, light)`, for tests that check both themes.
        #[cfg(test)]
        const PALETTE: &[(&str, u32, u32)] = &[$((stringify!($name), $dark, $light)),*];
    };
}

colors! {
    bg = 0x0014_1417 / 0x00f5_f5f8,
    sidebar = 0x000e_0e11 / 0x00ea_eaf0,
    surface = 0x001b_1b20 / 0x00ff_ffff,
    surface_hover = 0x0025_252c / 0x00e9_e9f1,
    border = 0x002a_2a32 / 0x00d9_d9e2,
    text = 0x00e8_e8ec / 0x001b_1b22,
    text_dim = 0x009b_9ba8 / 0x0058_5866,
    text_faint = 0x008d_8d9a / 0x0067_6775,
    accent = 0x0070_4aff / 0x0062_46e8,
    accent_hover = 0x007a_56ff / 0x0053_34e6,
    // Accent used as text or a link: `accent` itself is a fill that carries a white label, so it
    // cannot also be light enough to read on the dark surfaces. `red_fill` is the same idea for
    // destructive buttons on hover.
    accent_text = 0x0092_7aff / 0x0062_46e8,
    red_fill = 0x00d8_302a / 0x00cf_222e,
    // Text drawn on top of `accent` (and other saturated fills) is white in both themes.
    on_accent = 0x00ff_ffff / 0x00ff_ffff,
    green = 0x003f_b950 / 0x001a_7733,
    amber = 0x00d2_9922 / 0x008b_5d00,
    red = 0x00f8_554d / 0x00c9_222e,
    gray = 0x0087_8f9a / 0x0060_6873,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG 2.x relative luminance of an `0xRRGGBB` colour.
    fn luminance(c: u32) -> f64 {
        let channel = |shift: u32| {
            let v = f64::from((c >> shift) & 0xff) / 255.;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.0722_f64.mul_add(
            channel(0),
            0.7152_f64.mul_add(channel(8), 0.2126 * channel(16)),
        )
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    fn token(name: &str, dark: bool) -> u32 {
        let (_, d, l) = PALETTE
            .iter()
            .find(|(n, ..)| *n == name)
            .unwrap_or_else(|| panic!("no colour token {name}"));
        if dark { *d } else { *l }
    }

    /// WCAG AA for normal text: 4.5:1. Every colour used for text must clear it on every surface it
    /// can sit on, in both themes. (`gpui_component` draws the inputs; these are Skie's own.)
    #[test]
    fn text_colours_meet_wcag_aa_on_every_surface() {
        const TEXT: &[&str] = &[
            "text",
            "text_dim",
            "text_faint",
            "accent_text",
            "green",
            "amber",
            "red",
            "gray",
        ];
        const SURFACES: &[&str] = &["bg", "surface", "sidebar", "surface_hover"];
        for dark in [true, false] {
            for text in TEXT {
                for surface in SURFACES {
                    let ratio = contrast(token(text, dark), token(surface, dark));
                    assert!(
                        ratio >= 4.5,
                        "{text} on {surface} in the {} theme is {ratio:.2}:1, below AA (4.5:1)",
                        if dark { "dark" } else { "light" }
                    );
                }
            }
        }
    }

    /// Filled controls carry a white-ish label: primary buttons (and their hover), destructive
    /// buttons on hover, the title bar's close button, selected chips.
    #[test]
    fn labels_on_filled_controls_meet_wcag_aa() {
        for dark in [true, false] {
            for fill in ["accent", "accent_hover", "red_fill"] {
                let ratio = contrast(token("on_accent", dark), token(fill, dark));
                assert!(
                    ratio >= 4.5,
                    "on_accent on {fill} in the {} theme is {ratio:.2}:1, below AA (4.5:1)",
                    if dark { "dark" } else { "light" }
                );
            }
        }
    }

    /// The subtle button's label on its resting and hover fills.
    #[test]
    fn subtle_button_labels_meet_wcag_aa() {
        for dark in [true, false] {
            for fill in ["surface_hover", "border"] {
                let ratio = contrast(token("text", dark), token(fill, dark));
                assert!(ratio >= 4.5, "text on {fill}: {ratio:.2}:1");
            }
        }
    }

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
