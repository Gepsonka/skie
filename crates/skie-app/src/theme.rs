//! Color tokens for the dark, light and pastel neon themes.
//!
//! Every token is a function (`theme::bg()`, …) that resolves against the *active* palette, so
//! call sites stay unchanged when the theme flips. The active palette is process-global and is
//! switched by [`set_palette`]; [`crate::settings::apply_appearance`] does that (and also tells
//! gpui-component, which styles inputs and scrollbars) whenever the preference or the OS
//! appearance changes.
//!
//! Pastel neon is a dark theme: black and its shades for every surface, pastel neon colours for
//! state and focus, black labels on neon fills, and outlined controls (see `crate::ui`).

use std::sync::atomic::{AtomicU8, Ordering};

use gpui::{App, Hsla, Rgba, rgb};

/// One of Skie's colour palettes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Palette {
    Dark,
    Light,
    Neon,
}

impl Palette {
    const fn index(self) -> u8 {
        match self {
            Self::Dark => 0,
            Self::Light => 1,
            Self::Neon => 2,
        }
    }

    const fn from_index(i: u8) -> Self {
        match i {
            1 => Self::Light,
            2 => Self::Neon,
            _ => Self::Dark,
        }
    }

    /// Whether the palette is dark (pastel neon is).
    pub const fn is_dark(self) -> bool {
        !matches!(self, Self::Light)
    }
}

static PALETTE_IN_USE: AtomicU8 = AtomicU8::new(0);

pub fn palette() -> Palette {
    Palette::from_index(PALETTE_IN_USE.load(Ordering::Relaxed))
}

pub fn set_palette(palette: Palette) {
    PALETTE_IN_USE.store(palette.index(), Ordering::Relaxed);
}

pub fn is_dark() -> bool {
    palette().is_dark()
}

/// The pastel neon theme draws outlined controls, outlined status pills and glows.
pub fn is_neon() -> bool {
    palette() == Palette::Neon
}

macro_rules! colors {
    ($($name:ident = $dark:literal / $light:literal / $neon:literal),* $(,)?) => {
        $(pub fn $name() -> Rgba {
            rgb(match palette() {
                Palette::Dark => $dark,
                Palette::Light => $light,
                Palette::Neon => $neon,
            })
        })*

        /// Every token as `(name, dark, light, neon)`, for tests that check every theme.
        #[cfg(test)]
        const PALETTE: &[(&str, u32, u32, u32)] = &[$((stringify!($name), $dark, $light, $neon)),*];
    };
}

colors! {
    bg = 0x0014_1417 / 0x00f5_f5f8 / 0x000a_0a0c,
    sidebar = 0x000e_0e11 / 0x00ea_eaf0 / 0x0005_0506,
    surface = 0x001b_1b20 / 0x00ff_ffff / 0x0012_1215,
    surface_hover = 0x0025_252c / 0x00e9_e9f1 / 0x001b_1b20,
    border = 0x002a_2a32 / 0x00d9_d9e2 / 0x0026_262d,
    text = 0x00e8_e8ec / 0x001b_1b22 / 0x00f4_f4f8,
    text_dim = 0x009b_9ba8 / 0x0058_5866 / 0x00a8_a8b8,
    text_faint = 0x008d_8d9a / 0x0067_6775 / 0x008a_8a99,
    accent = 0x0070_4aff / 0x0062_46e8 / 0x00b8_a6ff,
    accent_hover = 0x007a_56ff / 0x0053_34e6 / 0x00cb_bdff,
    // Accent used as text or a link: `accent` itself is a fill that carries a white label, so it
    // cannot also be light enough to read on the dark surfaces. `red_fill` is the same idea for
    // destructive buttons on hover.
    accent_text = 0x0092_7aff / 0x0062_46e8 / 0x00b8_a6ff,
    red_fill = 0x00d8_302a / 0x00cf_222e / 0x00ff_9ecf,
    // Text drawn on top of `accent` (and other saturated fills): white in dark and light, black on
    // the pastel neons.
    on_accent = 0x00ff_ffff / 0x00ff_ffff / 0x000a_0a0c,
    green = 0x003f_b950 / 0x001a_7733 / 0x008d_ffcf,
    amber = 0x00d2_9922 / 0x008b_5d00 / 0x00ff_f38a,
    red = 0x00f8_554d / 0x00c9_222e / 0x00ff_9ecf,
    gray = 0x0087_8f9a / 0x0060_6873 / 0x008a_8a99,
    // Two more state colours from the pastel neon design: sky for work in progress and info
    // ("Pulling", running tasks, rootless), peach for a secondary highlight (rootful, volumes).
    info = 0x0058_a6ff / 0x000a_5bc4 / 0x008a_d8ff,
    peach = 0x00f0_883e / 0x00a4_4a00 / 0x00ff_b38a,
    // The keyboard focus ring: the accent in dark and light, mint in pastel neon.
    focus = 0x0092_7aff / 0x0062_46e8 / 0x008d_ffcf,
    // Pastel neon's row hover and active-item fill, between `surface` and `surface_hover`.
    row_hover = 0x0025_252c / 0x00e9_e9f1 / 0x0016_161a,
    // Card outlines and the rules between table rows: `border` in dark and light; pastel neon draws
    // them a step quieter than control outlines, which keep `border`.
    divider = 0x002a_2a32 / 0x00d9_d9e2 / 0x001b_1b20,
    // A stronger outline for controls that carry no fill when off (pastel neon's switches).
    border_strong = 0x003a_3a44 / 0x00b4_b4c0 / 0x003a_3a44,
}

/// gpui-component draws inputs, popovers and scrollbars from its own theme. Its dark theme is
/// close enough for Skie's dark palette; under pastel neon its colours are replaced with the
/// palette's, so inputs and menus match. Call after `Theme::change`.
pub fn apply_to_components(cx: &mut App) {
    if !is_neon() || !cx.has_global::<gpui_component::Theme>() {
        return;
    }
    let hsla = |c: Rgba| -> Hsla { c.into() };
    let theme = cx.global_mut::<gpui_component::Theme>();
    // The design's inputs, selects and popovers are rounder: 12px fields, 16px menus.
    theme.radius = gpui::px(12.);
    theme.radius_lg = gpui::px(16.);
    let colors = &mut theme.colors;
    colors.background = hsla(bg());
    colors.foreground = hsla(text());
    colors.muted_foreground = hsla(text_dim());
    colors.border = hsla(border());
    colors.input = hsla(border());
    colors.ring = hsla(focus());
    colors.caret = hsla(accent());
    colors.primary = hsla(accent());
    colors.primary_foreground = hsla(on_accent());
    colors.accent = hsla(row_hover());
    colors.accent_foreground = hsla(text());
    colors.popover = hsla(surface());
    colors.list_active = hsla(row_hover());
    colors.scrollbar_thumb = hsla(border());
    colors.selection = hsla(accent()).opacity(0.35);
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

    const ALL: [Palette; 3] = [Palette::Dark, Palette::Light, Palette::Neon];

    fn token(name: &str, palette: Palette) -> u32 {
        let (_, d, l, n) = PALETTE
            .iter()
            .find(|(t, ..)| *t == name)
            .unwrap_or_else(|| panic!("no colour token {name}"));
        match palette {
            Palette::Dark => *d,
            Palette::Light => *l,
            Palette::Neon => *n,
        }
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
            "info",
            "peach",
        ];
        const SURFACES: &[&str] = &["bg", "surface", "sidebar", "surface_hover", "row_hover"];
        for palette in ALL {
            for text in TEXT {
                for surface in SURFACES {
                    let ratio = contrast(token(text, palette), token(surface, palette));
                    assert!(
                        ratio >= 4.5,
                        "{text} on {surface} in the {palette:?} theme is {ratio:.2}:1, below AA (4.5:1)"
                    );
                }
            }
        }
    }

    /// Filled controls carry a label: primary buttons (and their hover), destructive buttons on
    /// hover, the title bar's close button, selected chips. White in dark and light, black on the
    /// pastel neons.
    #[test]
    fn labels_on_filled_controls_meet_wcag_aa() {
        for palette in ALL {
            for fill in ["accent", "accent_hover", "red_fill"] {
                let ratio = contrast(token("on_accent", palette), token(fill, palette));
                assert!(
                    ratio >= 4.5,
                    "on_accent on {fill} in the {palette:?} theme is {ratio:.2}:1, below AA (4.5:1)"
                );
            }
        }
    }

    /// Pastel neon also fills with its state colours: the lemon Tasks count, a switch that is on
    /// (mint, black knob).
    #[test]
    fn neon_labels_on_state_fills_meet_wcag_aa() {
        for fill in ["green", "amber", "info", "peach"] {
            let ratio = contrast(
                token("on_accent", Palette::Neon),
                token(fill, Palette::Neon),
            );
            assert!(ratio >= 4.5, "on_accent on {fill} (Neon): {ratio:.2}:1");
        }
    }

    /// The subtle button's label on its resting and hover fills.
    #[test]
    fn subtle_button_labels_meet_wcag_aa() {
        for palette in ALL {
            for fill in ["surface_hover", "border"] {
                let ratio = contrast(token("text", palette), token(fill, palette));
                assert!(ratio >= 4.5, "text on {fill} ({palette:?}): {ratio:.2}:1");
            }
        }
    }

    /// The focus ring has to stand out from every surface it is drawn on (WCAG 1.4.11: 3:1).
    #[test]
    fn focus_ring_is_visible_on_every_surface() {
        for palette in ALL {
            for surface in ["bg", "surface", "sidebar", "surface_hover", "row_hover"] {
                let ratio = contrast(token("focus", palette), token(surface, palette));
                assert!(
                    ratio >= 3.0,
                    "focus on {surface} ({palette:?}): {ratio:.2}:1"
                );
            }
        }
    }

    /// `border_strong` outlines a switch that is off; it must stand out more than a plain border.
    /// (The off switch's knob is `gray`, which the text test already holds to 4.5:1.)
    #[test]
    fn strong_border_outranks_border() {
        for palette in ALL {
            let strong = contrast(token("border_strong", palette), token("surface", palette));
            let plain = contrast(token("border", palette), token("surface", palette));
            assert!(
                strong > plain,
                "border_strong ({palette:?}): {strong:.2} vs {plain:.2}"
            );
        }
    }

    /// Dividers are decoration, not text, but must still show against the card and page they
    /// separate.
    #[test]
    fn dividers_show_on_cards_and_the_page() {
        for palette in ALL {
            for surface in ["bg", "surface", "sidebar"] {
                let ratio = contrast(token("divider", palette), token(surface, palette));
                assert!(
                    ratio >= 1.05,
                    "divider on {surface} ({palette:?}): {ratio:.2}:1"
                );
            }
        }
    }

    #[test]
    fn palettes_differ_and_switch() {
        set_palette(Palette::Dark);
        let dark_bg = bg();
        set_palette(Palette::Light);
        let light_bg = bg();
        set_palette(Palette::Neon);
        let neon_bg = bg();
        assert!(is_dark() && is_neon());
        set_palette(Palette::Dark);
        assert_ne!(dark_bg, light_bg);
        assert_ne!(dark_bg, neon_bg);
        assert_eq!(bg(), dark_bg);
        assert!(!is_neon());
    }
}
