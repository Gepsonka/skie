//! Skie: a native Podman desktop app built with Rust and GPUI.

// Release builds on Windows are GUI-subsystem programs, so no console window opens beside the app.
// Debug builds keep the console so `eprintln!` diagnostics stay visible during development.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

/// `gpui::actions!` with `Eq` added to each action: gpui derives only `PartialEq`, which
/// `clippy::derive_partial_eq_without_eq` rejects.
macro_rules! actions_eq {
    ($namespace:path, [$($name:ident),* $(,)?]) => {
        ::gpui::actions!($namespace, [$(#[derive(Eq)] $name),*]);
    };
}

mod a11y;
mod app;
mod archives;
mod assets;
mod background;
mod compose;
mod container_tools;
mod disk;
mod docker;
mod engine;
mod ext_page;
mod extensions;
mod fmt;
mod forms;
#[cfg(test)]
mod gpui_tests;
mod image_detail;
mod images;
mod keychain;
mod kube;
mod lists;
mod logview;
mod machines;
mod menu;
mod networks;
mod pages;
mod palette;
mod pods;
mod prune;
mod quadlets;
mod registries;
mod resources;
mod run_options;
mod secrets;
mod selection;
mod settings;
mod setup;
mod setup_page;
mod sort;
mod stats;
mod task_ui;
mod tasks;
#[cfg(test)]
mod test_support;
mod theme;
mod titlebar;
mod transfers;
mod trouble;
mod ui;
mod volumes;

use gpui::{
    App, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, point,
    prelude::*, px, size,
};
use gpui_component::Root;

use crate::{app::Skie, background::Core, engine::Engine, extensions::Extensions};

actions_eq!(skie, [Quit]);

/// Opens the main window onto the shared engine and extension host. The engine outlives any one
/// window, so closing and reopening it loses nothing.
pub(crate) fn open_main_window(cx: &mut App) {
    let core = cx.global::<Core>().clone();
    let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(820.), px(520.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Skie".into()),
                appears_transparent: true,
                // Centred in the 34px `TitleBar`.
                traffic_light_position: Some(point(px(9.), px(9.))),
            }),
            // Linux: no window-manager frame; Skie's title bar is the only one.
            window_decorations: titlebar::window_decorations(),
            ..Default::default()
        },
        move |window, cx| {
            a11y::apply(window, cx);
            settings::apply_appearance(window, cx);
            let view = cx.new(|cx| Skie::new(core.engine, core.extensions, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    if let Err(e) = opened {
        eprintln!("skie: failed to open the main window: {e}");
    }
}

fn main() {
    // Panics are always logged locally (~/.skie/crashes); nothing is uploaded.
    skie_release::crash::install(env!("CARGO_PKG_VERSION"));
    let app = Application::new().with_assets(assets::Assets);
    // Clicking the dock icon with no window open brings one back.
    app.on_reopen(background::show_window);
    app.run(|cx: &mut App| {
        gpui_component::init(cx);
        a11y::init(cx);
        settings::init(cx);

        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("secondary-q", Quit, None)]);
        palette::bind_keys(cx);
        selection::bind_keys(cx);
        menu::init(cx);

        let engine = cx.new(Engine::new);
        let provider = engine.read(cx).client_provider();
        let extensions = cx.new(|cx| Extensions::new(provider, cx));
        background::init(cx, Core { engine, extensions });

        let args: Vec<String> = std::env::args().collect();
        if !background::start_hidden(&args, background::tray_active(cx)) {
            open_main_window(cx);
        }

        cx.on_window_closed(|cx| {
            let run_in_background = settings::get(cx).run_in_background;
            if cx.windows().is_empty()
                && background::quit_when_last_window_closes(
                    run_in_background,
                    background::tray_active(cx),
                )
            {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
