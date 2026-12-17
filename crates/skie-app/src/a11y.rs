//! Scalable text. GPUI's `text_xs`/`text_sm`/`text_lg` presets are rem-based, so changing the
//! window's rem size rescales all text at once (fixed pixel layout metrics, such as the sidebar
//! width, deliberately stay put). Shortcuts: cmd/ctrl-`=` bigger, cmd/ctrl-`-` smaller, cmd/ctrl-shift-`0` reset
//! (plain cmd/ctrl-`0` already goes to the 10th sidebar page).
//! The initial scale can be set with `SKIE_TEXT_SCALE` (e.g. `1.25`); it is not persisted yet.

use gpui::{App, Global, KeyBinding, actions, px};
use gpui_component::Theme;

actions!(skie, [TextBigger, TextSmaller, TextReset]);

/// GPUI's default rem size, in pixels.
const BASE_REM: f32 = 16.;
const MIN: f32 = 0.75;
const MAX: f32 = 2.0;
const STEP: f32 = 0.1;

/// The text scale of this app instance (a global, so tests that run side by side stay apart).
struct TextScale(f32);

impl Global for TextScale {}

/// The current scale: 1.0 until [`init`] or a shortcut changes it.
pub fn scale(cx: &App) -> f32 {
    cx.try_global::<TextScale>().map_or(1.0, |s| s.0)
}

fn clamp(v: f32) -> f32 {
    // Round to 2 decimals so repeated steps do not drift (1.1000001, ...).
    ((v.clamp(MIN, MAX)) * 100.).round() / 100.
}

/// Parses a user-supplied scale; `None` for junk. Out-of-range values are clamped.
pub fn parse_scale(s: &str) -> Option<f32> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.)
        .map(clamp)
}

/// The rem size for the current scale.
fn rem(cx: &App) -> gpui::Pixels {
    px(BASE_REM * scale(cx))
}

/// Puts the current scale into gpui-component's theme. Its `Root` view sets the window's rem size
/// from `Theme::font_size` on every frame, so the theme is what actually decides the text size;
/// switching themes resets it, so call this after every `Theme::change` too.
pub fn apply_to_theme(cx: &mut App) {
    if cx.has_global::<Theme>() {
        let size = rem(cx);
        cx.global_mut::<Theme>().font_size = size;
    }
}

/// Applies the current scale to a window (call when opening one, and after changes).
pub fn apply(window: &mut gpui::Window, cx: &mut App) {
    apply_to_theme(cx);
    window.set_rem_size(rem(cx));
}

fn set_scale(v: f32, cx: &mut App) {
    cx.set_global(TextScale(clamp(v)));
    // Not through `window.update`: this runs while the window that got the shortcut is being
    // updated, so that update would fail. The theme is enough: `Root` copies its font size into
    // the window's rem size on the next frame.
    apply_to_theme(cx);
    cx.refresh_windows();
}

pub fn init(cx: &mut App) {
    let start = std::env::var("SKIE_TEXT_SCALE")
        .ok()
        .and_then(|s| parse_scale(&s))
        .unwrap_or(1.0);
    cx.set_global(TextScale(start));
    cx.on_action(|_: &TextBigger, cx| set_scale(scale(cx) + STEP, cx));
    cx.on_action(|_: &TextSmaller, cx| set_scale(scale(cx) - STEP, cx));
    cx.on_action(|_: &TextReset, cx| set_scale(1.0, cx));
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.bind_keys([
        KeyBinding::new(&format!("{modifier}-="), TextBigger, None),
        KeyBinding::new(&format!("{modifier}-+"), TextBigger, None),
        KeyBinding::new(&format!("{modifier}--"), TextSmaller, None),
        KeyBinding::new(&format!("{modifier}-shift-0"), TextReset, None),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_clamps() {
        assert_eq!(parse_scale("1.25"), Some(1.25));
        assert_eq!(parse_scale(" 3 "), Some(MAX));
        assert_eq!(parse_scale("0.1"), Some(MIN));
        assert_eq!(parse_scale("abc"), None);
        assert_eq!(parse_scale("-1"), None);
        assert_eq!(parse_scale("NaN"), None);
    }
}
