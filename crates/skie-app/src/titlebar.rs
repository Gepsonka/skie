//! Minimal window chrome: a draggable bar with minimise, maximise/restore and close buttons.
//!
//! The window has no native frame on any platform, so this bar is the only way to move, minimise,
//! maximise or close it. On macOS and Windows the title bar is made transparent
//! (`appears_transparent`, see `open_main_window`); on Linux the window asks for client-side
//! decorations (see [`window_decorations`]), so neither an X11 window manager nor a Wayland
//! compositor draws a frame. gpui-component's `Root` then draws the rest of the frame: a thin
//! border and shadow, and the invisible band around the window that resizes it from its edges and
//! corners (dropped on edges that are tiled or maximised).
//!
//! * The empty part of the bar is the caption: dragging moves the window and double-clicking
//!   maximises or restores it. On Windows it is a `WindowControlArea::Drag` region, which the OS
//!   handles; gpui ignores control areas on Linux, so there the bar asks the window manager to
//!   move the window itself (and right-clicking opens the window manager's window menu).
//! * On Windows and Linux the three buttons are ordinary client-area elements that call the
//!   window methods directly. (Marking them as non-client control areas would route their clicks
//!   through the OS caption-button handling instead, which is harder to test and gives no benefit.)
//! * On macOS the system draws the traffic lights; the bar only leaves room for them.

use std::sync::{Arc, LazyLock};

use gpui::{
    App, ClickEvent, Div, FontWeight, Image, ImageFormat, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Rgba, StatefulInteractiveElement as _, Styled as _, Window,
    WindowControlArea, WindowDecorations, div, img, prelude::FluentBuilder as _, px,
};
use gpui_component::{Icon, IconName, Sizable as _};

use crate::{background, theme};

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

/// Whether the window manager is an X11 or Wayland one, where gpui leaves the caption to the app.
pub const FREEDESKTOP: bool = cfg!(any(target_os = "linux", target_os = "freebsd"));

/// The decorations to ask for when the window opens.
///
/// On Linux and the BSDs: client-side, so the window manager draws no title bar of its own above
/// Skie's. (gpui falls back to server-side only on X11 without a compositor, where the window
/// cannot be transparent.) Elsewhere the option is not used.
pub fn window_decorations() -> Option<WindowDecorations> {
    window_decorations_on(std::env::consts::OS)
}

fn window_decorations_on(os: &str) -> Option<WindowDecorations> {
    match os {
        "macos" | "windows" => None,
        _ => Some(WindowDecorations::Client),
    }
}

pub fn title_bar(window: &mut Window, cx: &mut App) -> Div {
    // Whether the button went down on the bar. A drag that only passes over it (selecting text,
    // say) must not take the window along.
    let pressed = window.use_keyed_state("title-pressed", cx, |_, _| false);
    let bar = div()
        .flex()
        .flex_none()
        .items_center()
        .w_full()
        .h(px(HEIGHT))
        .bg(theme::sidebar())
        .border_b_2()
        .border_color(theme::divider())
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
                .child("Skie")
                .when(FREEDESKTOP, |drag| {
                    drag
                        // Moving with the button held starts the move, rather than pressing it,
                        // so that a double-click still reaches the bar.
                        .on_mouse_down(MouseButton::Left, {
                            let pressed = pressed.clone();
                            move |_, _, cx| pressed.update(cx, |pressed, _| *pressed = true)
                        })
                        .on_mouse_up(MouseButton::Left, {
                            let pressed = pressed.clone();
                            move |_, _, cx| pressed.update(cx, |pressed, _| *pressed = false)
                        })
                        .on_mouse_move(move |event, window, cx| {
                            // Once per press: after this the window manager has the pointer.
                            let was_pressed =
                                pressed.update(cx, |pressed, _| std::mem::take(pressed));
                            if was_pressed && event.dragging() {
                                window.start_window_move();
                            }
                        })
                        .on_click(|event, window, _| {
                            if event.click_count() == 2 {
                                window.zoom_window();
                            }
                        })
                        .on_mouse_down(MouseButton::Right, |event, window, _| {
                            window.show_window_menu(event.position);
                        })
                }),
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
        |_, window, cx| background::close_window(window, cx),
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
    use super::*;

    #[test]
    fn linux_asks_for_client_side_decorations() {
        assert_eq!(
            window_decorations_on("linux"),
            Some(WindowDecorations::Client)
        );
        assert_eq!(
            window_decorations_on("freebsd"),
            Some(WindowDecorations::Client)
        );
        assert_eq!(window_decorations_on("macos"), None);
        assert_eq!(window_decorations_on("windows"), None);
    }
}
