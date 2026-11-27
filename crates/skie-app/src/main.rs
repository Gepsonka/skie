mod app;
mod engine;
mod extensions;
mod fmt;
mod forms;
mod networks;
mod pages;
mod pods;
mod resources;
mod theme;
mod ui;
mod volumes;

use gpui::{
    App, Application, Bounds, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, actions, point, prelude::*, px, size,
};
use gpui_component::{Root, Theme, ThemeMode};

use crate::{app::Skie, engine::Engine, extensions::Extensions};

actions!(skie, [Quit]);

fn main() {
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(|cx: &mut App| {
            gpui_component::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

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
                |window, cx| {
                    let engine = cx.new(Engine::new);
                    let provider = engine.read(cx).client_provider();
                    let extensions = cx.new(|cx| Extensions::new(provider, cx));
                    let view = cx.new(|cx| Skie::new(engine, extensions, window, cx));
                    cx.new(|cx| Root::new(view, window, cx))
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
