//! The application menu bar (macOS draws it at the top of the screen; gpui has nowhere to put one
//! on Windows and Linux) and the standard window and application shortcuts that go with it.
//!
//! macOS greys out an item when nothing handles its action, so where an action is handled decides
//! when it is offered:
//!
//! * Actions on a window (close, minimise, About, ...) are handled by Skie's root view, see
//!   [`window_actions`]. They are greyed out while Skie runs in the background with no window.
//! * Actions on the app (hide, show Skie, Settings, links) have app-wide handlers, so they always
//!   work. Settings opens the window first when there is none.
//! * The Edit menu uses gpui-component's text input actions, so it follows the focused input. The
//!   container terminal handles Copy and Paste itself (see `pages.rs`).

use gpui::{
    App, InteractiveElement, KeyBinding, Menu, MenuItem, OsAction, PromptButton, PromptLevel,
    SystemMenuType, Window,
};
use gpui_component::{
    Root,
    input::{Copy, Cut, Paste, Redo, SelectAll, Undo},
};

use crate::{
    Quit,
    a11y::{TextBigger, TextReset, TextSmaller},
    app::{Page, Route, Skie},
    background,
    palette::{self, FocusSearch, OpenPalette, OpenSettings, Refresh},
    ui,
};

/// A page of Skie's GitHub repository; `path` is empty or starts with a slash.
fn repository_url(path: &str) -> String {
    format!(
        "https://github.com/{}{path}",
        skie_release::update::DEFAULT_REPO
    )
}

actions_eq!(
    skie,
    [
        About,
        Hide,
        HideOthers,
        ShowAll,
        CloseWindow,
        Minimize,
        Zoom,
        ToggleFullScreen,
        ShowSkie,
        OpenRepository,
        ReportIssue,
        Troubleshoot,
    ]
);

/// Registers the shortcuts and app-wide handlers, then installs the menu bar. Call it after every
/// other key binding is in place: the menus copy their shortcuts from the keymap once.
pub fn init(cx: &mut App) {
    bind_keys(cx);
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    // Deferred: the shortcut may arrive while the window is being updated, when it cannot be
    // updated again.
    cx.on_action(|_: &ShowSkie, cx| cx.defer(background::show_window));
    cx.on_action(|_: &OpenRepository, _| ui::open_url(&repository_url("")));
    cx.on_action(|_: &ReportIssue, _| ui::open_url(&repository_url("/issues/new")));
    // An open window handles this one itself, so this only runs without one.
    cx.on_action(|_: &OpenSettings, cx| cx.defer(show_settings));
    cx.set_menus(menus());
}

/// The standard macOS shortcuts. Only there: elsewhere the window manager has its own, and Ctrl+W
/// and Ctrl+H belong to the shell in a container terminal.
fn bind_keys(cx: &mut App) {
    if !cfg!(target_os = "macos") {
        return;
    }
    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
    ]);
}

/// Handles the actions that need a window. Skie's root view adds these.
pub fn window_actions<E: InteractiveElement>(element: E) -> E {
    element
        .on_action(|_: &About, window, cx| about(window, cx))
        // The same as the red button: Skie keeps running if background mode is on.
        .on_action(|_: &CloseWindow, window, cx| background::close_window(window, cx))
        .on_action(|_: &Minimize, window, _| window.minimize_window())
        .on_action(|_: &Zoom, window, _| window.zoom_window())
        .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen())
}

fn about(window: &mut Window, cx: &mut App) {
    // The only answer is OK, so there is nothing to wait for.
    drop(window.prompt(
        PromptLevel::Info,
        &format!("Skie {}", env!("CARGO_PKG_VERSION")),
        Some("A native Podman desktop app."),
        // Spelled out because gpui turns a plain "OK" into "Ok".
        &[PromptButton::ok("OK")],
        cx,
    ));
}

/// Opens the Settings page, with a new window if there is none.
fn show_settings(cx: &mut App) {
    background::show_window(cx);
    let Some(window) = background::main_window(cx).and_then(|w| w.downcast::<Root>()) else {
        return;
    };
    let shown = window.update(cx, |root, window, cx| {
        if let Ok(skie) = root.view().clone().downcast::<Skie>() {
            skie.update(cx, |skie, cx| {
                skie.go(Route::Page(Page::Settings), window, cx);
            });
        }
    });
    if let Err(e) = shown {
        eprintln!("skie: failed to show the settings: {e}");
    }
}

/// The menu bar. macOS adds its own items to the menus called Edit, View and Window, among them
/// View > Enter Full Screen, so that one is not repeated here. (Its shortcut is bound all the same:
/// otherwise a focused container terminal would take the keys.)
pub fn menus() -> Vec<Menu> {
    vec![
        menu(
            "Skie",
            vec![
                MenuItem::action("About Skie", About),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide Skie", Hide),
                MenuItem::action("Hide Others", HideOthers),
                MenuItem::action("Show All", ShowAll),
                MenuItem::separator(),
                MenuItem::action("Quit Skie", Quit),
            ],
        ),
        menu(
            "Edit",
            vec![
                MenuItem::os_action("Undo", Undo, OsAction::Undo),
                MenuItem::os_action("Redo", Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", Cut, OsAction::Cut),
                MenuItem::os_action("Copy", Copy, OsAction::Copy),
                MenuItem::os_action("Paste", Paste, OsAction::Paste),
                MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action("Find", FocusSearch),
            ],
        ),
        menu(
            "View",
            vec![
                MenuItem::action("Command Palette…", OpenPalette),
                MenuItem::action("Refresh", Refresh),
                MenuItem::separator(),
                MenuItem::action("Bigger Text", TextBigger),
                MenuItem::action("Smaller Text", TextSmaller),
                MenuItem::action("Reset Text Size", TextReset),
            ],
        ),
        menu("Go", page_items()),
        menu(
            "Window",
            vec![
                MenuItem::action("Minimize", Minimize),
                MenuItem::action("Zoom", Zoom),
                MenuItem::action("Close Window", CloseWindow),
                MenuItem::separator(),
                MenuItem::action("Show Skie", ShowSkie),
            ],
        ),
        menu(
            "Help",
            vec![
                MenuItem::action("Troubleshooting", Troubleshoot),
                MenuItem::separator(),
                MenuItem::action("Skie on GitHub", OpenRepository),
                MenuItem::action("Report an Issue…", ReportIssue),
            ],
        ),
    ]
}

fn menu(name: &'static str, items: Vec<MenuItem>) -> Menu {
    Menu {
        name: name.into(),
        items,
    }
}

/// Every sidebar page except Settings, which has its usual place in the Skie menu.
fn page_items() -> Vec<MenuItem> {
    Page::ALL
        .into_iter()
        .zip(palette::page_actions())
        .filter(|(page, _)| *page != Page::Settings)
        .map(|(page, action)| MenuItem::Action {
            name: page.label().into(),
            action,
            os_action: None,
        })
        .collect()
}
