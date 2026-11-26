mod app;
mod engine;
mod fmt;
mod pages;
mod theme;
mod ui;

use gpui::{
    App, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, actions, point, prelude::*, px, size,
};

use crate::{app::Skie, engine::Engine};

actions!(skie, [Quit]);

fn main() {
    Application::new().run(|cx: &mut App| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
        cx.set_menus(vec![Menu {
            name: "Skie".into(),
            items: vec![MenuItem::action("Quit Skie", Quit)],
        }]);

        let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(820.), px(520.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Skie".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(16.), px(18.))),
                }),
                ..Default::default()
            },
            |_window, cx| {
                let engine = cx.new(Engine::new);
                cx.new(|cx| Skie::new(engine, cx))
            },
        )
        .expect("failed to open the main window");

        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
