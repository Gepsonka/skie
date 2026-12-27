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
mod connections;
mod container_tools;
mod copy_files;
mod disk;
mod docker;
mod engine;
mod ext_page;
mod extensions;
mod fmt;
#[cfg(test)]
mod gpui_tests;
mod image_detail;
mod images;
mod instance;
mod keychain;
mod kube;
mod limits;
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
mod remotes;
mod resources;
mod run_options;
mod secrets;
mod selection;
mod settings;
mod setup;
mod setup_page;
mod sort;
mod stats;
mod tags;
mod task_ui;
mod tasks;
#[cfg(test)]
mod test_support;
mod theme;
mod titlebar;
mod tools;
mod transfers;
mod tray;
mod trouble;
mod ui;
mod volumes;

use std::{cell::Cell, path::Path, process::ExitCode, rc::Rc};

use gpui::{
    App, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, point,
    prelude::*, px, size,
};
use gpui_component::Root;
use skie_podman::input as forms;

use crate::{
    app::Skie,
    background::{AfterClose, Core},
    instance::Claim,
};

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
            // Linux: how the desktop finds skie.desktop, with the name and icon.
            app_id: Some("skie".into()),
            ..Default::default()
        },
        move |window, cx| {
            a11y::apply(window, cx);
            // The window manager's close button; Skie's own calls `close_window`.
            window.on_window_should_close(cx, |window, cx| !background::stays_open(window, cx));
            settings::apply_appearance(window, cx);
            let view = cx.new(|cx| Skie::new(core, window, cx));
            cx.new(|cx| Root::new(view, window, cx))
        },
    );
    if let Err(e) = opened {
        eprintln!("skie: failed to open the main window: {e}");
    }
}

fn main() -> ExitCode {
    // OpenSSH starts Skie to ask for the password of an SSH engine. Nothing else may run then.
    if let Some(code) = skie_podman::run_askpass() {
        return ExitCode::from(code);
    }
    start();
    ExitCode::SUCCESS
}

fn start() {
    // Panics are always logged locally (~/.skie/crashes); nothing is uploaded.
    skie_release::crash::install(env!("CARGO_PKG_VERSION"));
    let args: Vec<String> = std::env::args().collect();
    let instance = settings::config_path()
        .as_deref()
        .and_then(Path::parent)
        .map(|dir| instance::claim(dir, !background::asked_to_hide(&args)));
    if matches!(instance, Some(Claim::Running)) {
        return;
    }
    let after = Rc::new(Cell::new(AfterClose::Quit));
    run(args, instance, Rc::clone(&after));

    // gpui's event loop on Linux ends with the last window, whether or not that should be the end.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    if let AfterClose::Stay { tell } = after.get() {
        background::carry_on_hidden(tell);
    }
}

/// Runs the app. Afterwards `after` says what the closing of the last window meant.
fn run(args: Vec<String>, instance: Option<Claim>, after: Rc<Cell<AfterClose>>) {
    let app = Application::new().with_assets(assets::Assets);
    // Clicking the dock icon with no window open brings one back.
    app.on_reopen(background::show_window);
    app.run(move |cx: &mut App| {
        gpui_component::init(cx);
        a11y::init(cx);
        settings::init(cx);

        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("secondary-q", Quit, None)]);
        palette::bind_keys(cx);
        selection::bind_keys(cx);
        menu::init(cx);

        let core = Core::new(cx);
        background::init(cx, core);
        if let Some(Claim::First(instance)) = instance {
            instance.serve(cx);
        }
        if cfg!(windows) {
            background::keep_alive(cx);
        }

        if !background::start_hidden(&args, cx) {
            open_main_window(cx);
            // No display, for example. Nobody would notice a Skie that stays anyway.
            if background::main_window(cx).is_none() {
                // Once the event loop runs: gpui forgets on Linux what it was asked before.
                cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
            }
        }

        cx.on_window_closed(move |cx| {
            if let Some(what) = background::window_closed(cx) {
                after.set(what);
            }
        })
        .detach();
        cx.activate(true);
    });
}
