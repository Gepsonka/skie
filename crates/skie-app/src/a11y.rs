//! Scalable text. GPUI's `text_xs`/`text_sm`/`text_lg` presets are rem-based, so changing the
//! window's rem size rescales all text at once (fixed pixel layout metrics, such as the sidebar
//! width, deliberately stay put). Shortcuts: cmd/ctrl-`=` bigger, cmd/ctrl-`-` smaller, `0` reset.
//! The initial scale can be set with `SKIE_TEXT_SCALE` (e.g. `1.25`); it is not persisted yet.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{App, KeyBinding, actions, px};

actions!(skie, [TextBigger, TextSmaller, TextReset]);

/// GPUI's default rem size, in pixels.
const BASE_REM: f32 = 16.;
const MIN: f32 = 0.75;
const MAX: f32 = 2.0;
const STEP: f32 = 0.1;

static SCALE_BITS: AtomicU32 = AtomicU32::new(0);

fn scale() -> f32 {
    match SCALE_BITS.load(Ordering::Relaxed) {
        0 => 1.0,
        bits => f32::from_bits(bits),
    }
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

/// Applies the current scale to a window (call when opening one, and after changes).
pub fn apply(window: &mut gpui::Window) {
    window.set_rem_size(px(BASE_REM * scale()));
}

fn set_scale(v: f32, cx: &mut App) {
    SCALE_BITS.store(clamp(v).to_bits(), Ordering::Relaxed);
    for handle in cx.windows() {
        handle
            .update(cx, |_, window, _| {
                apply(window);
                window.refresh();
            })
            .ok();
    }
}

pub fn init(cx: &mut App) {
    if let Some(v) = std::env::var("SKIE_TEXT_SCALE")
        .ok()
        .and_then(|s| parse_scale(&s))
    {
        SCALE_BITS.store(v.to_bits(), Ordering::Relaxed);
    }
    cx.on_action(|_: &TextBigger, cx| set_scale(scale() + STEP, cx));
    cx.on_action(|_: &TextSmaller, cx| set_scale(scale() - STEP, cx));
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
        KeyBinding::new(&format!("{modifier}-0"), TextReset, None),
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
