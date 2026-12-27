//! One method per page, all on `Skie`. Each reads cached engine state and returns an element tree.

use crate::ui::Clickable as _;
use gpui::{
    App, ClickEvent, Context, Div, FontWeight, ScrollWheelEvent, Stateful, Window, div, prelude::*,
    px, rems, uniform_list,
};
use gpui_component::{ActiveTheme as _, Icon, IconName, input::Input};
use skie_podman::{
    Client,
    models::{Container, Image},
};
use skie_terminal::TerminalView;

use crate::{
    app::{DetailTab, Page, Route, Skie},
    connections::{container_badge, port_links},
    engine::{Connection, Engine},
    fmt,
    image_detail::image_size,
    logview::LogStatus,
    machines::{install_guidance, welcome_card},
    selection,
    sort::{List, SortKey, sort_containers, sort_images},
    theme,
    ui::{
        Kind, MONO, W, badge, button, card, cell, eid, empty, kv, kv_with, page, table, table_row,
        text_cell,
    },
};

const LOG_LINE_HEIGHT: f32 = 16.;

/// A click handler that runs a blocking engine operation in the background as a tracked task.
pub fn run(
    cx: &Context<'_, Skie>,
    title: String,
    key: String,
    op: impl Fn(Client) -> skie_podman::Result<()> + Clone + Send + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    cx.listener(move |this, _: &ClickEvent, _, cx| {
        let (title, key, op) = (title.clone(), key.clone(), op.clone());
        this.engine
            .update(cx, |e, cx| e.run_task(title, vec![key], cx, op));
    })
}

fn troubleshoot_button(kind: Kind, cx: &Context<'_, Skie>) -> Div {
    div().mt_3().child(
        button("troubleshoot", "Troubleshoot", kind, false).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.go(Route::Troubleshooting, window, cx),
        )),
    )
}

/// What the button that gets a container going is called.
fn start_verb(c: &Container) -> &'static str {
    if c.is_paused() { "Resume" } else { "Start" }
}

pub fn matches_filter(query: &str, fields: &[&str]) -> bool {
    query.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(query))
}

impl Skie {
    pub(crate) fn query(&self, cx: &Context<'_, Self>) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    pub(crate) fn search_box(&self) -> Div {
        div().w(px(260.)).child(
            Input::new(&self.filter)
                .border_2()
                .prefix(Icon::new(IconName::Search))
                .cleanable(true),
        )
    }

    /// Shown on every page while the engine isn't connected.
    pub(crate) fn offline(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        match &engine.connection {
            Connection::NoPodman => install_guidance(&self.engine, cx),
            Connection::NoMachine => welcome_card(
                button(
                    "onboarding-create-machine",
                    "Create Podman machine",
                    Kind::Primary,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.go(Route::Page(Page::Machines), window, cx);
                    this.machines_view
                        .update(cx, |v, cx| v.open_create(window, cx));
                })),
            ),
            Connection::MachineStopped(name) => {
                let name = name.clone();
                let busy = engine.is_busy(&format!("machine:{name}"));
                empty(
                    &format!("Podman machine “{name}” is stopped"),
                    "Start the virtual machine to manage containers.",
                )
                .child(
                    div().mt_3().child(
                        button(
                            "start-machine-offline",
                            "Start machine",
                            Kind::Primary,
                            busy,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                let name = name.clone();
                                this.engine
                                    .update(cx, |e, cx| e.set_machine_running(name, true, cx));
                            },
                        )),
                    ),
                )
            }
            Connection::MachineStarting(name) => {
                empty(&format!("Starting “{name}”…"), "This can take a minute.")
                    .child(troubleshoot_button(Kind::Subtle, cx))
            }
            Connection::Unreachable(msg) => empty("Can't reach the Podman engine", msg)
                .child(troubleshoot_button(Kind::Primary, cx)),
            Connection::Ssh(_) => div()
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .child(div().w_full().child(self.login.clone()))
                .child(
                    button(
                        "offline-connections",
                        "Open Connections",
                        Kind::Subtle,
                        false,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.go(Route::Page(Page::Connections), window, cx);
                        },
                    )),
                ),
            Connection::Connecting | Connection::Running => empty("Connecting to Podman…", ""),
        }
    }

    pub(crate) fn gated(
        &self,
        engine: &Engine,
        cx: &Context<'_, Self>,
        title: &str,
        subtitle: String,
        actions: Div,
        body: impl FnOnce() -> Div,
    ) -> Div {
        if engine.is_running() {
            let banners: Vec<Div> = [self.prune_bar(cx), self.notice_bar(cx)]
                .into_iter()
                .flatten()
                .collect();
            let body = body();
            let body = if banners.is_empty() {
                body
            } else {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .children(banners)
                    .child(body)
            };
            page(title, Some(subtitle), actions, body)
        } else {
            page(title, None, div(), self.offline(engine, cx))
        }
    }

    pub fn dashboard(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        if !engine.is_running() {
            return page("Dashboard", None, div(), self.offline(engine, cx));
        }
        let s = &engine.snapshot;
        let running = s.containers.iter().filter(|c| c.is_running()).count();
        let neon = theme::is_neon();
        // Pastel neon colours each count in its own neon, with a semibold label.
        let tile = |label: &str, value: String, hint: String, color: gpui::Rgba| {
            card()
                .flex_1()
                .min_w(rems(8.))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_dim())
                        .when(neon, |d| d.font_weight(FontWeight::SEMIBOLD))
                        .child(label.to_uppercase()),
                )
                .child(
                    div()
                        .text_3xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .when(neon, |d| d.text_color(color))
                        .child(value),
                )
                .child(div().text_xs().text_color(theme::text_faint()).child(hint))
        };
        let host = &s.info.host;
        let row = |k: &str, v: String| {
            div()
                .flex()
                .justify_between()
                .child(div().text_color(theme::text_dim()).child(k.to_owned()))
                .child(div().child(v))
        };
        page(
            "Dashboard",
            Some(format!("Podman {}", s.info.version.version)),
            div(),
            div()
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_4()
                        .child(tile(
                            "Containers",
                            s.containers.len().to_string(),
                            format!("{running} running"),
                            theme::green(),
                        ))
                        .child(tile(
                            "Images",
                            s.images.len().to_string(),
                            fmt::bytes(
                                s.images
                                    .iter()
                                    .map(|i| u64::try_from(i.size).unwrap_or(0))
                                    .sum(),
                            ),
                            theme::accent_text(),
                        ))
                        .child(tile(
                            "Pods",
                            s.pods.len().to_string(),
                            String::new(),
                            theme::info(),
                        ))
                        .child(tile(
                            "Volumes",
                            s.volumes.len().to_string(),
                            String::new(),
                            theme::peach(),
                        ))
                        .child(tile(
                            "Networks",
                            s.networks.len().to_string(),
                            String::new(),
                            theme::amber(),
                        )),
                )
                .child(self.dashboard_usage(engine, cx))
                .child(self.disk_card(engine, cx))
                .child(
                    card()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .child(div().font_weight(FontWeight::SEMIBOLD).child("Engine"))
                                // Pastel neon marks the running engine with a glowing mint dot.
                                .when(neon, |d| d.child(crate::ui::status_dot(theme::green(), true))),
                        )
                        .child(row("Host", host.hostname.clone()))
                        .child(row("System", format!("{} / {}", host.os, host.arch)))
                        .child(row("Kernel", host.kernel.clone()))
                        .child(row("CPUs", host.cpus.to_string()))
                        .child(row("Memory", fmt::bytes(host.mem_total)))
                        .child(row("API version", s.info.version.api_version.clone())),
                )
                .children(self.providers_card(cx)),
        )
    }

    pub fn containers(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        self.gated(
            engine,
            cx,
            "Containers",
            format!(
                "{} total, {} running",
                s.containers.len(),
                s.containers.iter().filter(|c| c.is_running()).count()
            ),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(self.search_box())
                .child(Self::prune_button(List::Containers, engine, cx)),
            || {
                if s.containers.is_empty() {
                    return empty(
                        "No containers",
                        "Run an image from the Images page to see it here.",
                    );
                }
                let rows: Vec<serde_json::Value> = s
                    .containers
                    .iter()
                    .map(|c| serde_json::to_value(c).unwrap_or_default())
                    .collect();
                let actions_width =
                    220. + self.ext_menu_extra_width("dashboard/container", &rows, cx);
                let cols = [
                    ("State", W::Fixed(110.)),
                    ("Name", W::Flex),
                    ("Image", W::Flex),
                    ("Ports", W::Fixed(150.)),
                    ("Created", W::Fixed(90.)),
                    ("", W::Fixed(actions_width)),
                ];
                let mut visible: Vec<&Container> = s
                    .containers
                    .iter()
                    .filter(|c| matches_filter(&q, &[c.name(), &c.image, c.short_id()]))
                    .collect();
                sort_containers(&mut visible, self.lists.sort(List::Containers));
                let ids = visible.iter().map(|c| c.id.clone()).collect();
                let rows = visible
                    .into_iter()
                    .map(|c| {
                        let key = format!("container:{}", c.id);
                        let busy = engine.is_busy(&key);
                        let (color, label) = container_badge(c);
                        let ports = port_links(
                            c,
                            engine.remote(),
                            |p| format!("{}→{}", p.host_port, p.container_port),
                            cx,
                        );
                        let id = c.id.clone();
                        let name = c.name().to_owned();
                        let toggle = {
                            let id = id.clone();
                            if c.is_running() {
                                button(format!("stop-{}", c.id), "Stop", Kind::Subtle, busy)
                                    .on_click(run(
                                        cx,
                                        format!("Stop container {name}"),
                                        key.clone(),
                                        move |cl| cl.stop_container(&id),
                                    ))
                            } else {
                                let verb = start_verb(c);
                                button(format!("start-{}", c.id), verb, Kind::Subtle, busy)
                                    .on_click(run(
                                        cx,
                                        format!("{verb} container {name}"),
                                        key.clone(),
                                        move |cl| cl.start_container(&id),
                                    ))
                            }
                        };
                        let restart = {
                            let id = id.clone();
                            button(format!("restart-{}", c.id), "Restart", Kind::Subtle, busy)
                                .on_click(run(
                                    cx,
                                    format!("Restart container {name}"),
                                    key.clone(),
                                    move |cl| cl.restart_container(&id),
                                ))
                        };
                        let delete = {
                            button(format!("rm-{}", c.id), "Delete", Kind::Danger, busy).on_click(
                                run(cx, format!("Remove container {name}"), key, move |cl| {
                                    cl.remove_container(&id, true)
                                }),
                            )
                        };
                        let open_id = c.id.clone();
                        table_row()
                            .child(self.row_checkbox(List::Containers, &c.id, cx))
                            .child(cell(cols[0].1, badge(label, color)))
                            .child(cell(
                                cols[1].1,
                                div()
                                    .id(eid(format!("open-{}", c.id)))
                                    .flex()
                                    .flex_col()
                                    .overflow_hidden()
                                    .clickable()
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.go(Route::Container(open_id.clone()), window, cx);
                                        },
                                    ))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_color(theme::accent_text())
                                            .child(c.name().to_owned()),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(theme::text_faint())
                                            .child(c.short_id().to_owned()),
                                    ),
                            ))
                            .child(text_cell(cols[2].1, fmt::short_image(&c.image).to_owned()))
                            .child(cell(
                                cols[3].1,
                                div().flex().flex_wrap().gap_x_2().children(ports),
                            ))
                            .child(text_cell(
                                cols[4].1,
                                fmt::ago(c.created_unix().unwrap_or(0)),
                            ))
                            .child(cell(
                                cols[5].1,
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(toggle)
                                    .child(restart)
                                    .child(delete)
                                    .children(self.ext_menu(
                                        "dashboard/container",
                                        &serde_json::to_value(c).unwrap_or_default(),
                                        &c.id,
                                        cx,
                                    )),
                            ))
                    })
                    .collect();
                let header = self.list_header(
                    List::Containers,
                    &cols,
                    &[
                        Some(SortKey::Status),
                        Some(SortKey::Name),
                        None,
                        None,
                        Some(SortKey::Age),
                        None,
                    ],
                    ids,
                    cx,
                );
                self.with_bulk_bar(
                    List::Containers,
                    engine,
                    table("containers-table", header, rows),
                    cx,
                )
            },
        )
    }

    /// The Terminal and Attach tabs.
    fn terminal_tab(term: Option<&gpui::Entity<TerminalView>>, stopped: &'static str) -> Div {
        let Some(term) = term else {
            return empty("Terminal unavailable", stopped);
        };
        crate::ui::terminal(term)
    }

    /// Start, stop and the like, as far as they apply to the state the container is in.
    fn state_buttons(
        c: &Container,
        key: &str,
        busy: bool,
        cx: &Context<'_, Self>,
    ) -> impl Iterator<Item = Stateful<Div>> + use<> {
        let name = c.name().to_owned();
        let cid = c.id.clone();
        let toggle = if c.is_running() {
            button("d-stop", "Stop", Kind::Subtle, busy).on_click(run(
                cx,
                format!("Stop container {name}"),
                key.to_owned(),
                move |cl| cl.stop_container(&cid),
            ))
        } else {
            let verb = start_verb(c);
            button("d-start", verb, Kind::Primary, busy).on_click(run(
                cx,
                format!("{verb} container {name}"),
                key.to_owned(),
                move |cl| cl.start_container(&cid),
            ))
        };
        let cid = c.id.clone();
        let pause = c.is_running().then(|| {
            button("d-pause", "Pause", Kind::Subtle, busy).on_click(run(
                cx,
                format!("Pause container {name}"),
                key.to_owned(),
                move |cl| cl.pause_container(&cid),
            ))
        });
        let cid = c.id.clone();
        let kill = (c.is_running() || c.is_paused()).then(|| {
            button("d-kill", "Kill", Kind::Danger, busy).on_click(run(
                cx,
                format!("Kill container {name}"),
                key.to_owned(),
                move |cl| cl.kill_container(&cid),
            ))
        });
        let cid = c.id.clone();
        let restart = button("d-restart", "Restart", Kind::Subtle, busy).on_click(run(
            cx,
            format!("Restart container {name}"),
            key.to_owned(),
            move |cl| cl.restart_container(&cid),
        ));
        [Some(toggle), pause, Some(restart), kill]
            .into_iter()
            .flatten()
    }

    pub fn container_detail(&self, id: &str, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let back = button("back", "← Containers", Kind::Subtle, false).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Containers), window, cx),
        ));
        let Some(c) = engine.snapshot.containers.iter().find(|c| c.id == id) else {
            return page(
                "Container",
                None,
                back,
                if engine.is_running() {
                    empty(
                        "This container no longer exists",
                        "It may have been removed.",
                    )
                } else {
                    self.offline(engine, cx)
                },
            );
        };
        let key = format!("container:{}", c.id);
        let busy = engine.is_busy(&key);
        let (_, label) = container_badge(c);

        let name = c.name().to_owned();
        let state_buttons = Self::state_buttons(c, &key, busy, cx);
        let cid = c.id.clone();
        let delete = button("d-delete", "Delete", Kind::Danger, busy).on_click({
            let title = format!("Remove container {name}");
            // One handler does both steps. Calling `run(..)`'s listener from inside this one
            // would update `Skie` while it is already being updated, which gpui turns into a panic.
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                let (title, key, cid) = (title.clone(), key.clone(), cid.clone());
                this.engine.update(cx, |e, cx| {
                    e.run_task(title, vec![key], cx, move |cl| {
                        cl.remove_container(&cid, true)
                    });
                });
                this.go(Route::Page(Page::Containers), window, cx);
            })
        });

        let tabs = div().flex().gap_1().children(
            [
                DetailTab::Summary,
                DetailTab::Logs,
                DetailTab::Processes,
                DetailTab::Kube,
                DetailTab::Inspect,
                DetailTab::Terminal,
                DetailTab::Attach,
            ]
            .into_iter()
            .filter(|tab| *tab != DetailTab::Attach || self.detail.tty)
            .map(|t| {
                let active = self.detail.tab == t;
                let name = match t {
                    DetailTab::Summary => "Summary",
                    DetailTab::Logs => "Logs",
                    DetailTab::Processes => "Processes",
                    DetailTab::Kube => "Kube",
                    DetailTab::Inspect => "Inspect",
                    DetailTab::Terminal => "Terminal",
                    DetailTab::Attach => "Attach",
                };
                div()
                    .id(eid(format!("tab-{name}")))
                    .debug_selector(move || format!("tab-{name}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .clickable()
                    .text_color(if active {
                        theme::text()
                    } else {
                        theme::text_dim()
                    })
                    .when(active, |d| d.bg(theme::surface_hover()))
                    .hover(|s| s.bg(theme::surface_hover()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_tab(t, cx)))
                    .child(name)
            }),
        );

        let body = match self.detail.tab {
            DetailTab::Summary => {
                let ports = port_links(
                    c,
                    engine.remote(),
                    |p| {
                        format!(
                            "{}:{} → {}/{}",
                            p.host_ip_or_any(),
                            p.host_port,
                            p.container_port,
                            p.protocol
                        )
                    },
                    cx,
                );
                let details = card()
                    .child(kv("State", label))
                    .child(kv("Name", c.name()))
                    .child(kv("ID", c.id.clone()))
                    .child(kv("Image", c.image.clone()))
                    .child(kv("Command", fmt::command_line(&c.command)))
                    .child(if ports.is_empty() {
                        kv("Ports", "—")
                    } else {
                        kv_with("Ports", div().flex().flex_wrap().gap_x_4().children(ports))
                    })
                    .child(kv(
                        "Pod",
                        if c.pod_name.is_empty() {
                            "—".into()
                        } else {
                            c.pod_name.clone()
                        },
                    ))
                    .child(kv("Created", fmt::ago(c.created_unix().unwrap_or(0))))
                    .child(kv("Labels", c.labels.len().to_string()));
                div().flex().flex_col().flex_1().min_h_0().child(
                    div()
                        .id("summary")
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .gap_3()
                        .child(self.container_stats_panel(&c.id, c.is_running(), cx))
                        .child(details)
                        .children(self.connection_cards(c, engine, cx)),
                )
            }
            DetailTab::Logs => self.container_logs(cx),
            DetailTab::Processes => self.processes_tab(c.is_running()),
            DetailTab::Terminal => Self::terminal_tab(
                self.detail.terminal.as_ref(),
                "Start the container to open a shell inside it.",
            ),
            DetailTab::Attach => Self::terminal_tab(
                self.detail.attached.as_ref(),
                "Start the container to attach to its main process.",
            ),
            DetailTab::Kube => self.kube_panel(c.name(), cx),
            DetailTab::Inspect => Self::text_panel(
                cx,
                "inspect",
                &self.detail.inspect,
                &self.detail.inspect_scroll,
                "details",
                format!("{}-inspect.json", c.name()),
                None,
            ),
        };

        page(
            c.name(),
            Some(format!("{} · {}", label, c.short_id())),
            div()
                .flex()
                .gap_2()
                .child(back)
                .children(state_buttons)
                .child(delete)
                .children(self.ext_menu(
                    "dashboard/container",
                    &serde_json::to_value(c).unwrap_or_default(),
                    "detail",
                    cx,
                )),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .flex_wrap()
                        .justify_between()
                        .gap_2()
                        .child(tabs)
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .children(Self::container_tools(c, busy, cx)),
                        ),
                )
                .children(self.name_bar(busy, cx))
                .children(self.copy_bar(busy, cx))
                .children(self.limits_bar(busy, cx))
                .children(self.notice_bar(cx))
                .child(body),
        )
    }

    /// The Logs tab: a follow toolbar above a virtualised, auto-scrolling list of lines.
    fn container_logs(&self, cx: &Context<'_, Self>) -> Div {
        let logs = &self.detail.logs;
        let (status, color) = match &logs.status {
            LogStatus::Loading => ("Connecting…".to_owned(), theme::text_dim()),
            LogStatus::Streaming => ("Live".to_owned(), theme::green()),
            LogStatus::Ended => (
                "Stream ended — container is not running".to_owned(),
                theme::text_dim(),
            ),
            LogStatus::Error(e) => (format!("Error: {e}"), theme::red()),
        };
        let follow = logs.follow;
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .child(
                button(
                    "logs-follow",
                    if follow { "Following" } else { "Follow" },
                    if follow { Kind::Primary } else { Kind::Subtle },
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    let logs = &mut this.detail.logs;
                    logs.follow = !logs.follow;
                    this.follow_logs();
                    cx.notify();
                })),
            )
            .child(
                button("logs-copy", "Copy all", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                            this.detail.logs.text(),
                        ));
                    },
                )),
            )
            .child(
                button("logs-clear", "Clear", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.detail.logs.clear();
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(color)
                    .child(status)
                    .truncate(),
            );

        let body = if logs.is_empty() {
            empty(
                "No output yet",
                "This container hasn't written to stdout or stderr.",
            )
        } else {
            let view = cx.entity();
            let color = cx.theme().selection;
            let rows = selection::Rows::default();
            let list_rows = rows.clone();
            let mut list = uniform_list(
                "logs",
                logs.len(),
                move |range: std::ops::Range<usize>, _: &mut Window, cx: &mut App| {
                    let logs = &view.read(cx).detail.logs;
                    range
                        .map(|ix| {
                            let id = logs.first_id() + ix;
                            selection::row(id, logs.line(ix), &logs.selection, color, &list_rows)
                                .debug_selector(move || format!("logs-line-{ix}"))
                                .h(px(LOG_LINE_HEIGHT))
                                .whitespace_nowrap()
                        })
                        .collect()
                },
            )
            .track_scroll(logs.scroll.clone())
            .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
            .size_full();
            list = list.with_width_from_item(logs.longest());
            let body = div()
                .flex_1()
                .min_h_0()
                .p_3()
                .rounded_lg()
                .bg(theme::sidebar())
                .border_2()
                .border_color(theme::border())
                .font_family(MONO)
                .text_xs()
                .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                    // Scrolling up leaves follow mode; scrolling back to the end resumes it.
                    let dy = ev.delta.pixel_delta(px(LOG_LINE_HEIGHT)).y;
                    let logs = &mut this.detail.logs;
                    if dy > px(0.) && logs.follow {
                        logs.follow = false;
                        cx.notify();
                    } else if dy < px(0.) && !logs.follow && logs.at_bottom() {
                        logs.follow = true;
                        cx.notify();
                    }
                }))
                .child(list);
            let dragging = logs.selection.dragging();
            selection::area(body, &cx.entity(), &self.detail.logs_focus, &rows, dragging)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(toolbar)
            .child(body)
    }

    pub fn images(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        let pulling = self.transfers.read(cx).pulling();
        let pull_bar = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                // A flex column, or the input shrinks to nothing when a banner is above it.
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.pull).border_2()),
            )
            .child(
                button(
                    "pull",
                    if pulling { "Pulling…" } else { "Pull image" },
                    Kind::Primary,
                    pulling,
                )
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.pull_image(window, cx)),
                ),
            )
            .child(
                button("pull-tags", "Choose tag…", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        let reference = this.pull.read(cx).value();
                        this.show_tags(&reference, window, cx);
                    },
                )),
            );
        self.gated(
            engine,
            cx,
            "Images",
            fmt::count(s.images.len(), "image"),
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    button("load-open", "Load / Import", Kind::Subtle, false).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.go(Route::ImageLoad, window, cx);
                        }),
                    ),
                )
                .child(
                    button("build-open", "Build image", Kind::Subtle, false).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.go(Route::Build, window, cx),
                    )),
                )
                .child(Self::prune_button(List::Images, engine, cx))
                .child(self.search_box()),
            || {
                let rows: Vec<serde_json::Value> = s
                    .images
                    .iter()
                    .map(|i| serde_json::to_value(i).unwrap_or_default())
                    .collect();
                let actions_width = 230. + self.ext_menu_extra_width("dashboard/image", &rows, cx);
                let cols = [
                    ("Repository", W::Flex),
                    ("Tag", W::Fixed(100.)),
                    ("Image ID", W::Fixed(110.)),
                    ("Size", W::Fixed(80.)),
                    ("Created", W::Fixed(80.)),
                    ("In use", W::Fixed(60.)),
                    ("", W::Fixed(actions_width)),
                ];
                let mut visible: Vec<&Image> = s
                    .images
                    .iter()
                    .filter(|i| {
                        let (repo, tag) = i.primary_tag();
                        matches_filter(&q, &[&repo, &tag, i.short_id()])
                    })
                    .collect();
                sort_images(&mut visible, self.lists.sort(List::Images));
                let ids = visible.iter().map(|i| i.id.clone()).collect();
                let rows = visible
                    .into_iter()
                    .map(|i| {
                        let (repo, tag) = i.primary_tag();
                        let name = format!("{repo}:{tag}");
                        let key = format!("image:{}", i.id);
                        let id = i.id.clone();
                        let run_ref = if tag == "<none>" {
                            i.id.clone()
                        } else {
                            format!("{repo}:{tag}")
                        };
                        let ops_ref = run_ref.clone();
                        table_row()
                            .child(self.row_checkbox(List::Images, &i.id, cx))
                            .child(Self::image_link(i, cols[0].1, cx))
                            .child(text_cell(cols[1].1, tag))
                            .child(text_cell(cols[2].1, i.short_id().to_owned()))
                            .child(text_cell(cols[3].1, image_size(i)))
                            .child(text_cell(cols[4].1, fmt::ago(i.created)))
                            .child(text_cell(
                                cols[5].1,
                                if i.containers > 0 { "Yes" } else { "No" },
                            ))
                            .child(cell(
                                cols[6].1,
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(
                                        button(
                                            format!("run-img-{}", i.id),
                                            "Run",
                                            Kind::Primary,
                                            false,
                                        )
                                        // The table cell clips, so a glow would show as a box.
                                        .shadow(Vec::new())
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                this.go(Route::Run(run_ref.clone()), window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            format!("ops-img-{}", i.id),
                                            "Tag / Push",
                                            Kind::Subtle,
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                this.go(Route::Image(ops_ref.clone()), window, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        button(
                                            format!("rm-img-{}", i.id),
                                            "Delete",
                                            Kind::Danger,
                                            engine.is_busy(&key),
                                        )
                                        .on_click(run(
                                            cx,
                                            format!("Remove image {name}"),
                                            key,
                                            move |cl| cl.remove_image(&id, false),
                                        )),
                                    )
                                    .children(self.ext_menu(
                                        "dashboard/image",
                                        &serde_json::to_value(i).unwrap_or_default(),
                                        &i.id,
                                        cx,
                                    )),
                            ))
                    })
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .child(pull_bar)
                    .children(self.tags_card(cx))
                    .children(self.pull_card(cx))
                    .child(if s.images.is_empty() {
                        empty("No images", "Pull an image above to get started.")
                    } else {
                        let header = self.list_header(
                            List::Images,
                            &cols,
                            &[
                                Some(SortKey::Name),
                                None,
                                None,
                                Some(SortKey::Size),
                                Some(SortKey::Age),
                                Some(SortKey::Status),
                                None,
                            ],
                            ids,
                            cx,
                        );
                        self.with_bulk_bar(
                            List::Images,
                            engine,
                            table("images-table", header, rows),
                            cx,
                        )
                    })
            },
        )
    }

    pub fn machines(&self, _engine: &Engine, _cx: &Context<'_, Self>) -> Div {
        div().size_full().child(self.machines_view.clone())
    }
}

trait HostIp {
    fn host_ip_or_any(&self) -> String;
}

impl HostIp for skie_podman::models::PortMapping {
    fn host_ip_or_any(&self) -> String {
        if self.host_ip.is_empty() {
            "0.0.0.0".into()
        } else {
            self.host_ip.clone()
        }
    }
}
