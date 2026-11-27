//! One method per page, all on `Skie`. Each reads cached engine state and returns an element tree.

use gpui::{
    App, ClickEvent, Context, Div, FontWeight, ScrollWheelEvent, Window, div, prelude::*, px,
    uniform_list,
};
use gpui_component::{
    Icon, IconName,
    input::{Input, InputState},
};
use skie_extensions::ExtState;
use skie_podman::{
    Client,
    models::{Container, ContainerState, Image, Network, Pod, Volume},
};

use crate::{
    app::{DetailTab, Page, Route, Skie},
    engine::{Connection, Engine},
    fmt,
    logview::LogStatus,
    machines::{install_guidance, welcome_card},
    sort::{List, SortKey, sort_containers, sort_images, sort_networks, sort_pods, sort_volumes},
    theme,
    ui::{
        Kind, MONO, W, badge, button, card, cell, code_block, eid, empty, kv, page, table, table_row,
        text_cell,
    },
};

const LOG_LINE_HEIGHT: f32 = 16.;

/// A click handler that runs a blocking engine operation in the background as a tracked task.
fn run(
    cx: &Context<Skie>,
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

fn container_badge(state: ContainerState) -> (gpui::Rgba, &'static str) {
    match state {
        ContainerState::Running => (theme::green(), "Running"),
        ContainerState::Paused => (theme::amber(), "Paused"),
        ContainerState::Created => (theme::amber(), "Created"),
        ContainerState::Exited => (theme::gray(), "Exited"),
        ContainerState::Other => (theme::gray(), "Unknown"),
    }
}

fn matches_filter(query: &str, fields: &[&str]) -> bool {
    query.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(query))
}

impl Skie {
    fn query(&self, cx: &Context<Self>) -> String {
        self.filter.read(cx).value().trim().to_lowercase()
    }

    fn search_box(&self) -> Div {
        div().w(px(260.)).child(
            Input::new(&self.filter)
                .prefix(Icon::new(IconName::Search))
                .cleanable(true),
        )
    }

    /// Shown on every page while the engine isn't connected.
    fn offline(&self, engine: &Engine, cx: &Context<Self>) -> Div {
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
            }
            Connection::Unreachable(msg) => empty("Can't reach the Podman engine", msg),
            Connection::Connecting | Connection::Running => empty("Connecting to Podman…", ""),
        }
    }

    fn gated(
        &self,
        engine: &Engine,
        cx: &Context<Self>,
        title: &str,
        subtitle: String,
        actions: Div,
        body: impl FnOnce() -> Div,
    ) -> Div {
        if engine.is_running() {
            page(title, Some(subtitle), actions, body())
        } else {
            page(title, None, div(), self.offline(engine, cx))
        }
    }

    pub fn dashboard(&self, engine: &Engine, cx: &Context<Self>) -> Div {
        if !engine.is_running() {
            return page("Dashboard", None, div(), self.offline(engine, cx));
        }
        let s = &engine.snapshot;
        let running = s.containers.iter().filter(|c| c.is_running()).count();
        let tile = |label: &str, value: String, hint: String| {
            card()
                .flex_1()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_dim())
                        .child(label.to_uppercase()),
                )
                .child(
                    div()
                        .text_3xl()
                        .font_weight(FontWeight::SEMIBOLD)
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
                        .gap_4()
                        .child(tile(
                            "Containers",
                            s.containers.len().to_string(),
                            format!("{running} running"),
                        ))
                        .child(tile(
                            "Images",
                            s.images.len().to_string(),
                            fmt::bytes(s.images.iter().map(|i| i.size.max(0) as u64).sum()),
                        ))
                        .child(tile("Pods", s.pods.len().to_string(), String::new()))
                        .child(tile("Volumes", s.volumes.len().to_string(), String::new()))
                        .child(tile(
                            "Networks",
                            s.networks.len().to_string(),
                            String::new(),
                        )),
                )
                .child(
                    card()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Engine"))
                        .child(row("Host", host.hostname.clone()))
                        .child(row("System", format!("{} / {}", host.os, host.arch)))
                        .child(row("Kernel", host.kernel.clone()))
                        .child(row("CPUs", host.cpus.to_string()))
                        .child(row("Memory", fmt::bytes(host.mem_total)))
                        .child(row("API version", s.info.version.api_version.clone())),
                ),
        )
    }

    pub fn containers(&self, engine: &Engine, cx: &Context<Self>) -> Div {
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
            self.search_box(),
            || {
                if s.containers.is_empty() {
                    return empty(
                        "No containers",
                        "Run an image from the Images page to see it here.",
                    );
                }
                let cols = [
                    ("State", W::Fixed(110.)),
                    ("Name", W::Flex),
                    ("Image", W::Flex),
                    ("Ports", W::Fixed(150.)),
                    ("Created", W::Fixed(90.)),
                    ("", W::Fixed(220.)),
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
                        let (color, label) = container_badge(c.container_state());
                        let ports = c
                            .ports
                            .iter()
                            .filter(|p| p.host_port > 0)
                            .map(|p| format!("{}→{}", p.host_port, p.container_port))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let id = c.id.clone();
                        let name = c.name().to_owned();
                        let toggle =
                            if c.is_running() {
                                let id = id.clone();
                                button(format!("stop-{}", c.id), "Stop", Kind::Subtle, busy)
                                    .on_click(run(
                                        cx,
                                        format!("Stop container {name}"),
                                        key.clone(),
                                        move |cl| cl.stop_container(&id),
                                    ))
                            } else {
                                let id = id.clone();
                                button(format!("start-{}", c.id), "Start", Kind::Subtle, busy)
                                    .on_click(run(
                                        cx,
                                        format!("Start container {name}"),
                                        key.clone(),
                                        move |cl| cl.start_container(&id),
                                    ))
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
                            let id = id.clone();
                            button(format!("rm-{}", c.id), "Delete", Kind::Danger, busy).on_click(
                                run(
                                    cx,
                                    format!("Remove container {name}"),
                                    key.clone(),
                                    move |cl| cl.remove_container(&id, true),
                                ),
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
                                    .cursor_pointer()
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.go(Route::Container(open_id.clone()), window, cx);
                                        },
                                    ))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_color(theme::accent_hover())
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
                            .child(text_cell(cols[2].1, c.image.clone()))
                            .child(text_cell(cols[3].1, ports))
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
                                    .child(delete),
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

    pub fn container_detail(&self, id: &str, engine: &Engine, cx: &Context<Self>) -> Div {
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
        let (_, label) = container_badge(c.container_state());

        let name = c.name().to_owned();
        let cid = c.id.clone();
        let toggle = if c.is_running() {
            button("d-stop", "Stop", Kind::Subtle, busy).on_click(run(
                cx,
                format!("Stop container {name}"),
                key.clone(),
                move |cl| cl.stop_container(&cid),
            ))
        } else {
            button("d-start", "Start", Kind::Primary, busy).on_click(run(
                cx,
                format!("Start container {name}"),
                key.clone(),
                move |cl| cl.start_container(&cid),
            ))
        };
        let cid = c.id.clone();
        let restart = button("d-restart", "Restart", Kind::Subtle, busy).on_click(run(
            cx,
            format!("Restart container {name}"),
            key.clone(),
            move |cl| cl.restart_container(&cid),
        ));
        let cid = c.id.clone();
        let delete = button("d-delete", "Delete", Kind::Danger, busy).on_click({
            let remove = run(
                cx,
                format!("Remove container {name}"),
                key.clone(),
                move |cl| cl.remove_container(&cid, true),
            );
            cx.listener(move |this, ev: &ClickEvent, window, cx| {
                remove(ev, window, cx);
                this.go(Route::Page(Page::Containers), window, cx);
            })
        });

        let tabs = div().flex().gap_1().children(
            [
                DetailTab::Summary,
                DetailTab::Logs,
                DetailTab::Inspect,
                DetailTab::Terminal,
            ]
            .map(|t| {
                let active = self.detail.tab == t;
                let name = match t {
                    DetailTab::Summary => "Summary",
                    DetailTab::Logs => "Logs",
                    DetailTab::Inspect => "Inspect",
                    DetailTab::Terminal => "Terminal",
                };
                div()
                    .id(eid(format!("tab-{name}")))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .cursor_pointer()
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

        // Err carries (title, hint) for an empty-state placeholder.
        let text_of = |r: &Option<Result<String, String>>, what: &str| match r {
            None => Err((format!("Loading {what}…"), String::new())),
            Some(Err(e)) => Err((format!("Couldn't load {what}"), e.clone())),
            Some(Ok(t)) => Ok(t.clone()),
        };
        let body = match self.detail.tab {
            DetailTab::Summary => {
                let ports = c
                    .ports
                    .iter()
                    .map(|p| {
                        format!(
                            "{}:{} → {}/{}",
                            p.host_ip_or_any(),
                            p.host_port,
                            p.container_port,
                            p.protocol
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                card()
                    .child(kv("State", label))
                    .child(kv("Name", c.name()))
                    .child(kv("ID", c.id.clone()))
                    .child(kv("Image", c.image.clone()))
                    .child(kv("Command", c.command.join(" ")))
                    .child(kv(
                        "Ports",
                        if ports.is_empty() {
                            "—".into()
                        } else {
                            ports
                        },
                    ))
                    .child(kv(
                        "Pod",
                        if c.pod_name.is_empty() {
                            "—".into()
                        } else {
                            c.pod_name.clone()
                        },
                    ))
                    .child(kv("Created", fmt::ago(c.created_unix().unwrap_or(0))))
                    .child(kv("Labels", c.labels.len().to_string()))
            }
            DetailTab::Logs => self.container_logs(cx),
            DetailTab::Terminal => match &self.detail.terminal {
                Some(term) => div().flex_1().min_h_0().child(term.clone()),
                None => empty(
                    "Terminal unavailable",
                    "Start the container to open a shell inside it.",
                ),
            },
            DetailTab::Inspect => match text_of(&self.detail.inspect, "details") {
                Ok(t) => div().flex().flex_col().flex_1().min_h_0().child(code_block(
                    "inspect",
                    &t,
                    &self.detail.inspect_scroll,
                )),
                Err((title, hint)) => empty(&title, &hint),
            },
        };

        page(
            c.name(),
            Some(format!("{} · {}", label, c.short_id())),
            div()
                .flex()
                .gap_2()
                .child(back)
                .child(toggle)
                .child(restart)
                .child(delete),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .child(tabs)
                .child(body),
        )
    }

    /// The Logs tab: a follow toolbar above a virtualised, auto-scrolling list of lines.
    fn container_logs(&self, cx: &Context<Self>) -> Div {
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
                button("logs-copy", "Copy", Kind::Subtle, false).on_click(cx.listener(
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
            let mut list = uniform_list(
                "logs",
                logs.len(),
                move |range: std::ops::Range<usize>, _: &mut Window, cx: &mut App| {
                    let this = view.read(cx);
                    range
                        .map(|ix| {
                            let line = this.detail.logs.line(ix);
                            div().h(px(LOG_LINE_HEIGHT)).whitespace_nowrap().child(
                                if line.is_empty() {
                                    "\u{a0}".to_owned()
                                } else {
                                    line
                                },
                            )
                        })
                        .collect()
                },
            )
            .track_scroll(logs.scroll.clone())
            .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
            .size_full();
            list = list.with_width_from_item(logs.longest());
            div()
                .flex_1()
                .min_h_0()
                .p_3()
                .rounded_lg()
                .bg(theme::sidebar())
                .border_1()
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
                .child(list)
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

    pub fn images(&self, engine: &Engine, cx: &Context<Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        let pulling = engine.is_busy("pull");
        let pull_bar = div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().child(Input::new(&self.pull)))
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
            );
        self.gated(
            engine,
            cx,
            "Images",
            format!("{} images", s.images.len()),
            self.search_box(),
            || {
                let cols = [
                    ("Repository", W::Flex),
                    ("Tag", W::Fixed(140.)),
                    ("Image ID", W::Fixed(130.)),
                    ("Size", W::Fixed(100.)),
                    ("Created", W::Fixed(90.)),
                    ("In use", W::Fixed(70.)),
                    ("", W::Fixed(150.)),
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
                        table_row()
                            .child(self.row_checkbox(List::Images, &i.id, cx))
                            .child(text_cell(cols[0].1, repo))
                            .child(text_cell(cols[1].1, tag))
                            .child(text_cell(cols[2].1, i.short_id().to_owned()))
                            .child(text_cell(cols[3].1, fmt::bytes(i.size.max(0) as u64)))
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
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                this.go(Route::Run(run_ref.clone()), window, cx);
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
                                    ),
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

    pub fn run_form(&self, cx: &Context<Self>) -> Div {
        let Some(form) = &self.run else {
            return page("Run image", None, div(), empty("Nothing to run", ""));
        };
        let field = |label: &str, hint: &str, input: &gpui::Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(label.to_owned()),
                )
                .child(Input::new(input))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child(hint.to_owned()),
                )
        };
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("run-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Images), window, cx)
                    },
                )),
            )
            .child(
                button("run-go", "Run container", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.submit_run(window, cx)),
                ),
            );
        page(
            "Run image",
            Some("Create and start a container".into()),
            actions,
            card()
                .max_w(px(640.))
                .gap_4()
                .child(field(
                    "Image",
                    "Short names like nginx:alpine resolve to docker.io/library/…",
                    &form.image,
                ))
                .child(field(
                    "Container name",
                    "Leave empty for a random name.",
                    &form.name,
                ))
                .child(field(
                    "Port mappings",
                    "Comma-separated HOST:CONTAINER pairs.",
                    &form.ports,
                ))
                .child(field(
                    "Environment variables",
                    "Comma-separated KEY=value pairs.",
                    &form.env,
                ))
                .child(field(
                    "Command",
                    "Quotes are supported: sh -c 'echo hi'.",
                    &form.command,
                )),
        )
    }

    pub fn pods(&self, engine: &Engine, cx: &Context<Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        self.gated(
            engine,
            cx,
            "Pods",
            format!("{} pods", s.pods.len()),
            self.search_box(),
            || {
                if s.pods.is_empty() {
                    return empty("No pods", "Create a pod or play a Kubernetes YAML file.");
                }
                let cols = [
                    ("Status", W::Fixed(110.)),
                    ("Name", W::Flex),
                    ("ID", W::Fixed(130.)),
                    ("Containers", W::Fixed(100.)),
                    ("Created", W::Fixed(110.)),
                    ("", W::Fixed(170.)),
                ];
                let mut visible: Vec<&Pod> = s
                    .pods
                    .iter()
                    .filter(|p| matches_filter(&q, &[&p.name, p.short_id()]))
                    .collect();
                sort_pods(&mut visible, self.lists.sort(List::Pods));
                let ids = visible.iter().map(|p| p.id.clone()).collect();
                let rows = visible
                    .into_iter()
                    .map(|p| {
                        let key = format!("pod:{}", p.id);
                        let busy = engine.is_busy(&key);
                        let running = p.status == "Running";
                        let color = match p.status.as_str() {
                            "Running" => theme::green(),
                            "Degraded" | "Paused" => theme::amber(),
                            _ => theme::gray(),
                        };
                        let id = p.id.clone();
                        let name = p.name.clone();
                        let toggle = if running {
                            let id = id.clone();
                            button(format!("stop-pod-{}", p.id), "Stop", Kind::Subtle, busy)
                                .on_click(run(
                                    cx,
                                    format!("Stop pod {name}"),
                                    key.clone(),
                                    move |cl| cl.stop_pod(&id),
                                ))
                        } else {
                            let id = id.clone();
                            button(format!("start-pod-{}", p.id), "Start", Kind::Subtle, busy)
                                .on_click(run(
                                    cx,
                                    format!("Start pod {name}"),
                                    key.clone(),
                                    move |cl| cl.start_pod(&id),
                                ))
                        };
                        let delete =
                            button(format!("rm-pod-{}", p.id), "Delete", Kind::Danger, busy)
                                .on_click(run(
                                    cx,
                                    format!("Remove pod {name}"),
                                    key.clone(),
                                    move |cl| cl.remove_pod(&id, true),
                                ));
                        table_row()
                            .child(self.row_checkbox(List::Pods, &p.id, cx))
                            .child(cell(cols[0].1, badge(p.status.clone(), color)))
                            .child(text_cell(cols[1].1, p.name.clone()))
                            .child(text_cell(cols[2].1, p.short_id().to_owned()))
                            .child(text_cell(cols[3].1, p.containers.len().to_string()))
                            .child(text_cell(cols[4].1, fmt::date(&p.created)))
                            .child(cell(
                                cols[5].1,
                                div().flex().gap_2().child(toggle).child(delete),
                            ))
                    })
                    .collect();
                let header = self.list_header(
                    List::Pods,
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
                self.with_bulk_bar(List::Pods, engine, table("pods-table", header, rows), cx)
            },
        )
    }

    pub fn volumes(&self, engine: &Engine, cx: &Context<Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        self.gated(
            engine,
            cx,
            "Volumes",
            format!("{} volumes", s.volumes.len()),
            self.search_box(),
            || {
                if s.volumes.is_empty() {
                    return empty("No volumes", "Volumes created by containers appear here.");
                }
                let cols = [
                    ("Name", W::Flex),
                    ("Driver", W::Fixed(90.)),
                    ("Mountpoint", W::Flex),
                    ("Created", W::Fixed(110.)),
                    ("", W::Fixed(90.)),
                ];
                let mut visible: Vec<&Volume> = s
                    .volumes
                    .iter()
                    .filter(|v| matches_filter(&q, &[&v.name, &v.mountpoint]))
                    .collect();
                sort_volumes(&mut visible, self.lists.sort(List::Volumes));
                let ids = visible.iter().map(|v| v.name.clone()).collect();
                let rows = visible
                    .into_iter()
                    .map(|v| {
                        let key = format!("volume:{}", v.name);
                        let name = v.name.clone();
                        table_row()
                            .child(self.row_checkbox(List::Volumes, &v.name, cx))
                            .child(text_cell(cols[0].1, v.name.clone()))
                            .child(text_cell(cols[1].1, v.driver.clone()))
                            .child(text_cell(cols[2].1, v.mountpoint.clone()))
                            .child(text_cell(cols[3].1, fmt::date(&v.created_at)))
                            .child(cell(
                                cols[4].1,
                                button(
                                    format!("rm-vol-{}", v.name),
                                    "Delete",
                                    Kind::Danger,
                                    engine.is_busy(&key),
                                )
                                .on_click(run(
                                    cx,
                                    format!("Remove volume {name}"),
                                    key,
                                    move |cl| cl.remove_volume(&name, false),
                                )),
                            ))
                    })
                    .collect();
                let header = self.list_header(
                    List::Volumes,
                    &cols,
                    &[Some(SortKey::Name), None, None, Some(SortKey::Age), None],
                    ids,
                    cx,
                );
                self.with_bulk_bar(
                    List::Volumes,
                    engine,
                    table("volumes-table", header, rows),
                    cx,
                )
            },
        )
    }

    pub fn networks(&self, engine: &Engine, cx: &Context<Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        self.gated(
            engine,
            cx,
            "Networks",
            format!("{} networks", s.networks.len()),
            self.search_box(),
            || {
                let cols = [
                    ("Name", W::Flex),
                    ("Driver", W::Fixed(90.)),
                    ("Subnet", W::Fixed(180.)),
                    ("DNS", W::Fixed(60.)),
                    ("Created", W::Fixed(110.)),
                    ("", W::Fixed(90.)),
                ];
                let mut visible: Vec<&Network> = s
                    .networks
                    .iter()
                    .filter(|n| matches_filter(&q, &[&n.name, &n.driver]))
                    .collect();
                sort_networks(&mut visible, self.lists.sort(List::Networks));
                // Podman refuses to delete its default network, so it has no checkbox either.
                let ids = visible
                    .iter()
                    .filter(|n| n.name != "podman")
                    .map(|n| n.name.clone())
                    .collect();
                let rows = visible
                    .into_iter()
                    .map(|n| {
                        let key = format!("network:{}", n.name);
                        let name = n.name.clone();
                        // Podman refuses to delete its default network; hide the button for it.
                        let removable = n.name != "podman";
                        table_row()
                            .child(if removable {
                                self.row_checkbox(List::Networks, &n.name, cx)
                            } else {
                                cell(W::Fixed(32.), div())
                            })
                            .child(text_cell(cols[0].1, n.name.clone()))
                            .child(text_cell(cols[1].1, n.driver.clone()))
                            .child(text_cell(
                                cols[2].1,
                                n.subnets
                                    .first()
                                    .map(|s| s.subnet.clone())
                                    .unwrap_or_default(),
                            ))
                            .child(text_cell(
                                cols[3].1,
                                if n.dns_enabled { "Yes" } else { "No" },
                            ))
                            .child(text_cell(cols[4].1, fmt::date(&n.created)))
                            .child(cell(
                                cols[5].1,
                                div().children(removable.then(|| {
                                    button(
                                        format!("rm-net-{}", n.name),
                                        "Delete",
                                        Kind::Danger,
                                        engine.is_busy(&key),
                                    )
                                    .on_click(run(
                                        cx,
                                        format!("Remove network {name}"),
                                        key.clone(),
                                        move |cl| cl.remove_network(&name, false),
                                    ))
                                })),
                            ))
                    })
                    .collect();
                let header = self.list_header(
                    List::Networks,
                    &cols,
                    &[
                        Some(SortKey::Name),
                        None,
                        None,
                        None,
                        Some(SortKey::Age),
                        None,
                    ],
                    ids,
                    cx,
                );
                self.with_bulk_bar(
                    List::Networks,
                    engine,
                    table("networks-table", header, rows),
                    cx,
                )
            },
        )
    }

    pub fn machines(&self, _engine: &Engine, _cx: &Context<Self>) -> Div {
        div().size_full().child(self.machines_view.clone())
    }

    pub fn extensions_page(&self, cx: &Context<Self>) -> Div {
        let ext = self.extensions.read(cx);
        let reload =
            button("ext-reload", "Reload extensions", Kind::Subtle, false).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| this.extensions.update(cx, |e, cx| e.reload(cx)),
            ));

        let body = if ext.list.is_empty() {
            empty(
                "No extensions installed",
                &format!(
                    "Drop an extension folder (with a package.json) into {} and reload.",
                    ext.dir.display()
                ),
            )
        } else {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .children(ext.list.iter().map(|x| {
                    let (color, state) = match &x.state {
                        ExtState::Active => (theme::green(), "Active".to_owned()),
                        ExtState::Failed(_) => (theme::red(), "Failed".to_owned()),
                    };
                    let commands = x.commands.iter().map(|c| {
                        let (ext_id, cmd) = (x.id.clone(), c.id.clone());
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().child(c.title.clone()))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme::text_faint())
                                            .child(c.id.clone()),
                                    ),
                            )
                            .child(
                                button(
                                    format!("run-{}-{}", x.id, c.id),
                                    "Run",
                                    Kind::Subtle,
                                    !c.registered,
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        let (e, c) = (ext_id.clone(), cmd.clone());
                                        this.extensions.update(cx, |x, cx| x.run_command(e, c, cx));
                                    },
                                )),
                            )
                    });
                    card()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(x.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme::text_faint())
                                        .child(format!("v{}", x.version)),
                                )
                                .child(badge(state, color)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_faint())
                                .child(x.id.clone()),
                        )
                        .children((!x.description.is_empty()).then(|| {
                            div()
                                .text_color(theme::text_dim())
                                .child(x.description.clone())
                        }))
                        .children(match &x.state {
                            ExtState::Failed(msg) => {
                                Some(div().text_xs().text_color(theme::red()).child(msg.clone()))
                            }
                            ExtState::Active => None,
                        })
                        .children((!x.commands.is_empty()).then(|| {
                            div()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .mt_2()
                                .pt_2()
                                .border_t_1()
                                .border_color(theme::border())
                                .children(commands)
                        }))
                }))
        };
        page(
            "Extensions",
            Some(format!(
                "{} installed · {}",
                ext.list.len(),
                ext.dir.display()
            )),
            reload,
            body,
        )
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
