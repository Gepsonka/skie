//! The icon in the menu bar (macOS) or system tray (Windows, Linux). What it shows is a
//! [`TrayModel`](crate::background::TrayModel); this file only puts one on the screen and collects the clicks.

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use native::Tray;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub use status_notifier::Tray;

/// macOS and Windows, through `tray-icon`.
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native {
    use crate::background::{Entry, TrayAction, TrayModel, icon_rgba};

    pub struct Tray {
        icon: tray_icon::TrayIcon,
        shown: TrayModel,
    }

    impl Tray {
        /// Creating it is showing it.
        #[expect(
            clippy::unused_self,
            reason = "same signature as on Linux, where it can be hidden"
        )]
        pub const fn shows(&self) -> bool {
            true
        }

        pub fn new(model: &TrayModel) -> Option<Self> {
            let glyph = Self::glyph(model.running)?;
            let builder = tray_icon::TrayIconBuilder::new();
            // macOS draws the glyph as a template image (tinted for the menu bar); Windows as is.
            #[cfg(target_os = "macos")]
            let builder = builder.with_icon_templated(glyph);
            #[cfg(not(target_os = "macos"))]
            let builder = builder.with_icon(glyph);
            let icon = builder
                .with_menu(Box::new(Self::menu(model)))
                .with_tooltip(model.tooltip())
                .build()
                .inspect_err(|e| eprintln!("skie: could not create the tray icon: {e}"))
                .ok()?;
            Some(Self {
                icon,
                shown: model.clone(),
            })
        }

        pub fn update(&mut self, model: &TrayModel) {
            if *model == self.shown {
                return;
            }
            if model.running != self.shown.running
                && let Some(g) = Self::glyph(model.running)
            {
                #[cfg(target_os = "macos")]
                let _ = self.icon.set_icon_templated(Some(g));
                #[cfg(not(target_os = "macos"))]
                let _ = self.icon.set_icon(Some(g));
            }
            self.icon.set_menu(Some(Box::new(Self::menu(model))));
            let _ = self.icon.set_tooltip(Some(model.tooltip()));
            self.shown = model.clone();
        }

        fn glyph(running: bool) -> Option<tray_icon::Icon> {
            let (rgba, w, h) = icon_rgba(running);
            tray_icon::Icon::from_rgba(rgba, w, h).ok()
        }

        fn menu(model: &TrayModel) -> tray_icon::menu::Menu {
            use tray_icon::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
            let menu = Menu::new();
            for entry in model.entries() {
                let _ = match entry {
                    Entry::Label(text) => menu.append(&MenuItem::new(text, false, None)),
                    Entry::Item { label, action } => {
                        menu.append(&MenuItem::with_id(action.id(), label, true, None))
                    }
                    Entry::Extension {
                        label,
                        enabled,
                        checked: Some(checked),
                        action,
                    } => menu.append(&CheckMenuItem::with_id(
                        action.id(),
                        label,
                        enabled,
                        checked,
                        None,
                    )),
                    Entry::Extension {
                        label,
                        enabled,
                        checked: None,
                        action,
                    } => menu.append(&MenuItem::with_id(action.id(), label, enabled, None)),
                    Entry::Separator => menu.append(&PredefinedMenuItem::separator()),
                };
            }
            menu
        }

        /// Menu clicks and double-clicks since the last call.
        pub fn drain_actions() -> Vec<TrayAction> {
            let mut out = Vec::new();
            while let Ok(ev) = tray_icon::menu::MenuEvent::receiver().try_recv() {
                out.extend(TrayAction::parse(&ev.id.0));
            }
            while let Ok(ev) = tray_icon::TrayIconEvent::receiver().try_recv() {
                if matches!(ev, tray_icon::TrayIconEvent::DoubleClick { .. }) {
                    out.push(TrayAction::Show);
                }
            }
            out
        }
    }

    #[cfg(all(test, target_os = "windows"))]
    mod tests {
        use std::collections::BTreeMap;

        use super::*;
        use crate::{engine::Connection, extensions::TrayItem};

        /// The real platform menu: extension entries become native items, check items where asked.
        ///
        /// Windows only: on macOS `muda` can build an `NSMenu` only on the main thread, and the test
        /// harness runs every test on a worker thread. The menu code itself is shared by both.
        #[test]
        fn the_native_menu_carries_extension_entries() {
            use tray_icon::menu::MenuItemKind;

            let mut items = BTreeMap::new();
            items.insert(
                ("a.ext".to_owned(), "plain".to_owned()),
                TrayItem {
                    label: "Plain".into(),
                    enabled: true,
                    checked: None,
                    command: "c".into(),
                },
            );
            items.insert(
                ("a.ext".to_owned(), "check".to_owned()),
                TrayItem {
                    label: "Check".into(),
                    enabled: false,
                    checked: Some(true),
                    command: "c".into(),
                },
            );
            let model = TrayModel::new(&Connection::Running, 0, 0, 0, &[]).with_extensions(&items);
            let menu = Tray::menu(&model);

            let found = |label: &str| {
                menu.items().into_iter().find_map(|kind| match kind {
                    MenuItemKind::MenuItem(i) if i.text() == label => {
                        Some((i.id().0.clone(), i.is_enabled(), None))
                    }
                    MenuItemKind::Check(i) if i.text() == label => {
                        Some((i.id().0.clone(), i.is_enabled(), Some(i.is_checked())))
                    }
                    _ => None,
                })
            };
            assert_eq!(
                found("Check"),
                Some(("ext:a.ext:check".into(), false, Some(true)))
            );
            assert_eq!(found("Plain"), Some(("ext:a.ext:plain".into(), true, None)));
            // The id round-trips into the action the click handler runs.
            assert_eq!(
                TrayAction::parse("ext:a.ext:check"),
                Some(TrayAction::Extension {
                    extension: "a.ext".into(),
                    id: "check".into()
                })
            );
        }
    }
}

/// Linux, as a `StatusNotifierItem` over D-Bus: KDE, Xfce, Cinnamon and others show those, GNOME
/// with its `AppIndicator` extension.
///
/// D-Bus calls can take their time, so a thread owns the item; dropping [`Tray`] ends it.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod status_notifier {
    use std::{
        mem,
        sync::{
            Arc, Mutex, PoisonError,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread,
    };

    use ksni::{
        Icon, MenuItem, OfflineReason, ToolTip,
        blocking::TrayMethods as _,
        menu::{CheckmarkItem, StandardItem},
    };

    use crate::background::{Entry, TrayAction, TrayModel, icon_rgba};

    /// Clicks not yet handled by the UI thread.
    static CLICKS: Mutex<Vec<TrayAction>> = Mutex::new(Vec::new());

    fn clicked(action: TrayAction) {
        CLICKS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(action);
    }

    pub struct Tray {
        models: mpsc::Sender<TrayModel>,
        shown: TrayModel,
        visible: Arc<AtomicBool>,
    }

    impl Tray {
        #[expect(
            clippy::unnecessary_wraps,
            reason = "same signature as on macOS and Windows, where it can fail"
        )]
        pub fn new(model: &TrayModel) -> Option<Self> {
            let (models, updates) = mpsc::channel();
            let visible = Arc::new(AtomicBool::new(false));
            let item = Item {
                model: model.clone(),
                visible: Arc::clone(&visible),
            };
            thread::spawn(move || run(item, &updates));
            Some(Self {
                models,
                shown: model.clone(),
                visible,
            })
        }

        /// Whether the desktop has a place for the icon.
        pub fn shows(&self) -> bool {
            self.visible.load(Ordering::Relaxed)
        }

        pub fn update(&mut self, model: &TrayModel) {
            if *model != self.shown {
                self.shown = model.clone();
                // Fails if there is no D-Bus session, which `run` has already reported.
                let _ = self.models.send(model.clone());
            }
        }

        /// Clicks since the last call.
        pub fn drain_actions() -> Vec<TrayAction> {
            mem::take(&mut CLICKS.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    fn run(item: Item, updates: &mpsc::Receiver<TrayModel>) {
        let visible = Arc::clone(&item.visible);
        // Taken back by `watcher_offline` when there is no tray, possibly before `spawn` returns.
        visible.store(true, Ordering::Relaxed);
        // Waiting for a tray that is not there yet matters at login, where Skie may be the faster.
        let handle = match item.assume_sni_available(true).spawn() {
            Ok(handle) => handle,
            Err(e) => {
                visible.store(false, Ordering::Relaxed);
                eprintln!("skie: could not create the tray icon: {e}");
                return;
            }
        };
        while let Ok(model) = updates.recv() {
            if handle.update(|item| item.model = model).is_none() {
                break;
            }
        }
        visible.store(false, Ordering::Relaxed);
        handle.shutdown().wait();
    }

    struct Item {
        model: TrayModel,
        visible: Arc<AtomicBool>,
    }

    impl ksni::Tray for Item {
        fn id(&self) -> String {
            "skie".into()
        }

        fn title(&self) -> String {
            "Skie".into()
        }

        fn icon_pixmap(&self) -> Vec<Icon> {
            let (rgba, width, height) = icon_rgba(self.model.running);
            vec![Icon {
                width: width.cast_signed(),
                height: height.cast_signed(),
                data: argb(rgba),
            }]
        }

        fn tool_tip(&self) -> ToolTip {
            ToolTip {
                title: self.model.tooltip(),
                ..Default::default()
            }
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            clicked(TrayAction::Show);
        }

        fn menu(&self) -> Vec<MenuItem<Self>> {
            self.model.entries().into_iter().map(menu_item).collect()
        }

        fn watcher_online(&self) {
            self.visible.store(true, Ordering::Relaxed);
        }

        fn watcher_offline(&self, _: OfflineReason) -> bool {
            self.visible.store(false, Ordering::Relaxed);
            // Keep waiting: the tray may come back.
            true
        }
    }

    fn argb(mut rgba: Vec<u8>) -> Vec<u8> {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.rotate_right(1);
        }
        rgba
    }

    /// An underscore marks the next letter as the shortcut; two are one underscore.
    fn label(text: &str) -> String {
        text.replace('_', "__")
    }

    fn menu_item(entry: Entry) -> MenuItem<Item> {
        match entry {
            Entry::Separator => MenuItem::Separator,
            Entry::Label(text)
            | Entry::Extension {
                label: text,
                enabled: false,
                checked: None,
                ..
            } => StandardItem {
                label: label(&text),
                enabled: false,
                ..Default::default()
            }
            .into(),
            Entry::Item {
                label: text,
                action,
            }
            | Entry::Extension {
                label: text,
                enabled: true,
                checked: None,
                action,
            } => StandardItem {
                label: label(&text),
                activate: Box::new(move |_| clicked(action.clone())),
                ..Default::default()
            }
            .into(),
            Entry::Extension {
                label: text,
                enabled,
                checked: Some(checked),
                action,
            } => CheckmarkItem {
                label: label(&text),
                enabled,
                checked,
                activate: Box::new(move |_| clicked(action.clone())),
                ..Default::default()
            }
            .into(),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_icon_is_sent_alpha_first() {
            assert_eq!(argb(vec![1, 2, 3, 4, 5, 6, 7, 8]), [4, 1, 2, 3, 8, 5, 6, 7]);
        }

        #[test]
        fn machine_names_keep_their_underscores() {
            assert_eq!(label("Stop my_dev"), "Stop my__dev");
        }

        #[test]
        fn extension_entries_become_check_items_where_asked() {
            let entry = |enabled, checked| Entry::Extension {
                label: "One".into(),
                enabled,
                checked,
                action: TrayAction::Show,
            };
            let MenuItem::Checkmark(check) = menu_item(entry(true, Some(true))) else {
                panic!("not a check item");
            };
            assert!(check.enabled && check.checked);
            let MenuItem::Standard(plain) = menu_item(entry(false, None)) else {
                panic!("not a plain item");
            };
            assert!(!plain.enabled);
        }
    }
}
