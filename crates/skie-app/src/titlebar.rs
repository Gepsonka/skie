//! Minimal window chrome: a draggable bar with minimise, maximise/restore and close buttons.
//!
//! On macOS and Windows the window has no native frame (`appears_transparent`, see
//! `open_main_window`), so this bar is the only way to move, minimise, maximise or close it. On
//! Linux it is drawn only when the compositor asks the app to decorate its own window (see
//! [`draws_own_title_bar`]); otherwise the window manager's title bar is used.
//!
//! * The empty part of the bar is a `WindowControlArea::Drag` region, which the platform treats as
//!   the caption: dragging moves the window and double-clicking maximises or restores it.
//! * On Windows and Linux the three buttons are ordinary client-area elements that call the
//!   window methods directly. (Marking them as non-client control areas would route their clicks
//!   through the OS caption-button handling instead, which is harder to test and gives no benefit.)
//! * On macOS the system draws the traffic lights; the bar only leaves room for them.

use std::sync::{Arc, LazyLock};

use gpui::{
    App, ClickEvent, Decorations, Div, FontWeight, Image, ImageFormat, InteractiveElement as _,
    IntoElement, ParentElement as _, Rgba, StatefulInteractiveElement as _, Styled as _, Window,
    WindowControlArea, div, img, px,
};
use gpui_component::{Icon, IconName, Sizable as _};

use crate::theme;

/// The logo shown at the left of the bar (the same artwork as the application icon).
static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../packaging/assets/skie-512.png").to_vec(),
    ))
});

/// Height of the bar; the buttons are square with this side.
const HEIGHT: f32 = 34.;

/// Room for the macOS traffic lights; elsewhere a small inset for the title.
const TITLE_INSET: f32 = if cfg!(target_os = "macos") { 80. } else { 12. };

/// Whether Skie draws its own title bar.
///
/// macOS and Windows: always. The window has no native title bar (`appears_transparent`), and on
/// macOS the bar leaves room for the traffic lights. Linux: only when the compositor leaves
/// decorations to the app (client-side, e.g. GNOME on Wayland). Under X11, or on a Wayland
/// compositor that decorates windows itself (e.g. KDE), the window manager already draws a
/// title bar, and a second one would stack under it.
pub fn draws_own_title_bar(window: &Window) -> bool {
    draws_own_title_bar_on(std::env::consts::OS, window.window_decorations())
}

fn draws_own_title_bar_on(os: &str, decorations: Decorations) -> bool {
    match os {
        "macos" | "windows" => true,
        _ => matches!(decorations, Decorations::Client { .. }),
    }
}

pub fn title_bar(window: &Window) -> Div {
    let bar = div()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .h(px(HEIGHT))
        .bg(theme::sidebar())
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .id("title-drag")
                .window_control_area(WindowControlArea::Drag)
                .flex()
                .flex_1()
                .items_center()
                .h_full()
                .pl(px(TITLE_INSET))
                .gap_2()
                .text_sm()
                .font_weight(FontWeight::BOLD)
                .child(img(Arc::clone(&LOGO)).size(px(18.)).flex_none())
                .child("Skie"),
        );
    if cfg!(target_os = "macos") {
        return bar;
    }
    let maximized = window.is_maximized();
    bar.child(control(
        "window-minimize",
        IconName::WindowMinimize,
        false,
        |_, window, _| window.minimize_window(),
    ))
    .child(control(
        "window-maximize",
        if maximized {
            IconName::WindowRestore
        } else {
            IconName::WindowMaximize
        },
        false,
        |_, window, _| window.zoom_window(),
    ))
    .child(control(
        "window-close",
        IconName::WindowClose,
        true,
        |_, window, _| window.remove_window(),
    ))
}

fn control(
    id: &'static str,
    icon: IconName,
    is_close: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let bg_on_hover: Rgba = if is_close {
        theme::red_fill()
    } else {
        theme::surface_hover()
    };
    let text_on_hover: Rgba = if is_close {
        theme::on_accent()
    } else {
        theme::text()
    };
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(HEIGHT))
        .h_full()
        .text_color(theme::text_dim())
        .cursor_pointer()
        .hover(move |style| style.bg(bg_on_hover).text_color(text_on_hover))
        .on_click(on_click)
        .child(Icon::new(icon).small())
}

#[cfg(test)]
mod tests {
    use gpui::Tiling;

    use super::*;

    #[test]
    fn linux_draws_a_title_bar_only_for_client_side_decorations() {
        let client = Decorations::Client {
            tiling: Tiling::default(),
        };
        assert!(!draws_own_title_bar_on("linux", Decorations::Server));
        assert!(draws_own_title_bar_on("linux", client));
        assert!(!draws_own_title_bar_on("freebsd", Decorations::Server));
        for os in ["macos", "windows"] {
            assert!(draws_own_title_bar_on(os, Decorations::Server));
            assert!(draws_own_title_bar_on(os, client));
        }
    }
}
