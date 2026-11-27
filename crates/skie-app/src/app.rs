//! Root view: window chrome, routing, sidebar, toasts, and the state shared by pages.

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, IntoElement, Render, ScrollHandle, Subscription,
    Task, Window, WindowControlArea, div, prelude::*, px,
};
use gpui_component::input::{InputEvent, InputState};
use skie_extensions::Level;
use skie_podman::RunSpec;

use crate::{
    engine::{Connection, Engine},
    extensions::Extensions,
    forms,
    sort::ListState,
    tasks::TaskRecord,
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
    Tasks,
    Extensions,
}

impl Page {
    pub const ALL: [Page; 9] = [
        Page::Dashboard,
        Page::Containers,
        Page::Images,
        Page::Pods,
        Page::Volumes,
        Page::Networks,
        Page::Machines,
        Page::Tasks,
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
            Page::Tasks => "Tasks",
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
}

pub struct Detail {
    pub tab: DetailTab,
    pub logs: Option<Result<String, String>>,
    pub inspect: Option<Result<String, String>>,
    pub logs_scroll: ScrollHandle,
    pub inspect_scroll: ScrollHandle,
    task: Option<Task<()>>,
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
    /// Sort order and row selection of the list pages.
    pub lists: ListState,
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
                logs: None,
                inspect: None,
                logs_scroll: ScrollHandle::new(),
                inspect_scroll: ScrollHandle::new(),
                task: None,
            },
            run: None,
            lists: ListState::default(),
            _subs: subs,
        };
        this.dev_open(window, cx);
        this
    }

    /// Dev convenience for screenshots: `SKIE_OPEN=run:nginx` or `SKIE_OPEN=container:<name>[:logs|inspect]`.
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
        self.detail.logs = None;
        self.detail.inspect = None;
        self.run = None;
        self.lists.clear_selections();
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
        cx.notify();
    }

    /// Fetches inspect once and keeps logs fresh while the container page is open.
    fn watch_container(&mut self, id: String, cx: &mut Context<Self>) {
        self.detail.task = Some(cx.spawn(async move |this, cx| {
            let mut first = true;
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
                let (c, cid) = (client.clone(), id.clone());
                let logs = cx
                    .background_executor()
                    .spawn(async move { c.container_logs(&cid, 500) })
                    .await;
                let inspect = if first {
                    let (c, cid) = (client, id.clone());
                    Some(
                        cx.background_executor()
                            .spawn(async move { c.inspect_container(&cid) })
                            .await,
                    )
                } else {
                    None
                };
                first = false;
                let updated = this.update(cx, |this, cx| {
                    let stick = this.detail.logs.is_none()
                        || this.detail.logs_scroll.max_offset().height
                            + this.detail.logs_scroll.offset().y
                            <= px(24.);
                    this.detail.logs = Some(logs.map_err(|e| e.to_string()));
                    if let Some(i) = inspect {
                        this.detail.inspect = Some(i.map_err(|e| e.to_string()));
                    }
                    if stick {
                        this.detail.logs_scroll.scroll_to_bottom();
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
            }
        }));
    }

    pub fn pull_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let reference = self.pull.read(cx).value().trim().to_owned();
        if reference.is_empty() {
            return;
        }
        self.pull.update(cx, |s, cx| s.set_value("", window, cx));
        self.engine.update(cx, |e, cx| {
            let title = format!("Pull image {reference}");
            e.run_task(title, vec!["pull".into()], cx, move |c| {
                c.pull_image(&reference)
            });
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
                    let title = format!("Run container from {}", spec.image);
                    e.run_task(title, vec!["run".into()], cx, move |c| {
                        c.run_container(&spec, true).map(|_| ())
                    });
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
                Page::Tasks => Some(engine.tasks.running()).filter(|n| *n > 0),
                _ => None,
            }
        };
        let active_page = self.active_page();

        let items = Page::ALL.into_iter().map(|p| {
            let active = active_page == p;
            let show_count = matches!(p, Page::Extensions | Page::Tasks) || engine.is_running();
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
        let running_tasks = engine.tasks.running();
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
                    .children((running_tasks > 0).then(|| {
                        div().text_xs().text_color(theme::amber()).child(format!(
                            "{running_tasks} task{} running…",
                            if running_tasks == 1 { "" } else { "s" }
                        ))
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
        let failed: Vec<TaskRecord> = self
            .engine
            .read(cx)
            .tasks
            .undismissed_failures()
            .cloned()
            .collect();
        let task_errors = failed.into_iter().map(|t| {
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
        div()
            .absolute()
            .bottom_4()
            .right_4()
            .max_w(px(520.))
            .flex()
            .flex_col()
            .gap_2()
            .children(engine_err)
            .children(task_errors)
            .children(notices)
    }
}

fn connection_status(engine: &Engine) -> (gpui::Rgba, String) {
    match &engine.connection {
        Connection::Running if engine.events_live => {
            (theme::green(), "Podman running · live".into())
        }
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
        self.prune_selection(cx);
        let engine = self.engine.read(cx);
        let content = match self.route.clone() {
            Route::Page(Page::Dashboard) => self.dashboard(engine, cx),
            Route::Page(Page::Containers) => self.containers(engine, cx),
            Route::Page(Page::Images) => self.images(engine, cx),
            Route::Page(Page::Pods) => self.pods(engine, cx),
            Route::Page(Page::Volumes) => self.volumes(engine, cx),
            Route::Page(Page::Networks) => self.networks(engine, cx),
            Route::Page(Page::Machines) => self.machines(engine, cx),
            Route::Page(Page::Tasks) => self.tasks_page(cx),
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
