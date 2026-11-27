//! Root view: window chrome, routing, sidebar, toasts, and the state shared by pages.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use futures::{StreamExt, channel::mpsc::unbounded};
use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, IntoElement, Render, ScrollHandle,
    ScrollStrategy, Subscription, Task, Window, WindowControlArea, div, prelude::*, px,
};
use gpui_component::input::{InputEvent, InputState};
use skie_extensions::Level;
use skie_podman::{CancelHandle, LogOptions, RunSpec};
use skie_terminal::{Palette, TerminalView};

use crate::{
    engine::{Connection, Engine},
    extensions::Extensions,
    forms,
    logview::{LogStatus, LogView},
    theme,
    ui::{self, Kind, eid},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Containers,
    Images,
    Pods,
    Volumes,
    Networks,
    Machines,
    Extensions,
}

impl Page {
    pub const ALL: [Page; 8] = [
        Page::Dashboard,
        Page::Containers,
        Page::Images,
        Page::Pods,
        Page::Volumes,
        Page::Networks,
        Page::Machines,
        Page::Extensions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Page::Dashboard => "Dashboard",
            Page::Containers => "Containers",
            Page::Images => "Images",
            Page::Pods => "Pods",
            Page::Volumes => "Volumes",
            Page::Networks => "Networks",
            Page::Machines => "Podman Machines",
            Page::Extensions => "Extensions",
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Route {
    Page(Page),
    Container(String),
    Run(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Summary,
    Logs,
    Inspect,
    Terminal,
}

pub struct Detail {
    pub tab: DetailTab,
    pub logs: LogView,
    pub inspect: Option<Result<String, String>>,
    pub inspect_scroll: ScrollHandle,
    /// Opened lazily the first time the Terminal tab is shown; dropped when leaving the page.
    pub terminal: Option<Entity<TerminalView>>,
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

pub struct RunForm {
    pub image: Entity<InputState>,
    pub name: Entity<InputState>,
    pub ports: Entity<InputState>,
    pub env: Entity<InputState>,
    pub command: Entity<InputState>,
}

pub struct Skie {
    pub engine: Entity<Engine>,
    pub extensions: Entity<Extensions>,
    pub route: Route,
    pub filter: Entity<InputState>,
    pub pull: Entity<InputState>,
    pub detail: Detail,
    pub run: Option<RunForm>,
    _subs: Vec<Subscription>,
}

impl Skie {
    pub fn new(
        engine: Entity<Engine>,
        extensions: Entity<Extensions>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search…"));
        let pull = cx
            .new(|cx| InputState::new(window, cx).placeholder("Image to pull, e.g. nginx:alpine"));
        let subs = vec![
            cx.observe(&engine, |_, _, cx| cx.notify()),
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
        let page = Page::ALL
            .into_iter()
            .find(|p| !wanted.is_empty() && p.label().to_lowercase().contains(&wanted))
            .unwrap_or(Page::Dashboard);

        let mut this = Self {
            engine,
            extensions,
            route: Route::Page(page),
            filter,
            pull,
            detail: Detail {
                tab: DetailTab::Summary,
                logs: LogView::new(),
                inspect: None,
                inspect_scroll: ScrollHandle::new(),
                terminal: None,
                task: None,
            },
            run: None,
            _subs: subs,
        };
        this.dev_open(window, cx);
        this
    }

    /// Dev convenience for screenshots: `SKIE_OPEN=run:nginx` or `SKIE_OPEN=container:<name>[:logs|inspect|terminal]`.
    fn dev_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(spec) = std::env::var("SKIE_OPEN") else {
            return;
        };
        let mut parts = spec.splitn(3, ':');
        match (parts.next(), parts.next()) {
            (Some("run"), Some(image)) => self.go(Route::Run(image.to_owned()), window, cx),
            (Some("container"), Some(name)) => {
                let tab = match parts.next() {
                    Some("logs") => DetailTab::Logs,
                    Some("inspect") => DetailTab::Inspect,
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

    pub fn go(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |s, cx| s.set_value("", window, cx));
        self.detail.task = None;
        self.detail.tab = DetailTab::Summary;
        self.detail.logs = LogView::new();
        self.detail.inspect = None;
        self.detail.terminal = None;
        self.run = None;
        if let Route::Run(image) = &route {
            self.run = Some(RunForm {
                image: cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(image.clone())
                        .placeholder("Image")
                }),
                name: cx.new(|cx| InputState::new(window, cx).placeholder("optional, e.g. web")),
                ports: cx.new(|cx| {
                    InputState::new(window, cx).placeholder("HOST:CONTAINER, e.g. 8080:80")
                }),
                env: cx
                    .new(|cx| InputState::new(window, cx).placeholder("KEY=value, ANOTHER=value")),
                command: cx.new(|cx| {
                    InputState::new(window, cx).placeholder("optional, overrides the image command")
                }),
            });
        }
        let container = match &route {
            Route::Container(id) => Some(id.clone()),
            _ => None,
        };
        self.route = route;
        if let Some(id) = container {
            self.watch_container(id, cx);
        }
        cx.notify();
    }

    pub fn set_tab(&mut self, tab: DetailTab, cx: &mut Context<Self>) {
        self.detail.tab = tab;
        if tab == DetailTab::Terminal {
            self.open_terminal(cx);
        }
        cx.notify();
    }

    /// Creates the terminal view for the open container if it is running and none exists yet.
    fn open_terminal(&mut self, cx: &mut Context<Self>) {
        let Route::Container(id) = &self.route else {
            return;
        };
        if self.detail.terminal.is_some() {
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
        let id = id.clone();
        let palette = Palette::themed(0xe8e8ec, 0x0e0e11);
        self.detail.terminal = Some(cx.new(|cx| TerminalView::new(client, id, palette, cx)));
    }

    /// Fetches inspect once and follows the container's logs while the page is open.
    ///
    /// The log stream is a blocking read, so it lives on its own thread and hands chunks to this
    /// task through a channel. When the container stops the stream ends; we wait for it to run
    /// again and reattach (showing only new output).
    fn watch_container(&mut self, id: String, cx: &mut Context<Self>) {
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
                    let (cancel, stopped) = (follower.cancel.clone(), follower.stopped.clone());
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
                    this.detail.logs.status = match &failure {
                        Some(e) => LogStatus::Error(e.clone()),
                        None => LogStatus::Ended,
                    };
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
    pub fn follow_logs(&mut self) {
        let logs = &self.detail.logs;
        if logs.follow && !logs.is_empty() {
            logs.scroll
                .scroll_to_item(logs.len() - 1, ScrollStrategy::Bottom);
        }
    }

    pub fn pull_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reference = self.pull.read(cx).value().trim().to_owned();
        if reference.is_empty() {
            return;
        }
        self.pull.update(cx, |s, cx| s.set_value("", window, cx));
        self.engine.update(cx, |e, cx| {
            e.run_op("pull", cx, move |c| c.pull_image(&reference));
        });
    }

    pub fn submit_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.run else { return };
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let image = read(&form.image);
        let spec = (|| -> Result<RunSpec, String> {
            if image.is_empty() {
                return Err("Enter an image to run".into());
            }
            Ok(RunSpec {
                image: image.clone(),
                name: read(&form.name),
                ports: forms::parse_ports(&read(&form.ports))?,
                env: forms::parse_env(&read(&form.env))?,
                command: forms::split_command(&read(&form.command))?,
                remove_on_exit: false,
            })
        })();
        match spec {
            Ok(spec) => {
                self.engine.update(cx, |e, cx| {
                    e.run_op("run", cx, move |c| c.run_container(&spec, true).map(|_| ()));
                });
                self.go(Route::Page(Page::Containers), window, cx);
            }
            Err(msg) => self.engine.update(cx, |e, cx| {
                e.last_error = Some(msg);
                cx.notify();
            }),
        }
    }

    fn active_page(&self) -> Page {
        match &self.route {
            Route::Page(p) => *p,
            Route::Container(_) => Page::Containers,
            Route::Run(_) => Page::Images,
        }
    }

    fn sidebar(&self, cx: &Context<Self>) -> Div {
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
                Page::Extensions => Some(ext.list.len()),
                _ => None,
            }
        };
        let active_page = self.active_page();

        let items = Page::ALL.into_iter().map(|p| {
            let active = active_page == p;
            let show_count = p == Page::Extensions || engine.is_running();
            div()
                .id(eid(format!("nav-{}", p.label())))
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_2()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .text_color(if active {
                    theme::text()
                } else {
                    theme::text_dim()
                })
                .when(active, |d| {
                    d.bg(theme::surface_hover()).font_weight(FontWeight::MEDIUM)
                })
                .hover(|s| s.bg(theme::surface_hover()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.go(Route::Page(p), window, cx);
                }))
                .child(p.label())
                .children(count(p).filter(|_| show_count).map(|n| {
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child(n.to_string())
                }))
        });

        let (dot, status) = connection_status(engine);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(220.))
            .h_full()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            // Room for the macOS traffic lights; also a window drag handle.
            .child(
                div()
                    .window_control_area(WindowControlArea::Drag)
                    .flex_none()
                    .h(px(52.))
                    .flex()
                    .items_end()
                    .px_4()
                    .pb_2()
                    .pl(px(80.))
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child("Skie"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_0p5()
                    .px_2()
                    .children(items),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .border_t_1()
                    .border_color(theme::border())
                    .children(ext.status_items.values().map(|t| {
                        div()
                            .text_xs()
                            .text_color(theme::text_dim())
                            .child(t.clone())
                    }))
                    .child(ui::badge(status, dot))
                    .children(engine.podman_version.clone().map(|v| {
                        div()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .child(format!("Podman {v}"))
                    })),
            )
    }

    /// Bottom-right stack: engine errors plus messages shown by extensions.
    fn toasts(&self, cx: &Context<Self>) -> Div {
        let toast = |border, text: String| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_lg()
                .bg(theme::surface())
                .border_1()
                .border_color(border)
                .text_sm()
                .child(div().flex_1().child(text))
        };
        let engine_err = self.engine.read(cx).last_error.clone().map(|err| {
            toast(theme::red(), err).child(
                ui::button("dismiss-error", "Dismiss", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.engine.update(cx, |e, cx| e.dismiss_error(cx));
                    },
                )),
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
        div()
            .absolute()
            .bottom_4()
            .right_4()
            .max_w(px(520.))
            .flex()
            .flex_col()
            .gap_2()
            .children(engine_err)
            .children(notices)
    }
}

fn connection_status(engine: &Engine) -> (gpui::Rgba, String) {
    match &engine.connection {
        Connection::Running => (theme::green(), "Podman running".into()),
        Connection::Connecting => (theme::amber(), "Connecting…".into()),
        Connection::NoPodman => (theme::red(), "Podman not installed".into()),
        Connection::MachineStopped(_) => (theme::gray(), "Machine stopped".into()),
        Connection::MachineStarting(_) => (theme::amber(), "Machine starting…".into()),
        Connection::Unreachable(_) => (theme::red(), "Engine unreachable".into()),
    }
}

impl Render for Skie {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let engine = self.engine.read(cx);
        let content = match self.route.clone() {
            Route::Page(Page::Dashboard) => self.dashboard(engine, cx),
            Route::Page(Page::Containers) => self.containers(engine, cx),
            Route::Page(Page::Images) => self.images(engine, cx),
            Route::Page(Page::Pods) => self.pods(engine, cx),
            Route::Page(Page::Volumes) => self.volumes(engine, cx),
            Route::Page(Page::Networks) => self.networks(engine, cx),
            Route::Page(Page::Machines) => self.machines(engine, cx),
            Route::Page(Page::Extensions) => self.extensions_page(cx),
            Route::Container(id) => self.container_detail(&id, engine, cx),
            Route::Run(_) => self.run_form(cx),
        };

        div()
            .relative()
            .flex()
            .size_full()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_size(px(13.))
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    // Keeps page content clear of the draggable titlebar strip.
                    .child(
                        div()
                            .window_control_area(WindowControlArea::Drag)
                            .flex_none()
                            .h(px(28.)),
                    )
                    .child(div().flex_1().min_h_0().child(content)),
            )
            .child(self.toasts(cx))
    }
}
