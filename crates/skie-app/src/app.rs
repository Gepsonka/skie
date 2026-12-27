//! Root view: window chrome, routing, sidebar, toasts, and the state shared by pages.

use crate::ui::Clickable as _;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

use futures::{StreamExt as _, channel::mpsc::unbounded};
use gpui::{
    ClickEvent, Context, Div, Entity, FocusHandle, FontWeight, IntoElement, Render, ScrollHandle,
    ScrollStrategy, Subscription, Task, Window, div, prelude::*, px, rems,
};
use gpui_component::input::{InputEvent, InputState};
use skie_extensions::Level;
use skie_podman::{CancelHandle, LogOptions, Processes};
use skie_release::{Prefs, UpdateInfo, autoupdate};
use skie_terminal::{Source, TerminalView};

use crate::{
    background::Core,
    connections::Seen,
    docker::DockerView,
    engine::{Connection, Engine},
    ext_page::ExtUi,
    extensions::Extensions,
    images::{BuildForm, OpsForm, RunForm},
    kube::KubeView,
    logview::{LogStatus, LogView},
    machines::MachinesView,
    menu,
    palette::{
        self, FocusSearch, GoToPage1, GoToPage2, GoToPage3, GoToPage4, GoToPage5, GoToPage6,
        GoToPage7, GoToPage8, GoToPage9, GoToPage10, GoToPage11, GoToPage12, GoToPage13,
        GoToPage14, GoToPage15, GoToPage16, GoToPage17, GoToPage18, OpenPalette, OpenSettings,
        Palette, Refresh,
    },
    quadlets::QuadletsView,
    registries::Registries,
    remotes::{LoginView, RemotesView},
    resources::Resources,
    selection::{SelectableText, Selection},
    settings::{self, SettingsEvent, SettingsView},
    setup_page::SetupState,
    sort::ListState,
    stats::StatsStore,
    tags::Tags,
    theme, titlebar,
    tools::ToolsView,
    transfers::Transfers,
    trouble::TroubleState,
    ui::{self, Kind, eid},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Containers,
    Images,
    Pods,
    Volumes,
    Networks,
    Secrets,
    Machines,
    Connections,
    Kubernetes,
    Docker,
    Tools,
    Tasks,
    Extensions,
    Settings,
    Compose,
    Registries,
    Quadlets,
}

impl Page {
    pub const ALL: [Self; 18] = [
        Self::Dashboard,
        Self::Containers,
        Self::Images,
        Self::Pods,
        Self::Volumes,
        Self::Networks,
        Self::Secrets,
        Self::Compose,
        Self::Registries,
        Self::Machines,
        Self::Connections,
        Self::Kubernetes,
        Self::Quadlets,
        Self::Docker,
        Self::Tools,
        Self::Tasks,
        Self::Extensions,
        Self::Settings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Dashboard => "Dashboard",
            Self::Containers => "Containers",
            Self::Images => "Images",
            Self::Pods => "Pods",
            Self::Volumes => "Volumes",
            Self::Networks => "Networks",
            Self::Secrets => "Secrets",
            Self::Machines => "Podman Machines",
            Self::Connections => "Connections",
            Self::Kubernetes => "Kubernetes",
            Self::Docker => "Docker Compatibility",
            Self::Tools => "CLI Tools",
            Self::Tasks => "Tasks",
            Self::Compose => "Compose",
            Self::Registries => "Registries",
            Self::Quadlets => "Quadlets",
            Self::Extensions => "Extensions",
            Self::Settings => "Settings",
        }
    }

    /// Stable identifier used in the persisted settings.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Dashboard => "dashboard",
            Self::Containers => "containers",
            Self::Images => "images",
            Self::Pods => "pods",
            Self::Volumes => "volumes",
            Self::Networks => "networks",
            Self::Secrets => "secrets",
            Self::Machines => "machines",
            Self::Connections => "connections",
            Self::Kubernetes => "kubernetes",
            Self::Docker => "docker",
            Self::Tools => "tools",
            Self::Tasks => "tasks",
            Self::Compose => "compose",
            Self::Registries => "registries",
            Self::Quadlets => "quadlets",
            Self::Extensions => "extensions",
            Self::Settings => "settings",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.slug() == slug)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Page(Page),
    Container(String),
    Run(String),
    /// Build an image from a Containerfile.
    Build,
    /// Tag and push the named local image.
    Image(String),
    /// One image's summary, history and inspect output, by id or name.
    ImageDetail(String),
    /// Load image archives or import a filesystem.
    ImageLoad,
    Pod(String),
    PodCreate,
    PlayKube,
    Volume(String),
    VolumeCreate,
    Network(String),
    NetworkCreate,
    /// The first-run checklist (see `setup_page.rs`).
    Setup,
    /// Why Podman cannot be reached (see `trouble.rs`).
    Troubleshooting,
    /// The form for a new secret, or for a new value of the named one.
    SecretCreate(Option<String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Summary,
    Logs,
    Processes,
    Kube,
    Inspect,
    Terminal,
    /// The main process, for containers with a terminal of their own.
    Attach,
}

pub struct Detail {
    pub tab: DetailTab,
    pub logs: LogView,
    pub logs_focus: FocusHandle,
    pub inspect: Option<Result<String, String>>,
    /// Reading `inspect` again after a change.
    pub inspect_task: Option<Task<()>>,
    pub seen: Option<Seen>,
    /// When `inspect` was last asked for.
    pub read_at: Option<Instant>,
    pub inspect_scroll: ScrollHandle,
    /// Opened lazily the first time the Terminal tab is shown; dropped when leaving the page.
    pub terminal: Option<Entity<TerminalView>>,
    /// The same for the Attach tab.
    pub attached: Option<Entity<TerminalView>>,
    /// Whether the main process has a terminal, so that it can be attached to.
    pub tty: bool,
    pub processes: Option<Result<Processes, String>>,
    /// Set while the Processes tab is shown.
    pub processes_task: Option<Task<()>>,
    task: Option<Task<()>>,
}

/// Cancels a followed log stream when dropped, so closing the page closes the connection.
struct LogFollower {
    cancel: Arc<Mutex<Option<CancelHandle>>>,
    stopped: Arc<AtomicBool>,
}

impl Drop for LogFollower {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        if let Some(handle) = self.cancel.lock().ok().and_then(|mut g| g.take()) {
            handle.cancel();
        }
    }
}

/// What the log reader thread reports back to the UI.
enum LogMsg {
    Data(Vec<u8>),
    Failed(String),
}

pub struct Skie {
    pub engine: Entity<Engine>,
    pub extensions: Entity<Extensions>,
    pub(crate) kube: Entity<KubeView>,
    pub(crate) quadlets: Entity<QuadletsView>,
    docker: Entity<DockerView>,
    pub(crate) tools: Entity<ToolsView>,
    pub machines_view: Entity<MachinesView>,
    pub(crate) login: Entity<LoginView>,
    pub(crate) remotes: Entity<RemotesView>,
    pub ext_ui: ExtUi,
    pub route: Route,
    pub filter: Entity<InputState>,
    pub pull: Entity<InputState>,
    pub detail: Detail,
    pub run: Option<RunForm>,
    /// A newer release found by the opt-in update check (shown as a dismissable toast).
    pub update: Option<UpdateInfo>,
    /// That release, downloaded and verified by automatic updates and ready to install.
    pub update_ready: Option<autoupdate::Prepared>,
    /// Why automatic updating did not get as far as `update_ready`, shown in the update toast.
    pub update_note: Option<String>,
    pub settings: Entity<SettingsView>,
    pub palette: Option<Palette>,
    /// Keeps keyboard focus inside the window so shortcuts work when no input is focused.
    pub focus: FocusHandle,
    /// Sort order and row selection of the list pages.
    pub lists: ListState,
    pub build_form: Option<BuildForm>,
    pub ops_form: Option<OpsForm>,
    /// Pull / push / build jobs with live progress.
    pub transfers: Entity<Transfers>,
    /// Pods / volumes / networks pages: forms, detail tabs, loaded text (see resources.rs).
    pub res: Resources,
    pub registries: Entity<Registries>,
    pub(crate) tags: Entity<Tags>,
    pub stats: Entity<StatsStore>,
    /// The setup screen's checks and messages.
    pub setup: SetupState,
    pub trouble: TroubleState,
    _subs: Vec<Subscription>,
}

impl Skie {
    pub fn new(core: Core, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let Core {
            engine,
            extensions,
            transfers,
            forwards,
        } = core;
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        let pull = cx
            .new(|cx| InputState::new(window, cx).placeholder("Image to pull, e.g. nginx:alpine"));
        let machines_view = cx.new(|cx| MachinesView::new(engine.clone(), window, cx));
        let login = cx.new(|cx| LoginView::new(engine.clone(), window, cx));
        let remotes = cx.new(|cx| RemotesView::new(engine.clone(), login.clone(), window, cx));
        let settings_view = cx.new(|cx| SettingsView::new(engine.clone(), window, cx));
        let focus = cx.focus_handle();
        let registries = cx.new(|cx| Registries::new(window, cx));
        let stats = cx.new(|cx| StatsStore::new(engine.clone(), cx));
        let tags = cx.new(|cx| Tags::new(window, cx));
        let search_input = registries.read(cx).search.clone();
        let subs = vec![
            // Leaving a page removes whatever had focus on it (a terminal, a log). Without this
            // no shortcut would reach Skie until the next click.
            cx.on_focus_lost(window, |this: &mut Self, window, _| {
                this.focus.focus(window);
            }),
            // A downloaded update that needs no password prompt is installed when Skie quits.
            cx.on_app_quit(|this: &mut Self, _| {
                let ready = this
                    .update_ready
                    .take()
                    .filter(|p| p.kind.installs_silently());
                async move {
                    if let Some(update) = ready
                        && let Err(e) = autoupdate::install(&update, false)
                    {
                        eprintln!("skie: {e}");
                    }
                }
            }),
            // Follow the OS light/dark switch live while the preference is "System".
            cx.observe_window_appearance(window, |_, window, cx| {
                settings::apply_appearance(window, cx);
            }),
            cx.observe(&engine, |this, _, cx| {
                this.setup_engine_changed(cx);
                this.trouble_engine_changed(cx);
                this.container_engine_changed(cx);
                cx.notify();
            }),
            cx.subscribe_in(
                &settings_view,
                window,
                |this, _, ev: &SettingsEvent, window, cx| match ev {
                    SettingsEvent::RunSetup => this.go(Route::Setup, window, cx),
                    SettingsEvent::Troubleshoot => this.go(Route::Troubleshooting, window, cx),
                },
            ),
            cx.observe(&transfers, |_, _, cx| cx.notify()),
            cx.observe(&registries, |_, _, cx| cx.notify()),
            cx.observe(&tags, |_, _, cx| cx.notify()),
            cx.observe(&stats, |_, _, cx| cx.notify()),
            cx.subscribe_in(&search_input, window, |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.search_registry(cx);
                }
            }),
            cx.observe(&extensions, |_, _, cx| cx.notify()),
            cx.subscribe_in(&filter, window, |_, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&pull, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.pull_image(window, cx);
                }
            }),
        ];

        // Dev convenience: `SKIE_PAGE=containers cargo run` opens straight to that page.
        let wanted = std::env::var("SKIE_PAGE")
            .unwrap_or_default()
            .to_lowercase();
        let forced = Page::ALL
            .into_iter()
            .find(|p| !wanted.is_empty() && p.label().to_lowercase().contains(&wanted));
        let page = forced.unwrap_or_else(|| settings::get(cx).startup());
        // The first launch opens the setup checklist, unless a dev override asks for something else.
        let dev_open = std::env::var("SKIE_OPEN").is_ok_and(|v| !v.is_empty());
        let first_run = !settings::get(cx).setup_done && forced.is_none() && !dev_open;

        let kube = cx.new(|cx| KubeView::new(engine.clone(), forwards, window, cx));
        let quadlets = cx.new(|cx| QuadletsView::new(engine.clone(), window, cx));
        let docker = cx.new(|cx| DockerView::new(engine.clone(), cx));
        let tools = cx.new(|_| ToolsView::new(engine.clone()));
        let ext_ui = ExtUi::new(window, cx);
        let mut this = Self {
            engine,
            extensions,
            kube,
            quadlets,
            docker,
            tools,
            machines_view,
            login,
            remotes,
            ext_ui,
            route: Route::Page(page),
            filter,
            pull,
            detail: Detail {
                tab: DetailTab::Summary,
                logs: LogView::new(),
                logs_focus: cx.focus_handle(),
                inspect: None,
                inspect_task: None,
                seen: None,
                read_at: None,
                inspect_scroll: ScrollHandle::new(),
                terminal: None,
                attached: None,
                tty: false,
                processes: None,
                processes_task: None,
                task: None,
            },
            run: None,
            update: None,
            update_ready: None,
            update_note: None,
            settings: settings_view,
            palette: None,
            focus,
            lists: ListState::default(),
            build_form: None,
            ops_form: None,
            transfers,
            res: Resources::default(),
            registries,
            tags,
            stats,
            setup: SetupState::default(),
            trouble: TroubleState::default(),
            _subs: subs,
        };
        settings::apply_appearance(window, cx);
        this.focus.focus(window);
        Self::check_for_update(cx);
        this.sync_stats(cx);
        if first_run {
            this.go(Route::Setup, window, cx);
        }
        this.dev_open(window, cx);
        this
    }

    /// Opt-in (see `skie_release::Prefs`): asks GitHub once whether a newer release exists and
    /// shows a notice. With automatic updates on, it also downloads and verifies the release in
    /// the background (see `skie_release::autoupdate`) and offers "Restart to update".
    fn check_for_update(cx: &Context<'_, Self>) {
        let prefs = Prefs::load();
        if !prefs.check_updates {
            return;
        }
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async { skie_release::check_for_update(env!("CARGO_PKG_VERSION")) })
                .await;
            let Ok(found) = found else { return };
            if found.is_none() {
                // Up to date: anything left in the download folder is from finished updates.
                cx.background_executor()
                    .spawn(async { autoupdate::clean_downloads(None) })
                    .await;
            }
            let Some(info) = found else { return };
            let fetch = prefs.auto_update.then(|| info.clone());
            this.update(cx, |this, cx| {
                this.update = Some(info);
                cx.notify();
            })
            .ok();
            let Some(info) = fetch else { return };
            let prepared = cx
                .background_executor()
                .spawn(async move {
                    let kind = autoupdate::detect();
                    autoupdate::clean_downloads(Some(&info.version));
                    autoupdate::prepare(&info, &kind, &autoupdate::download_dir())
                })
                .await;
            this.update(cx, |this, cx| {
                match prepared {
                    Ok(ready) => this.update_ready = Some(ready),
                    Err(e) => this.update_note = Some(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "Restart to update": installs the verified download, then quits so the new version can
    /// start (on Windows the installer runs once Skie has exited).
    fn install_update(&mut self, cx: &mut Context<'_, Self>) {
        let Some(ready) = self.update_ready.clone() else {
            return;
        };
        self.update_note = Some(format!("Installing Skie {}…", ready.version));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { autoupdate::install(&ready, true) })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(()) => {
                    // Already installed: nothing is left to do when the app quits.
                    this.update_ready = None;
                    cx.quit();
                }
                Err(e) => {
                    this.update_note = Some(e.to_string());
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Dev convenience for screenshots: `SKIE_OPEN=palette[:query]`, `run:nginx`, `build`, `image:<ref>`,
    /// `container:<name>[:logs|inspect|terminal]`, `volume:<name>`, `network:<name>`, `pod-create`,
    /// `play-kube`, `volume-create`, `network-create`, `setup`, `troubleshooting`.
    fn dev_open(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Ok(spec) = std::env::var("SKIE_OPEN") else {
            return;
        };
        match parse_dev_open(&spec) {
            (Some("run"), Some(image)) => self.go(Route::Run(image.to_owned()), window, cx),
            (Some("palette"), query) => {
                self.open_palette(window, cx);
                if let (Some(q), Some(p)) = (query, &self.palette) {
                    let q = q.to_owned();
                    p.input.update(cx, |s, cx| s.set_value(q, window, cx));
                }
            }
            (Some("build"), _) => self.go(Route::Build, window, cx),
            (Some("image"), Some(image)) => self.go(Route::Image(image.to_owned()), window, cx),
            (Some("image-detail"), Some(image)) => {
                self.go(Route::ImageDetail(image.to_owned()), window, cx);
            }
            (Some("secret-create"), _) => self.go(Route::SecretCreate(None), window, cx),
            (Some("image-load"), _) => self.go(Route::ImageLoad, window, cx),
            (Some("pod-create"), _) => self.go(Route::PodCreate, window, cx),
            (Some("play-kube"), _) => self.go(Route::PlayKube, window, cx),
            (Some("volume-create"), _) => self.go(Route::VolumeCreate, window, cx),
            (Some("network-create"), _) => self.go(Route::NetworkCreate, window, cx),
            (Some("setup"), _) => self.go(Route::Setup, window, cx),
            (Some("troubleshooting"), _) => self.go(Route::Troubleshooting, window, cx),
            (Some("volume"), Some(name)) => self.go(Route::Volume(name.to_owned()), window, cx),
            (Some("network"), Some(name)) => self.go(Route::Network(name.to_owned()), window, cx),
            (Some("container"), Some(target)) => {
                let (name, tab) = split_container_target(target);
                let tab = match tab {
                    Some("logs") => DetailTab::Logs,
                    Some("inspect") => DetailTab::Inspect,
                    Some("processes") => DetailTab::Processes,
                    Some("kube") => DetailTab::Kube,
                    Some("terminal") => DetailTab::Terminal,
                    _ => DetailTab::Summary,
                };
                let name = name.to_owned();
                // The engine snapshot isn't loaded yet, so resolve the name by polling briefly.
                cx.spawn_in(window, async move |this, cx| {
                    for _ in 0..40 {
                        let found = this
                            .update(cx, |this, cx| {
                                this.engine
                                    .read(cx)
                                    .snapshot
                                    .containers
                                    .iter()
                                    .find(|c| c.name() == name)
                                    .map(|c| c.id.clone())
                            })
                            .ok()
                            .flatten();
                        if let Some(id) = found {
                            this.update_in(cx, |this, window, cx| {
                                this.go(Route::Container(id), window, cx);
                                this.set_tab(tab, cx);
                            })
                            .ok();
                            return;
                        }
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(250))
                            .await;
                    }
                })
                .detach();
            }
            _ => {}
        }
    }

    pub fn go(&mut self, route: Route, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.filter.update(cx, |s, cx| s.set_value("", window, cx));
        self.detail.task = None;
        self.detail.tab = DetailTab::Summary;
        self.detail.logs = LogView::new();
        self.detail.inspect = None;
        self.detail.inspect_task = None;
        self.detail.seen = None;
        self.detail.read_at = None;
        self.detail.terminal = None;
        self.detail.attached = None;
        self.detail.tty = false;
        self.detail.processes_task = None;
        self.run = None;
        self.res = Resources::default();
        self.lists.clear_selections();
        self.build_form = None;
        self.ops_form = None;
        self.tags.update(cx, Tags::close);
        match &route {
            Route::Run(image) => self.run = Some(RunForm::new(image, window, cx)),
            Route::Page(Page::Connections) => self.remotes.update(cx, RemotesView::reload),
            Route::Page(Page::Tools) => self.tools.update(cx, ToolsView::reload),
            Route::Build => self.build_form = Some(BuildForm::new(window, cx)),
            Route::Image(source) => self.ops_form = Some(OpsForm::new(source, window, cx)),
            _ => {}
        }
        let container = match &route {
            Route::Container(id) => Some(id.clone()),
            _ => None,
        };
        self.route = route;
        self.sync_stats(cx);
        if let Some(id) = container {
            self.watch_container(id, cx);
            self.container_engine_changed(cx);
        }
        self.enter_resource_route(window, cx);
        if self.route == Route::Setup {
            self.start_setup_checks(cx);
        }
        self.trouble = TroubleState::default();
        if self.route == Route::Troubleshooting {
            self.start_diagnosis(cx);
        }
        cx.notify();
    }

    pub fn set_tab(&mut self, tab: DetailTab, cx: &mut Context<'_, Self>) {
        self.detail.tab = tab;
        match tab {
            DetailTab::Terminal => self.open_terminal(false, cx),
            DetailTab::Attach => self.open_terminal(true, cx),
            _ => {}
        }
        self.detail.processes_task = None;
        if tab == DetailTab::Processes {
            self.watch_processes(cx);
        }
        // The container may have changed since it was last generated.
        if tab == DetailTab::Kube {
            self.load_kube(cx);
        }
        cx.notify();
    }

    /// Creates the terminal view for the open container if it is running and none exists yet: its
    /// main process, or a new shell.
    fn open_terminal(&mut self, attach: bool, cx: &mut Context<'_, Self>) {
        let Route::Container(id) = &self.route else {
            return;
        };
        let open = if attach {
            &self.detail.attached
        } else {
            &self.detail.terminal
        };
        if open.is_some() {
            return;
        }
        let engine = self.engine.read(cx);
        let running = engine
            .snapshot
            .containers
            .iter()
            .any(|c| &c.id == id && c.is_running());
        let Some(client) = engine.client().filter(|_| running) else {
            return;
        };
        let source = if attach {
            Source::Main(client, id.clone())
        } else {
            Source::Shell(client, id.clone())
        };
        let view = Some(cx.new(|cx| TerminalView::new(source, ui::terminal_palette(), cx)));
        if attach {
            self.detail.attached = view;
        } else {
            self.detail.terminal = view;
        }
    }

    /// Fetches inspect once and follows the container's logs while the page is open.
    ///
    /// The log stream is a blocking read, so it lives on its own thread and hands chunks to this
    /// task through a channel. When the container stops the stream ends; we wait for it to run
    /// again and reattach (showing only new output).
    fn watch_container(&mut self, id: String, cx: &Context<'_, Self>) {
        self.detail.task = Some(cx.spawn(async move |this, cx| {
            let mut first = true;
            let mut inspected = false;
            loop {
                let client = this
                    .update(cx, |this, cx| this.engine.read(cx).client())
                    .ok()
                    .flatten();
                let Some(client) = client else {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    continue;
                };
                if !inspected {
                    let (c, cid) = (client.clone(), id.clone());
                    let inspect = cx
                        .background_executor()
                        .spawn(async move { c.inspect_container(&cid) })
                        .await;
                    inspected = true;
                    let ok = this.update(cx, |this, cx| {
                        this.detail.tty = inspect.as_deref().is_ok_and(has_tty);
                        this.detail.inspect = Some(inspect.map_err(|e| e.to_string()));
                        cx.notify();
                    });
                    if ok.is_err() {
                        return;
                    }
                }

                // Reattaching after a restart only wants output from now on.
                let opts = LogOptions {
                    tail: Some(if first { 500 } else { 0 }),
                    since: None,
                    follow: true,
                };
                first = false;
                let (tx, mut rx) = unbounded::<LogMsg>();
                let follower = LogFollower {
                    cancel: Arc::default(),
                    stopped: Arc::default(),
                };
                {
                    let (c, cid) = (client.clone(), id.clone());
                    let (cancel, stopped) =
                        (Arc::clone(&follower.cancel), Arc::clone(&follower.stopped));
                    std::thread::spawn(move || {
                        let mut stream = match c.stream_logs(&cid, &opts) {
                            Ok(s) => s,
                            Err(e) => {
                                let _ = tx.unbounded_send(LogMsg::Failed(e.to_string()));
                                return;
                            }
                        };
                        if let Ok(mut slot) = cancel.lock() {
                            *slot = Some(stream.cancel_handle());
                        }
                        if stopped.load(Ordering::SeqCst) {
                            return;
                        }
                        loop {
                            match stream.read_chunk() {
                                Ok(Some(bytes)) => {
                                    if tx.unbounded_send(LogMsg::Data(bytes)).is_err() {
                                        return;
                                    }
                                }
                                Ok(None) => return,
                                Err(e) => {
                                    let _ = tx.unbounded_send(LogMsg::Failed(e.to_string()));
                                    return;
                                }
                            }
                        }
                    });
                }

                let ok = this.update(cx, |this, cx| {
                    this.detail.logs.status = LogStatus::Streaming;
                    cx.notify();
                });
                if ok.is_err() {
                    return;
                }
                let mut failure = None;
                while let Some(msg) = rx.next().await {
                    // Drain whatever else is already queued so a burst costs one repaint.
                    let mut batch = vec![msg];
                    while let Ok(next) = rx.try_recv() {
                        batch.push(next);
                    }
                    let ok = this.update(cx, |this, cx| {
                        let mut failed = None;
                        for msg in batch {
                            match msg {
                                LogMsg::Data(bytes) => this.detail.logs.push(&bytes),
                                LogMsg::Failed(e) => failed = Some(e),
                            }
                        }
                        this.follow_logs();
                        cx.notify();
                        failed
                    });
                    match ok {
                        Ok(failed) => failure = failure.or(failed),
                        Err(_) => return,
                    }
                }
                drop(follower);

                let ok = this.update(cx, |this, cx| {
                    this.detail.logs.status = failure
                        .as_ref()
                        .map_or(LogStatus::Ended, |e| LogStatus::Error(e.clone()));
                    cx.notify();
                });
                if ok.is_err() {
                    return;
                }
                // Wait for the container to run before reattaching.
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let running = this.update(cx, |this, cx| {
                        this.engine
                            .read(cx)
                            .snapshot
                            .containers
                            .iter()
                            .any(|c| c.id == id && c.is_running())
                    });
                    match running {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(_) => return,
                    }
                }
            }
        }));
    }

    /// Keeps the log list pinned to its newest line while following.
    pub fn follow_logs(&self) {
        let logs = &self.detail.logs;
        if logs.follow && !logs.is_empty() {
            logs.scroll
                .scroll_to_item(logs.len() - 1, ScrollStrategy::Bottom);
        }
    }

    pub fn pull_image(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let reference = self.pull.read(cx).value().trim().to_owned();
        if reference.is_empty() {
            return;
        }
        self.pull.update(cx, |s, cx| s.set_value("", window, cx));
        let engine = self.engine.clone();
        let logins = self.extensions.read(cx).registry_logins();
        self.transfers
            .update(cx, |t, cx| t.start_pull(&engine, reference, logins, cx));
    }

    /// The sidebar entry to highlight; none for the setup and troubleshooting screens.
    const fn active_page(&self) -> Option<Page> {
        Some(match &self.route {
            Route::Page(p) => *p,
            Route::Container(_) => Page::Containers,
            Route::Run(_)
            | Route::Build
            | Route::Image(_)
            | Route::ImageDetail(_)
            | Route::ImageLoad => Page::Images,
            Route::Pod(_) | Route::PodCreate | Route::PlayKube => Page::Pods,
            Route::Volume(_) | Route::VolumeCreate => Page::Volumes,
            Route::Network(_) | Route::NetworkCreate => Page::Networks,
            Route::SecretCreate(_) => Page::Secrets,
            Route::Setup | Route::Troubleshooting => return None,
        })
    }

    fn sidebar(&self, cx: &Context<'_, Self>) -> Div {
        let engine = self.engine.read(cx);
        let ext = self.extensions.read(cx);
        let snap = &engine.snapshot;
        let count = |p: Page| -> Option<usize> {
            match p {
                Page::Containers => Some(snap.containers.len()),
                Page::Images => Some(snap.images.len()),
                Page::Pods => Some(snap.pods.len()),
                Page::Volumes => Some(snap.volumes.len()),
                Page::Networks => Some(snap.networks.len()),
                Page::Secrets => Some(snap.secrets.len()),
                Page::Compose => Some(crate::compose::project_count(engine)),
                Page::Extensions => Some(ext.list.len()),
                Page::Tasks => Some(engine.tasks.running()).filter(|n| *n > 0),
                _ => None,
            }
        };
        let active_page = self.active_page();

        let neon = theme::is_neon();
        let items =
            Page::ALL.into_iter().map(|p| {
                let active = active_page == Some(p);
                let show_count = matches!(p, Page::Extensions | Page::Tasks) || engine.is_running();
                let color = if active {
                    theme::text()
                } else {
                    theme::text_dim()
                };
                let item = div()
                    .id(eid(format!("nav-{}", p.label())))
                    .debug_selector(|| format!("nav-{}", p.label()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .text_sm()
                    .text_color(color);
                // Pastel neon outlines the active page in lavender and lets it glow; every item keeps
                // a 2px border (transparent when inactive) so nothing shifts as the selection moves.
                let item = if neon {
                    item.rounded(px(10.))
                        .border_2()
                        .border_color(if active {
                            theme::accent()
                        } else {
                            gpui::rgba(0)
                        })
                        .clickable_outlined()
                        .when(active, |d| {
                            d.bg(theme::row_hover())
                                .font_weight(FontWeight::SEMIBOLD)
                                .shadow(ui::glow(theme::accent()))
                        })
                        .hover(|s| s.bg(theme::row_hover()))
                } else {
                    item.clickable()
                        .when(active, |d| {
                            d.bg(theme::surface_hover()).font_weight(FontWeight::MEDIUM)
                        })
                        .hover(|s| s.bg(theme::surface_hover()))
                };
                item.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.go(Route::Page(p), window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .children(crate::assets::page_icon(p.slug()).map(|path| {
                            gpui::svg().path(path).size_4().flex_none().text_color(
                                if active && neon {
                                    theme::accent()
                                } else {
                                    color
                                },
                            )
                        }))
                        .child(p.label()),
                )
                .children(count(p).filter(|_| show_count).map(|n| {
                    let d = div().text_xs().child(n.to_string());
                    // Pastel neon: running tasks are a lemon pill with a black count.
                    if neon && p == Page::Tasks {
                        d.flex()
                            .justify_center()
                            .min_w(px(22.))
                            .px_1()
                            .rounded_full()
                            .bg(theme::amber())
                            .text_color(theme::on_accent())
                            .font_weight(FontWeight::SEMIBOLD)
                    } else {
                        d.text_color(theme::text_faint())
                    }
                }))
            });

        let (dot, status) = connection_status(engine);
        let running_tasks = engine.tasks.running();
        div()
            .flex()
            .flex_col()
            .flex_none()
            // 220px at 100%; wider as text grows so entries and the shortcut hint still fit.
            .w(rems(13.75))
            .h_full()
            .bg(theme::sidebar())
            .border_r_2()
            .border_color(theme::divider())
            .child(
                div().px_2().py_2().child(
                    div()
                        .id("open-palette")
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1p5()
                        .rounded_md()
                        .text_xs()
                        .clickable_outlined()
                        .border_2()
                        .border_color(theme::border())
                        .text_color(theme::text_faint())
                        .hover(|s| s.bg(theme::surface_hover()))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_palette(window, cx);
                        }))
                        .child(div().min_w_0().truncate().child("Search commands…"))
                        .child(
                            div()
                                .flex_none()
                                .child(format!("{}K", palette::modifier_glyph())),
                        ),
                ),
            )
            .child(
                div()
                    .id("sidebar-items")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    // At large text sizes the list outgrows the window: scroll instead of cut off.
                    .overflow_y_scroll()
                    .gap_0p5()
                    .px_2()
                    // Room for the active item's glow, which the scroll area would clip.
                    .when(neon, Styled::py_2)
                    .children(items),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    // Pastel neon puts the status in its own outlined card instead of under a rule.
                    .when(!neon, |d| d.border_t_2().border_color(theme::border()))
                    .child(self.ext_status_area(cx))
                    .children((running_tasks > 0).then(|| {
                        div().text_xs().text_color(theme::amber()).child(format!(
                            "{running_tasks} task{} running…",
                            if running_tasks == 1 { "" } else { "s" }
                        ))
                    }))
                    .when(neon, |d| d.child(neon_status_card(engine)))
                    .when(!neon, |d| {
                        d.child(ui::badge(status, dot))
                            .children(engine.podman_version.clone().map(|v| {
                                div()
                                    .text_xs()
                                    .text_color(theme::text_faint())
                                    .child(format!("Podman {v}"))
                            }))
                    }),
            )
    }

    /// Bottom-right stack: engine errors plus messages shown by extensions.
    fn toasts(&self, cx: &Context<'_, Self>) -> Div {
        let toast = |border, text: String| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_lg()
                .bg(theme::surface())
                .border_2()
                .border_color(border)
                .text_sm()
                .child(div().flex_1().child(text))
        };
        let engine_err = self.engine.read(cx).last_error.clone().map(|err| {
            toast(theme::red(), err).child(
                ui::button("dismiss-error", "Dismiss", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.engine.update(cx, Engine::dismiss_error);
                    },
                )),
            )
        });

        let task_errors = self.engine.read(cx).tasks.undismissed_failures().map(|t| {
            let msg = match &t.state {
                crate::tasks::TaskState::Failed(m) => m.clone(),
                _ => String::new(),
            };
            let id = t.id;
            toast(theme::red(), format!("{} failed: {msg}", t.title)).child(
                ui::button(format!("dismiss-task-{id}"), "Dismiss", Kind::Subtle, false).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.engine.update(cx, |e, cx| e.dismiss_task(id, cx));
                    }),
                ),
            )
        });
        let notices = self
            .extensions
            .read(cx)
            .notices
            .clone()
            .into_iter()
            .map(|n| {
                let color = match n.level {
                    Level::Error => theme::red(),
                    Level::Warning => theme::amber(),
                    _ => theme::accent(),
                };
                let id = n.id;
                toast(color, n.text).child(
                    ui::button(
                        format!("dismiss-notice-{id}"),
                        "Dismiss",
                        Kind::Subtle,
                        false,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.extensions.update(cx, |e, cx| e.dismiss(id, cx));
                        },
                    )),
                )
            });
        let update = self.update.clone().map(|info| {
            let ready = self.update_ready.is_some();
            let text = if ready {
                format!("Skie {} is downloaded and verified.", info.version)
            } else {
                format!("Skie {} is available: {}", info.version, info.url)
            };
            let text = match &self.update_note {
                Some(note) => format!("{text} {note}"),
                None => text,
            };
            toast(theme::accent(), text)
                .when(ready, |t| {
                    t.child(
                        ui::button("install-update", "Restart to update", Kind::Primary, false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.install_update(cx);
                            })),
                    )
                })
                .child(
                    ui::button(
                        "dismiss-update",
                        if ready { "Later" } else { "Dismiss" },
                        Kind::Subtle,
                        false,
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        // A ready download stays ready: it is installed when Skie quits.
                        this.update = None;
                        cx.notify();
                    })),
                )
        });
        div()
            .absolute()
            .bottom_4()
            .right_4()
            .max_w(rems(32.5))
            .flex()
            .flex_col()
            .gap_2()
            .children(update)
            .children(engine_err)
            .children(task_errors)
            .children(notices)
    }
}

/// Pastel neon's sidebar status: a rounded, outlined card with a status dot (glowing while the
/// engine runs) and "`<machine or engine> · <state>`", on one line as in the design.
fn neon_status_card(engine: &Engine) -> Div {
    let default_machine = || {
        engine
            .machines
            .iter()
            .find(|m| m.default)
            .or_else(|| engine.machines.first())
            .map_or_else(|| "Podman".to_owned(), |m| m.name.clone())
    };
    let (color, lit, text) = match &engine.connection {
        Connection::Running => (
            theme::green(),
            true,
            format!(
                "{} · running",
                engine
                    .remote()
                    .map_or_else(default_machine, |remote| remote.name.clone())
            ),
        ),
        Connection::Ssh(_) => (
            theme::amber(),
            false,
            format!(
                "{} · not connected",
                engine.remote().map_or("SSH", |remote| &remote.name)
            ),
        ),
        Connection::Connecting => (theme::amber(), false, "Podman · connecting…".to_owned()),
        Connection::NoPodman => (theme::red(), false, "Podman not installed".to_owned()),
        Connection::NoMachine => (theme::amber(), false, "No Podman machine".to_owned()),
        Connection::MachineStopped(name) => (theme::gray(), false, format!("{name} · stopped")),
        Connection::MachineStarting(name) => (theme::amber(), false, format!("{name} · starting…")),
        Connection::Unreachable(_) => (theme::red(), false, "Podman · unreachable".to_owned()),
    };
    div()
        .debug_selector(|| "sidebar-status".to_owned())
        .flex()
        .items_center()
        .gap(px(10.))
        .mt_1()
        .p_3()
        .rounded(px(12.))
        .border_2()
        .border_color(theme::divider())
        .text_sm()
        .text_color(theme::text_dim())
        .child(ui::status_dot(color, lit))
        .child(div().min_w_0().truncate().child(text))
}

fn connection_status(engine: &Engine) -> (gpui::Rgba, String) {
    match &engine.connection {
        Connection::Running if let Some(remote) = engine.remote() => (
            theme::green(),
            format!(
                "{} · SSH{}",
                remote.name,
                if remote.read_only {
                    " · read-only"
                } else {
                    ""
                }
            ),
        ),
        Connection::Ssh(_) => (theme::amber(), "SSH engine not connected".into()),
        Connection::Running if engine.events_live => {
            (theme::green(), "Podman running · live".into())
        }
        Connection::Running => (theme::green(), "Podman running".into()),
        Connection::Connecting => (theme::amber(), "Connecting…".into()),
        Connection::NoPodman => (theme::red(), "Podman not installed".into()),
        Connection::NoMachine => (theme::amber(), "No machine".into()),
        Connection::MachineStopped(_) => (theme::gray(), "Machine stopped".into()),
        Connection::MachineStarting(_) => (theme::amber(), "Machine starting…".into()),
        Connection::Unreachable(_) => (theme::red(), "Engine unreachable".into()),
    }
}

/// Splits a `SKIE_OPEN` value into its verb and the rest. Only the first colon separates them, so
/// image references keep their tag (`run:docker.io/library/alpine:3.20`).
fn parse_dev_open(spec: &str) -> (Option<&str>, Option<&str>) {
    match spec.split_once(':') {
        Some((verb, rest)) => (Some(verb), Some(rest)),
        None if spec.is_empty() => (None, None),
        None => (Some(spec), None),
    }
}

/// `name` or `name:tab` for `SKIE_OPEN=container:...`; the tab is recognised by name so a name that
/// happens to contain a colon is not misread.
fn split_container_target(target: &str) -> (&str, Option<&str>) {
    match target.rsplit_once(':') {
        Some((name, tab))
            if matches!(
                tab,
                "summary" | "logs" | "processes" | "inspect" | "terminal"
            ) =>
        {
            (name, Some(tab))
        }
        _ => (target, None),
    }
}

/// Whether the main process of an inspected container has a terminal.
fn has_tty(inspect: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(inspect)
        .is_ok_and(|json| json.pointer("/Config/Tty") == Some(&true.into()))
}

/// The container's logs are the text that can be selected on this view.
impl SelectableText for Skie {
    fn selection(&self) -> &Selection {
        &self.detail.logs.selection
    }

    fn selection_mut(&mut self) -> &mut Selection {
        &mut self.detail.logs.selection
    }

    fn line_ids(&self) -> std::ops::Range<usize> {
        let logs = &self.detail.logs;
        logs.first_id()..logs.first_id() + logs.len()
    }

    fn lines(&self, ids: std::ops::Range<usize>) -> Vec<String> {
        let logs = &self.detail.logs;
        ids.map(|id| logs.line(id - logs.first_id())).collect()
    }

    /// New output would scroll the text away from under the pointer.
    fn on_drag(&mut self) {
        self.detail.logs.follow = false;
    }
}

impl Render for Skie {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let overlay = self.palette_overlay(cx);
        self.prune_selection(cx);
        if matches!(self.route, Route::Page(Page::Extensions)) {
            self.sync_ext_inputs(window, cx);
        }
        let engine = self.engine.read(cx);
        let content = match self.route.clone() {
            Route::Page(Page::Dashboard) => self.dashboard(engine, cx),
            Route::Page(Page::Containers) => self.containers(engine, cx),
            Route::Page(Page::Images) => self.images(engine, cx),
            Route::Page(Page::Pods) => self.pods(engine, cx),
            Route::Page(Page::Volumes) => self.volumes(engine, cx),
            Route::Page(Page::Networks) => self.networks(engine, cx),
            Route::Page(Page::Secrets) => self.secrets(engine, cx),
            Route::SecretCreate(replacing) => self.secret_create(replacing.as_deref(), cx),
            Route::Page(Page::Machines) => self.machines(engine, cx),
            Route::Page(Page::Connections) => div().size_full().child(self.remotes.clone()),
            Route::Page(Page::Kubernetes) => div().size_full().child(self.kube.clone()),
            Route::Page(Page::Quadlets) => div().size_full().child(self.quadlets.clone()),
            Route::Page(Page::Docker) => div().size_full().child(self.docker.clone()),
            Route::Page(Page::Tools) => div().size_full().child(self.tools.clone()),
            Route::Page(Page::Tasks) => self.tasks_page(cx),
            Route::Page(Page::Compose) => self.compose_page(engine, cx),
            Route::Page(Page::Registries) => self.registries_page(engine, cx),
            Route::Page(Page::Extensions) => self.extensions_page(cx),
            Route::Page(Page::Settings) => div().size_full().child(self.settings.clone()),
            Route::Container(id) => self.container_detail(&id, engine, cx),
            Route::Run(_) => self.run_form(cx),
            Route::Build => self.build_page(cx),
            Route::Image(_) => self.image_ops(cx),
            Route::ImageDetail(id) => self.image_detail(&id, engine, cx),
            Route::ImageLoad => self.image_load(engine, cx),
            Route::Pod(id) => self.pod_detail(&id, engine, cx),
            Route::PodCreate => self.pod_create(engine, cx),
            Route::PlayKube => self.play_kube_form(cx),
            Route::Volume(name) => self.volume_detail(&name, engine, cx),
            Route::VolumeCreate => self.volume_create(cx),
            Route::Network(name) => self.network_detail(&name, engine, cx),
            Route::NetworkCreate => self.network_create(cx),
            Route::Setup => self.setup_page(cx),
            Route::Troubleshooting => self.trouble_page(engine, cx),
        };

        div()
            .id("skie-root")
            .key_context("Skie")
            .track_focus(&self.focus)
            // With client-side decorations, gpui-component's `Root` resizes the window from a
            // band along its edges. That band is meant to be the invisible margin around Skie, but
            // `Root` does not account for tiling, so on a maximised or tiled window it would
            // overlap Skie itself (the window controls included). Clicks on Skie stop here.
            .when(cfg!(any(target_os = "linux", target_os = "freebsd")), |d| {
                d.on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            })
            .map(menu::window_actions)
            .on_action(cx.listener(|this, _: &OpenPalette, window, cx| {
                if this.palette.is_some() {
                    this.close_palette(window, cx);
                } else {
                    this.open_palette(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.focus_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh_all(cx)))
            .on_action(cx.listener(|this, _: &menu::Troubleshoot, window, cx| {
                this.go(Route::Troubleshooting, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.go(Route::Page(Page::Settings), window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoToPage1, w, cx| this.go_to_nth(0, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage2, w, cx| this.go_to_nth(1, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage3, w, cx| this.go_to_nth(2, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage4, w, cx| this.go_to_nth(3, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage5, w, cx| this.go_to_nth(4, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage6, w, cx| this.go_to_nth(5, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage7, w, cx| this.go_to_nth(6, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage8, w, cx| this.go_to_nth(7, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage9, w, cx| this.go_to_nth(8, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage10, w, cx| this.go_to_nth(9, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage11, w, cx| this.go_to_nth(10, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage12, w, cx| this.go_to_nth(11, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage13, w, cx| this.go_to_nth(12, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage14, w, cx| this.go_to_nth(13, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage15, w, cx| this.go_to_nth(14, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage16, w, cx| this.go_to_nth(15, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage17, w, cx| this.go_to_nth(16, w, cx)))
            .on_action(cx.listener(|this, _: &GoToPage18, w, cx| this.go_to_nth(17, w, cx)))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_size(rems(13. / 16.))
            // The window has no native frame (see `open_main_window`): this bar is what lets it
            // be dragged, minimised, maximised/restored and closed.
            .child(titlebar::title_bar(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(div().flex_1().min_h_0().child(content)),
                    ),
            )
            .child(self.toasts(cx))
            .children(overlay)
    }
}

#[cfg(test)]
mod dev_open_tests {
    use super::{parse_dev_open, split_container_target};

    #[test]
    fn image_references_keep_their_tag() {
        assert_eq!(
            parse_dev_open("run:docker.io/library/alpine:3.20"),
            (Some("run"), Some("docker.io/library/alpine:3.20"))
        );
        assert_eq!(parse_dev_open("build"), (Some("build"), None));
        assert_eq!(
            parse_dev_open("palette:vol"),
            (Some("palette"), Some("vol"))
        );
        assert_eq!(parse_dev_open(""), (None, None));
    }

    #[test]
    fn container_targets_split_off_a_known_tab_only() {
        assert_eq!(split_container_target("web"), ("web", None));
        assert_eq!(split_container_target("web:logs"), ("web", Some("logs")));
        assert_eq!(
            split_container_target("web:processes"),
            ("web", Some("processes"))
        );
        assert_eq!(
            split_container_target("web:terminal"),
            ("web", Some("terminal"))
        );
        // Not a tab name: the colon belongs to the container name.
        assert_eq!(split_container_target("web:prod"), ("web:prod", None));
    }
}
