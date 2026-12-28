//! User preferences: the persisted [`Settings`] model, the global store, and the Settings page.
//!
//! Preferences live in `<config dir>/skie/settings.json` (e.g. `~/Library/Application
//! Support/skie` on macOS, `~/.config/skie` on Linux; `SKIE_CONFIG_DIR` overrides the folder).
//! They are loaded once at startup into a GPUI global and written back on every change.

use crate::ui::Clickable as _;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    App, ClickEvent, Context, Div, Entity, EventEmitter, FontWeight, Global, IntoElement, Render,
    Subscription, Window, WindowAppearance, div, prelude::*, px,
};
use gpui_component::{
    Theme, ThemeMode,
    input::{Input, InputEvent, InputState},
    switch::Switch,
};
use serde::{Deserialize, Serialize};
use skie_podman::{
    machine,
    proxy::{self, ProxyMode},
};

use crate::{
    app::Page,
    background,
    engine::Engine,
    theme,
    ui::{self, Kind, card, eid, page},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Follow the OS light/dark setting, live.
    #[default]
    System,
    Light,
    Dark,
    /// Black surfaces with pastel neon accents and outlined controls.
    #[serde(rename = "pastel-neon")]
    PastelNeon,
}

impl Appearance {
    pub const ALL: [Self; 4] = [Self::System, Self::Light, Self::Dark, Self::PastelNeon];

    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::PastelNeon => "Pastel neon",
        }
    }

    /// The palette to use, given what the OS currently reports.
    pub const fn palette(self, system: WindowAppearance) -> theme::Palette {
        match self {
            Self::Dark => theme::Palette::Dark,
            Self::Light => theme::Palette::Light,
            Self::PastelNeon => theme::Palette::Neon,
            Self::System => match system {
                WindowAppearance::Dark | WindowAppearance::VibrantDark => theme::Palette::Dark,
                WindowAppearance::Light | WindowAppearance::VibrantLight => theme::Palette::Light,
            },
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Proxy {
    /// Where it comes from, as [`ProxyMode::slug`]; empty in files from before there was a choice.
    pub mode: String,
    /// The addresses for [`ProxyMode::Manual`].
    pub http: String,
    pub https: String,
    /// Hosts that bypass the proxy (`NO_PROXY`).
    #[serde(rename = "no_proxy")]
    pub bypass: String,
}

impl Proxy {
    pub fn mode(&self) -> ProxyMode {
        ProxyMode::from_settings(&self.mode, &self.manual())
    }

    fn manual(&self) -> proxy::Proxy {
        proxy::Proxy {
            http: self.http.clone(),
            https: self.https.clone(),
            bypass: self.bypass.clone(),
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each is an on/off setting of its own"
)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub appearance: Appearance,
    /// Path to the `podman` binary. Empty = auto-detect.
    pub podman_path: String,
    /// Path to the Podman API unix socket. Empty = auto-discover.
    pub socket_path: String,
    pub proxy: Proxy,
    /// How often the engine snapshot is refreshed, in seconds.
    pub poll_interval_secs: u64,
    /// Slug of the page shown at launch (see [`Page::slug`]).
    pub startup_page: String,
    /// Closing the window leaves Skie running (tray / menu bar, or the dock on macOS).
    pub run_in_background: bool,
    /// Show the tray (menu bar) icon. A Linux desktop may have no place for it.
    pub show_tray_icon: bool,
    /// Launch Skie when you log in.
    pub start_at_login: bool,
    /// When launched at login, go straight to the tray without opening a window.
    pub start_hidden: bool,
    /// Desktop notifications for finished tasks and engine changes while Skie isn't focused.
    pub notifications: bool,
    /// The notification that Skie keeps running after its window closed has been shown.
    pub told_background: bool,
    /// The first-run setup screen was seen and left with "Continue".
    pub setup_done: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            podman_path: String::new(),
            socket_path: String::new(),
            proxy: Proxy::default(),
            poll_interval_secs: Self::DEFAULT_POLL_SECS,
            startup_page: Page::Dashboard.slug().to_owned(),
            run_in_background: true,
            show_tray_icon: true,
            start_at_login: false,
            start_hidden: false,
            notifications: true,
            told_background: false,
            setup_done: false,
        }
    }
}

impl Settings {
    pub const DEFAULT_POLL_SECS: u64 = 3;
    pub const POLL_CHOICES: [u64; 6] = [1, 2, 3, 5, 10, 30];

    /// Reads settings from `path`. A missing or unparsable file yields the defaults (a corrupt
    /// file is reported on stderr and left in place until the next save).
    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).map_or_else(
            |_| Self::default(),
            |text| {
                serde_json::from_str(&text).unwrap_or_else(|e| {
                    eprintln!("skie: ignoring invalid {}: {e}", path.display());
                    Self::default()
                })
            },
        )
    }

    /// Writes settings atomically (temp file + rename) as pretty JSON.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, json + "\n")?;
        std::fs::rename(&tmp, path)
    }

    /// The refresh interval, clamped to a sane range so a hand-edited file can't spin the CPU.
    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.poll_interval_secs.clamp(1, 300))
    }

    pub fn podman_path_override(&self) -> Option<PathBuf> {
        non_empty(&self.podman_path).map(PathBuf::from)
    }

    pub fn socket_override(&self) -> Option<PathBuf> {
        non_empty(&self.socket_path).and_then(skie_podman::transport::parse_endpoint)
    }

    pub fn startup(&self) -> Page {
        Page::from_slug(&self.startup_page).unwrap_or(Page::Dashboard)
    }
}

fn non_empty(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()).then_some(s)
}

/// `<config dir>/skie/settings.json`, or `$SKIE_CONFIG_DIR/settings.json`.
pub fn config_path() -> Option<PathBuf> {
    let dir = match std::env::var_os("SKIE_CONFIG_DIR") {
        Some(d) => PathBuf::from(d),
        None => dirs::config_dir()?.join("skie"),
    };
    Some(dir.join("settings.json"))
}

/// The global holder: current settings plus where they are persisted.
pub struct Store {
    pub settings: Settings,
    path: Option<PathBuf>,
}

impl Global for Store {}

/// Loads settings, installs the global and applies engine-side overrides. Call once at startup.
pub fn init(cx: &mut App) {
    init_at(cx, config_path());
}

/// [`init`] with an explicit settings file (tests use a private one per app instance).
pub fn init_at(cx: &mut App, path: Option<PathBuf>) {
    let settings = path.as_deref().map(Settings::load_from).unwrap_or_default();
    apply_overrides(&settings);
    cx.set_global(Store { settings, path });
    // The window doesn't exist yet; `apply_appearance` runs again once it does.
    let palette = get(cx).appearance.palette(cx.window_appearance());
    theme::set_palette(palette);
    Theme::change(mode(palette.is_dark()), None, cx);
    theme::apply_to_components(cx);
    crate::a11y::apply_to_theme(cx);
}

/// The settings file in use.
#[cfg(test)]
pub fn file(cx: &App) -> Option<PathBuf> {
    cx.global::<Store>().path.clone()
}

pub fn get(cx: &App) -> &Settings {
    &cx.global::<Store>().settings
}

/// Mutates settings and persists them if anything changed. Returns whether it changed.
pub fn update(cx: &mut App, f: impl FnOnce(&mut Settings)) -> bool {
    let store = cx.global_mut::<Store>();
    let before = store.settings.clone();
    f(&mut store.settings);
    if store.settings == before {
        return false;
    }
    if let Some(path) = &store.path
        && let Err(e) = store.settings.save_to(path)
    {
        eprintln!("skie: could not save {}: {e}", path.display());
    }
    true
}

const fn mode(dark: bool) -> ThemeMode {
    if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    }
}

/// Pushes the Podman binary and proxy preferences into `skie-podman`.
pub fn apply_overrides(settings: &Settings) {
    machine::set_podman_path(settings.podman_path_override());
    proxy::set(settings.proxy.mode(), settings.proxy.manual());
    skie_release::update::prepare_downloads(|curl| {
        proxy::add_to(curl);
    });
}

/// Resolves the appearance preference (consulting the OS for "System") and switches both Skie's
/// palette and gpui-component's theme.
pub fn apply_appearance(window: &mut Window, cx: &mut App) {
    let palette = get(cx).appearance.palette(window.appearance());
    theme::set_palette(palette);
    Theme::change(mode(palette.is_dark()), Some(window), cx);
    theme::apply_to_components(cx);
    crate::a11y::apply_to_theme(cx);
}

/// The Settings page. Owns the text inputs; the values themselves live in the global [`Store`].
pub struct SettingsView {
    engine: Entity<Engine>,
    podman: Entity<InputState>,
    socket: Entity<InputState>,
    http: Entity<InputState>,
    https: Entity<InputState>,
    no_proxy: Entity<InputState>,
    /// What this computer says about its proxy, once it answered.
    system_proxy: Option<String>,
    /// Why the last background change (login item) didn't apply, if it didn't.
    background_note: Option<String>,
    /// How this copy of Skie updates itself (worked out once, in the background).
    update_method: Option<String>,
    _subs: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(engine: Entity<Engine>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let s = get(cx).clone();
        let input = |window: &mut Window, cx: &mut Context<'_, Self>, value: &str, hint: &str| {
            let (value, hint) = (value.to_owned(), hint.to_owned());
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .placeholder(hint)
            })
        };
        let podman = input(
            window,
            cx,
            &s.podman_path,
            "Auto-detect, e.g. /opt/podman/bin/podman",
        );
        let socket = input(
            window,
            cx,
            &s.socket_path,
            "Auto-discover, e.g. /run/user/1000/podman/podman.sock",
        );
        let http = input(window, cx, &s.proxy.http, "http://proxy.example.com:3128");
        let https = input(window, cx, &s.proxy.https, "http://proxy.example.com:3128");
        let no_proxy = input(window, cx, &s.proxy.bypass, "localhost,127.0.0.1,.internal");

        let subs = [&podman, &socket, &http, &https, &no_proxy]
            .into_iter()
            .map(|state| {
                cx.subscribe_in(state, window, |this, _, ev: &InputEvent, _, cx| match ev {
                    // Persist as you type; touch the engine only once editing settles.
                    InputEvent::Change => {
                        this.sync_inputs(cx);
                    }
                    InputEvent::PressEnter { .. } | InputEvent::Blur => this.apply_engine(cx),
                    InputEvent::Focus => {}
                })
            })
            .collect();

        Self::look_up_proxy(cx);
        // Detecting the install kind may ask dpkg/rpm, so keep it off the UI thread.
        cx.spawn(async move |this, cx| {
            let method = cx
                .background_executor()
                .spawn(async {
                    skie_release::autoupdate::describe(&skie_release::autoupdate::detect())
                })
                .await;
            this.update(cx, |this, cx| {
                this.update_method = Some(method);
                cx.notify();
            })
            .ok();
        })
        .detach();

        Self {
            engine,
            podman,
            socket,
            http,
            https,
            no_proxy,
            system_proxy: None,
            background_note: None,
            update_method: None,
            _subs: subs,
        }
    }

    /// Asks this computer for its proxy again, for the note under the choice.
    fn look_up_proxy(cx: &Context<'_, Self>) {
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async { proxy::describe_system() })
                .await;
            this.update(cx, |this, cx| {
                this.system_proxy = Some(found);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn choose_proxy(&self, mode: ProxyMode, cx: &mut Context<'_, Self>) {
        update(cx, |s| mode.slug().clone_into(&mut s.proxy.mode));
        if mode == ProxyMode::System {
            Self::look_up_proxy(cx);
        }
        self.apply_engine(cx);
    }

    /// The "Proxy" card: where the proxy comes from, and the addresses if it is typed.
    fn proxy_section(&self, cx: &Context<'_, Self>) -> Div {
        let mode = get(cx).proxy.mode();
        let choice = chip_group().children(ProxyMode::ALL.map(|m| {
            chip(format!("proxy-{}", m.slug()), m.label(), m == mode)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.choose_proxy(m, cx)))
        }));
        let note = |text: String| div().text_xs().text_color(theme::text_faint()).child(text);
        let card = section(
            "Proxy",
            "For pulls and Skie's own downloads. A Podman machine takes over a change when it next starts from Skie.",
        )
        .child(choice);
        match mode {
            ProxyMode::System => card.child(note(
                self.system_proxy
                    .clone()
                    .unwrap_or_else(|| "Looking for this computer's proxy…".into()),
            )),
            ProxyMode::Manual => card
                .child(field("HTTP proxy", &self.http, None))
                .child(field("HTTPS proxy", &self.https, None))
                .child(field("Hosts reached without it", &self.no_proxy, None)),
            ProxyMode::Off => card.child(note(
                "Everything connects directly, even if the environment names a proxy.".into(),
            )),
        }
    }

    /// Copies the input boxes into the persisted settings.
    fn sync_inputs(&self, cx: &mut Context<'_, Self>) {
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let (podman, socket) = (read(&self.podman), read(&self.socket));
        let (http, https, no_proxy) = (read(&self.http), read(&self.https), read(&self.no_proxy));
        update(cx, |s| {
            s.podman_path = podman;
            s.socket_path = socket;
            // Typing an address must not change where the proxy comes from.
            s.proxy = Proxy {
                mode: s.proxy.mode().slug().to_owned(),
                http,
                https,
                bypass: no_proxy,
            };
        });
        cx.notify();
    }

    /// Re-applies binary/proxy/socket overrides and reconnects to the engine.
    fn apply_engine(&self, cx: &mut Context<'_, Self>) {
        let settings = get(cx).clone();
        apply_overrides(&settings);
        self.engine.update(cx, Engine::reconnect);
        cx.notify();
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        update(cx, |s| *s = Settings::default());
        for state in [
            &self.podman,
            &self.socket,
            &self.http,
            &self.https,
            &self.no_proxy,
        ] {
            state.update(cx, |s, cx| s.set_value("", window, cx));
        }
        apply_appearance(window, cx);
        self.apply_engine(cx);
        self.apply_background(cx);
    }

    /// Applies tray / login-item changes and remembers a failure to show under the toggles.
    fn apply_background(&mut self, cx: &mut Context<'_, Self>) {
        self.background_note = background::settings_changed(cx).err();
        cx.notify();
    }
}

/// What the Settings page asks of the window around it.
pub enum SettingsEvent {
    /// Open the first-run setup screen again.
    RunSetup,
    /// Open the Troubleshooting page.
    Troubleshoot,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

/// The card that leads to the setup and troubleshooting screens.
fn setup_section(cx: &Context<'_, SettingsView>) -> Div {
    section(
        "Setup",
        "Check Podman, its engine, Quadlets, Compose and Kubernetes again, with a fix for anything missing. If Podman is there but does not work, see Troubleshooting.",
    )
    .child(
        div()
            .flex()
            .gap_2()
            .child(
                ui::button("settings-run-setup", "Run setup again", Kind::Subtle, false).on_click(
                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::RunSetup)),
                ),
            )
            .child(
                ui::button("settings-troubleshoot", "Troubleshooting", Kind::Subtle, false)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::Troubleshoot);
                    })),
            ),
    )
}

/// A labelled switch row. `id` doubles as the test selector.
fn toggle(
    id: &str,
    label: &str,
    hint: &str,
    on: bool,
    handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> Div {
    let selector = id.to_owned();
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().text_sm().child(label.to_owned()))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_dim())
                        .child(hint.to_owned()),
                ),
        )
        .child(div().flex_none().debug_selector(move || selector).map(|d| {
            if theme::is_neon() {
                d.child(neon_switch(id, on, handler))
            } else {
                d.child(
                    Switch::new(eid(id.to_owned()))
                        .checked(on)
                        .on_click(handler),
                )
            }
        }))
}

/// Pastel neon's switch: a 2px outline with a grey knob when off, a mint fill with a black knob
/// when on. gpui-component's `Switch` cannot draw an outline or a per-state knob colour.
fn neon_switch(
    id: &str,
    on: bool,
    handler: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    div()
        .id(eid(id.to_owned()))
        .flex()
        .items_center()
        .when(on, Styled::justify_end)
        .w(px(48.))
        .h(px(28.))
        .px(px(3.))
        .rounded_full()
        .border_2()
        .clickable_outlined()
        .when(on, |d| {
            d.bg(theme::green())
                .border_color(theme::green())
                .shadow(ui::glow(theme::green()))
        })
        .when(!on, |d| d.border_color(theme::border_strong()))
        .child(div().size(px(18.)).rounded_full().bg(if on {
            theme::on_accent()
        } else {
            theme::gray()
        }))
        .on_click(move |_, window, cx| handler(&!on, window, cx))
}

/// The frame around a row of [`chip`]s: pastel neon draws them as one segmented control (a 2px
/// outline on the page background); the other themes space them apart.
fn chip_group() -> Div {
    let mut d = div().flex().flex_wrap();
    if theme::is_neon() {
        // Hug the segments instead of stretching across the card.
        d.style().align_self = Some(gpui::AlignSelf::FlexStart);
        d.gap_1()
            .p(px(3.))
            .rounded(px(12.))
            .border_2()
            .border_color(theme::border())
            .bg(theme::bg())
    } else {
        d.gap_2()
    }
}

/// A selectable pill, used for single-choice settings.
fn chip(id: String, label: &str, selected: bool) -> gpui::Stateful<Div> {
    let selector = id.clone();
    div()
        .id(eid(id))
        .debug_selector(move || selector)
        .px_3()
        .py_1()
        .rounded_md()
        .text_xs()
        .clickable_outlined()
        .border_2()
        .when(selected, |d| {
            d.bg(theme::accent())
                .border_color(theme::accent())
                .text_color(theme::on_accent())
        })
        .when(theme::is_neon(), |d| {
            // A segment of the group's outline: no border of its own until focused.
            d.rounded(px(9.))
                .font_weight(FontWeight::SEMIBOLD)
                .map(|d| {
                    if selected {
                        d.shadow(ui::glow(theme::accent()))
                    } else {
                        d.border_color(gpui::rgba(0))
                            .text_color(theme::text_dim())
                            .hover(|s| s.bg(theme::row_hover()).text_color(theme::text()))
                    }
                })
        })
        .when(!selected && !theme::is_neon(), |d| {
            d.bg(theme::surface())
                .border_color(theme::border())
                .text_color(theme::text())
                .hover(|s| s.bg(theme::surface_hover()))
        })
        .child(label.to_owned())
}

fn section(title: &str, hint: &str) -> Div {
    let neon = theme::is_neon();
    card().gap_3().when(neon, Styled::gap_4).child(
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .when(neon, Styled::text_lg)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child(hint.to_owned()),
            ),
    )
}

fn field(label: &str, input: &Entity<InputState>, note: Option<(String, gpui::Rgba)>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(theme::text_dim())
                .child(label.to_owned()),
        )
        .child(Input::new(input).border_2())
        .children(note.map(|(text, color)| div().text_xs().text_color(color).child(text)))
}

impl SettingsView {
    /// The "Updates" card: the opt-in update check and automatic updates.
    fn updates_section(&self, cx: &Context<'_, Self>) -> Div {
        // Update preferences live in ~/.skie/privacy.json (skie_release::Prefs), not settings.json.
        let prefs = skie_release::Prefs::load();
        let pref_toggle = |id: &'static str,
                           label: &str,
                           hint: &str,
                           on: bool,
                           set: fn(&mut skie_release::Prefs, bool)| {
            toggle(
                id,
                label,
                hint,
                on,
                cx.listener(move |_, checked: &bool, _, cx| {
                    let mut prefs = skie_release::Prefs::load();
                    set(&mut prefs, *checked);
                    if let Err(e) = prefs.save() {
                        eprintln!("skie: saving update preferences: {e}");
                    }
                    cx.notify();
                }),
            )
        };
        section(
            "Updates",
            "Skie asks GitHub for a newer release when it starts. Nothing is sent about you.",
        )
        .child(pref_toggle(
            "upd-check",
            "Check for updates",
            "Shows a notice when a newer version is released.",
            prefs.check_updates,
            |p, v| p.check_updates = v,
        ))
        .child(pref_toggle(
            "upd-auto",
            "Install updates automatically",
            "Downloads the new version in the background, checks it is signed by the Skie release key, and installs it when you restart or quit.",
            prefs.auto_update,
            |p, v| {
                p.auto_update = v;
                // Installing updates implies looking for them.
                p.check_updates |= v;
            },
        ))
        .children(
            self.update_method
                .clone()
                .map(|m| div().text_xs().text_color(theme::text_dim()).child(m)),
        )
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let s = get(cx).clone();

        let appearance = chip_group().children(Appearance::ALL.map(|a| {
            chip(
                format!("appearance-{}", a.label()),
                a.label(),
                s.appearance == a,
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                update(cx, |s| s.appearance = a);
                apply_appearance(window, cx);
                cx.notify();
            }))
        }));

        let poll = chip_group().children(Settings::POLL_CHOICES.map(|secs| {
            chip(
                format!("poll-{secs}"),
                &format!("{secs}s"),
                s.poll_interval_secs == secs,
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                update(cx, |s| s.poll_interval_secs = secs);
                cx.notify();
            }))
        }));

        let startup = chip_group().children(Page::ALL.map(|p| {
            chip(format!("startup-{}", p.slug()), p.label(), s.startup() == p).on_click(
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    update(cx, |s| p.slug().clone_into(&mut s.startup_page));
                    cx.notify();
                }),
            )
        }));

        let bg_toggle =
            |id: &'static str, label: &str, hint: &str, on: bool, set: fn(&mut Settings, bool)| {
                toggle(
                    id,
                    label,
                    hint,
                    on,
                    cx.listener(move |this, checked: &bool, _, cx| {
                        let checked = *checked;
                        update(cx, |s| set(s, checked));
                        this.apply_background(cx);
                    }),
                )
            };
        let tray_word = if cfg!(target_os = "macos") {
            "menu bar"
        } else {
            "system tray"
        };
        let tray_hint = if crate::titlebar::FREEDESKTOP {
            "Shows Podman's status and lets you start or stop machines. GNOME needs its AppIndicator extension for it."
        } else {
            "Shows Podman's status and lets you start or stop machines."
        };
        let background = section(
            "Background",
            "Keep Skie working with its window closed, like Podman Desktop.",
        )
        .child(bg_toggle(
            "bg-run",
            "Keep running when the window closes",
            if cfg!(target_os = "macos") {
                "Tasks finish and Podman stays watched; reopen from the menu bar or dock."
            } else {
                "Tasks finish and Podman stays watched; reopen from the tray or by starting Skie again."
            },
            s.run_in_background,
            |s, v| s.run_in_background = v,
        ))
        .child(bg_toggle(
            "bg-tray",
            &format!("Show {tray_word} icon"),
            tray_hint,
            s.show_tray_icon,
            |s, v| s.show_tray_icon = v,
        ))
            .child(bg_toggle(
                "bg-login",
                "Start Skie at login",
                "Adds a login item for this app.",
                s.start_at_login,
                |s, v| s.start_at_login = v,
            ))
            .child(bg_toggle(
                "bg-hidden",
                "Start hidden",
                "At login, start in the background without opening a window.",
                s.start_hidden,
                |s, v| s.start_hidden = v,
            ))
            .child(bg_toggle(
                "bg-notify",
                "Desktop notifications",
                "Tell me when a long task finishes or fails and when Podman stops, while Skie is in the background.",
                s.notifications,
                |s, v| s.notifications = v,
            ))
            .children(
                self.background_note
                    .clone()
                    .map(|n| div().text_xs().text_color(theme::red()).child(n)),
            );

        let updates = self.updates_section(cx);

        let podman_note = match (s.podman_path_override(), machine::find_podman()) {
            (Some(want), Some(found)) if found == want => {
                Some((format!("Using {}", found.display()), theme::green()))
            }
            (Some(want), found) => Some((
                format!(
                    "{} is not a file — {}",
                    want.display(),
                    found.map_or_else(
                        || "podman was not found".to_owned(),
                        |f| format!("falling back to {}", f.display())
                    )
                ),
                theme::amber(),
            )),
            (None, Some(found)) => Some((
                format!("Auto-detected {}", found.display()),
                theme::text_faint(),
            )),
            (None, None) => Some(("Podman was not found on this machine".into(), theme::red())),
        };
        let socket_note = s.socket_override().map(|p| {
            if skie_podman::transport::endpoint_exists(&p) {
                (format!("Using {}", p.display()), theme::green())
            } else {
                (format!("{} does not exist", p.display()), theme::amber())
            }
        });

        let config_note = config_path().map_or_else(
            || "No config directory available; settings are not persisted".into(),
            |p| format!("Saved automatically to {}", p.display()),
        );

        let reset = ui::button("settings-reset", "Reset to defaults", Kind::Subtle, false)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.reset(window, cx)));

        let body = div()
            .id("settings-scroll")
            .flex()
            .flex_col()
            .gap_3()
            .size_full()
            .overflow_y_scroll()
            .child(
                section("Appearance", "\"System\" follows your OS and switches live when it changes.")
                    .child(appearance),
            )
            .child(background)
            .child(updates)
            .child(
                section(
                    "Podman engine",
                    "Overrides for locating Podman. Leave empty to auto-detect. Press Enter or leave the field to apply.",
                )
                .child(field("Podman binary", &self.podman, podman_note))
                .child(field("API socket", &self.socket, socket_note)),
            )
            .child(self.proxy_section(cx))
            .child(
                section("Refresh interval", "How often containers, images and the rest are re-read from Podman.")
                    .child(poll),
            )
            .child(section("Startup page", "The page Skie opens on launch.").child(startup))
            .child(setup_section(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .pb_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .child(config_note),
                    )
                    .child(div().flex_none().child(reset)),
            );

        page("Settings", None, div(), body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skie-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("settings.json")
    }

    #[test]
    fn defaults_are_sensible() {
        let s = Settings::default();
        assert_eq!(s.appearance, Appearance::System);
        assert_eq!(s.poll_interval(), Duration::from_secs(3));
        assert_eq!(s.startup(), Page::Dashboard);
        assert!(s.run_in_background && s.show_tray_icon && s.notifications);
        assert!(!s.start_at_login && !s.start_hidden);
        assert_eq!(s.proxy.mode(), ProxyMode::System);
        assert_eq!(s.podman_path_override(), None);
    }

    #[test]
    fn json_round_trip() {
        let s = Settings {
            appearance: Appearance::Light,
            podman_path: "/opt/podman/bin/podman".into(),
            socket_path: "unix:///tmp/p.sock".into(),
            proxy: Proxy {
                mode: "manual".into(),
                http: "http://proxy:3128".into(),
                https: String::new(),
                bypass: "localhost".into(),
            },
            poll_interval_secs: 10,
            startup_page: "containers".into(),
            run_in_background: false,
            show_tray_icon: false,
            start_at_login: true,
            start_hidden: true,
            notifications: false,
            told_background: true,
            setup_done: true,
        };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains("\"appearance\":\"light\""));
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.startup(), Page::Containers);
        assert_eq!(back.socket_override(), Some(PathBuf::from("/tmp/p.sock")));
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let s: Settings = serde_json::from_str(r#"{"appearance":"dark"}"#).unwrap();
        assert_eq!(s.appearance, Appearance::Dark);
        assert_eq!(s.poll_interval_secs, Settings::DEFAULT_POLL_SECS);
        // Unknown keys (e.g. from a newer version) are ignored.
        let s: Settings = serde_json::from_str(r#"{"future":1,"proxy":{"http":"h"}}"#).unwrap();
        assert_eq!(s.proxy.http, "h");
        assert_eq!(s.proxy.https, "");
        // From before there was a choice.
        assert_eq!(s.proxy.mode(), ProxyMode::Manual);
    }

    #[test]
    fn unknown_startup_page_and_wild_interval_are_tamed() {
        let s: Settings =
            serde_json::from_str(r#"{"startup_page":"nope","poll_interval_secs":0}"#).unwrap();
        assert_eq!(s.startup(), Page::Dashboard);
        assert_eq!(s.poll_interval(), Duration::from_secs(1));
        let s: Settings = serde_json::from_str(r#"{"poll_interval_secs":99999}"#).unwrap();
        assert_eq!(s.poll_interval(), Duration::from_secs(300));
    }

    #[test]
    fn save_then_load_and_bad_files() {
        let path = temp_path("save");
        let s = Settings {
            appearance: Appearance::Dark,
            poll_interval_secs: 5,
            ..Settings::default()
        };
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), s);

        // Missing file -> defaults.
        assert_eq!(
            Settings::load_from(&path.with_file_name("absent.json")),
            Settings::default()
        );
        // Corrupt file -> defaults, no panic.
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn appearance_resolves_against_the_os() {
        use theme::Palette;
        assert_eq!(
            Appearance::Dark.palette(WindowAppearance::Light),
            Palette::Dark
        );
        assert_eq!(
            Appearance::Light.palette(WindowAppearance::Dark),
            Palette::Light
        );
        assert_eq!(
            Appearance::System.palette(WindowAppearance::Dark),
            Palette::Dark
        );
        assert_eq!(
            Appearance::System.palette(WindowAppearance::VibrantDark),
            Palette::Dark
        );
        assert_eq!(
            Appearance::System.palette(WindowAppearance::Light),
            Palette::Light
        );
        // Pastel neon ignores the OS and is a dark theme.
        assert_eq!(
            Appearance::PastelNeon.palette(WindowAppearance::Light),
            Palette::Neon
        );
        assert!(Palette::Neon.is_dark());
        // Stored as "pastel-neon" in settings.json.
        assert_eq!(
            serde_json::to_string(&Appearance::PastelNeon).unwrap(),
            "\"pastel-neon\""
        );
    }
}
