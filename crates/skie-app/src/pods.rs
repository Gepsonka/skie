//! Pods: list, create (optionally adopting existing containers), details, Kubernetes YAML.

use crate::ui::Clickable as _;
use gpui::{ClickEvent, Context, Div, Window, div, prelude::*, px};
use gpui_component::input::Input;
use skie_podman::{PodSpec, models::Pod};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    fmt, forms,
    pages::{matches_filter, run},
    resources::{ResTab, check, form_card, form_field},
    sort::{List, SortKey, sort_pods},
    theme,
    ui::{
        Kind, W, badge, button, card, cell, eid, empty, kv, page, table, table_header, table_row,
        text_cell,
    },
};

fn pod_color(status: &str) -> gpui::Rgba {
    match status {
        "Running" => theme::green(),
        "Degraded" | "Paused" => theme::amber(),
        _ => theme::gray(),
    }
}

impl Skie {
    pub fn pods(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.search_box())
            .child(
                button("play-kube", "Play Kube", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.go(Route::PlayKube, window, cx),
                )),
            )
            .child(
                button("create-pod", "Create pod", Kind::Primary, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.go(Route::PodCreate, window, cx),
                )),
            );
        self.gated(
            engine,
            cx,
            "Pods",
            fmt::count(s.pods.len(), "pod"),
            actions,
            || {
                let notice = self.notice_bar(cx);
                if s.pods.is_empty() {
                    return div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .gap_3()
                        .children(notice)
                        .child(empty(
                            "No pods",
                            "Create a pod or play a Kubernetes YAML file.",
                        ));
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
                        let id = p.id.clone();
                        let name = p.name.clone();
                        let toggle = {
                            let id = id.clone();
                            if p.status == "Running" {
                                button(format!("stop-pod-{}", p.id), "Stop", Kind::Subtle, busy)
                                    .on_click(run(
                                        cx,
                                        format!("Stop pod {name}"),
                                        key.clone(),
                                        move |cl| cl.stop_pod(&id),
                                    ))
                            } else {
                                button(format!("start-pod-{}", p.id), "Start", Kind::Subtle, busy)
                                    .on_click(run(
                                        cx,
                                        format!("Start pod {name}"),
                                        key.clone(),
                                        move |cl| cl.start_pod(&id),
                                    ))
                            }
                        };
                        let delete =
                            button(format!("rm-pod-{}", p.id), "Delete", Kind::Danger, busy)
                                .on_click(run(cx, format!("Remove pod {name}"), key, move |cl| {
                                    cl.remove_pod(&id, true)
                                }));
                        let open_id = p.id.clone();
                        table_row()
                            .child(self.row_checkbox(List::Pods, &p.id, cx))
                            .child(cell(
                                cols[0].1,
                                badge(p.status.clone(), pod_color(&p.status)),
                            ))
                            .child(cell(
                                cols[1].1,
                                div()
                                    .id(eid(format!("open-pod-{}", p.id)))
                                    .truncate()
                                    .clickable()
                                    .text_color(theme::accent_text())
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.go(Route::Pod(open_id.clone()), window, cx);
                                        },
                                    ))
                                    .child(p.name.clone()),
                            ))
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
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .children(notice)
                    .child(self.with_bulk_bar(
                        List::Pods,
                        engine,
                        table("pods-table", header, rows),
                        cx,
                    ))
            },
        )
    }

    pub fn pod_detail(&self, id: &str, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let back = button("back-pods", "← Pods", Kind::Subtle, false).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Pods), window, cx),
        ));
        let Some(pod) = engine.snapshot.pods.iter().find(|p| p.id == id) else {
            return page(
                "Pod",
                None,
                back,
                if engine.is_running() {
                    empty("This pod no longer exists", "It may have been removed.")
                } else {
                    self.offline(engine, cx)
                },
            );
        };
        let key = format!("pod:{}", pod.id);
        let busy = engine.is_busy(&key);
        let running = pod.status == "Running";

        let pid = pod.id.clone();
        let toggle = if running {
            button("pd-stop", "Stop", Kind::Subtle, busy).on_click(run(
                cx,
                format!("Stop pod {}", pod.name),
                key.clone(),
                move |cl| cl.stop_pod(&pid),
            ))
        } else {
            button("pd-start", "Start", Kind::Primary, busy).on_click(run(
                cx,
                format!("Start pod {}", pod.name),
                key.clone(),
                move |cl| cl.start_pod(&pid),
            ))
        };
        let pid = pod.id.clone();
        let restart = button("pd-restart", "Restart", Kind::Subtle, busy).on_click(run(
            cx,
            format!("Restart pod {}", pod.name),
            key.clone(),
            move |cl| cl.restart_pod(&pid),
        ));
        let pid = pod.id.clone();
        let delete = button("pd-delete", "Delete", Kind::Danger, busy).on_click({
            let title = format!("Remove pod {}", pod.name);
            // One handler does both steps: calling `run(..)`'s listener from inside this one
            // would update `Skie` while it is already being updated, which gpui turns into a panic.
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                let (title, key, pid) = (title.clone(), key.clone(), pid.clone());
                this.engine.update(cx, |e, cx| {
                    e.run_task(title, vec![key], cx, move |cl| cl.remove_pod(&pid, true));
                });
                this.go(Route::Page(Page::Pods), window, cx);
            })
        });

        let tabs = self.res_tabs(
            cx,
            &[
                (ResTab::Summary, "Summary"),
                (ResTab::Kube, "Kube"),
                (ResTab::Inspect, "Inspect"),
            ],
        );
        let body = match self.res.tab {
            ResTab::Summary => Self::pod_summary(pod, engine, cx),
            ResTab::Kube => {
                let service = check("kube-service", "Include a Service", self.res.kube_service)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.res.kube_service = !this.res.kube_service;
                        this.load_kube(cx);
                        cx.notify();
                    }));
                Self::text_panel(
                    cx,
                    "kube",
                    &self.res.kube,
                    &self.res.kube_scroll,
                    "Kubernetes YAML",
                    format!("{}.yaml", pod.name),
                    Some(service),
                )
            }
            ResTab::Inspect => Self::text_panel(
                cx,
                "pod-inspect",
                &self.res.inspect,
                &self.res.inspect_scroll,
                "details",
                format!("{}-inspect.json", pod.name),
                None,
            ),
        };
        page(
            &pod.name,
            Some(format!("{} · {}", pod.status, pod.short_id())),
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
                .children(self.notice_bar(cx))
                .child(body),
        )
    }

    fn pod_summary(pod: &Pod, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let summary = card()
            .flex_none()
            .child(kv("Status", pod.status.clone()))
            .child(kv("Name", pod.name.clone()))
            .child(kv("ID", pod.id.clone()))
            .child(kv("Infra container", pod.infra_id.clone()))
            .child(kv("Created", fmt::date(&pod.created)))
            .child(kv("Containers", pod.containers.len().to_string()));

        let cols = [
            ("Status", W::Fixed(110.)),
            ("Name", W::Flex),
            ("ID", W::Fixed(130.)),
        ];
        let rows = pod
            .containers
            .iter()
            .map(|c| {
                let infra = c.id == pod.infra_id;
                let known = engine.snapshot.containers.iter().any(|k| k.id == c.id);
                let open_id = c.id.clone();
                let name = if infra {
                    format!("{} (infra)", c.names)
                } else {
                    c.names.clone()
                };
                let name_cell = if known {
                    div()
                        .id(eid(format!("pod-c-{}", c.id)))
                        .truncate()
                        .clickable()
                        .text_color(theme::accent_text())
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.go(Route::Container(open_id.clone()), window, cx);
                        }))
                        .child(name)
                        .into_any_element()
                } else {
                    div().truncate().child(name).into_any_element()
                };
                table_row()
                    .child(cell(
                        cols[0].1,
                        badge(c.status.clone(), container_status_color(&c.status)),
                    ))
                    .child(cell(cols[1].1, name_cell))
                    .child(text_cell(
                        cols[2].1,
                        c.id.get(..12).unwrap_or(&c.id).to_owned(),
                    ))
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(summary)
            .child(table("pod-containers", table_header(&cols), rows))
    }

    pub fn pod_create(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let Some(form) = &self.res.pod_form else {
            return page("Create pod", None, div(), empty("Nothing to create", ""));
        };
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("pod-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Pods), window, cx),
                )),
            )
            .child(
                button(
                    "pod-create-go",
                    "Create pod",
                    Kind::Primary,
                    engine.is_busy("pod:create"),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.submit_pod_create(window, cx);
                })),
            );

        // Containers that can move into a pod: those not already in one.
        let candidates: Vec<_> = engine
            .snapshot
            .containers
            .iter()
            .filter(|c| c.pod.is_empty())
            .collect();
        let list = if candidates.is_empty() {
            div()
                .text_xs()
                .text_color(theme::text_faint())
                .child("No standalone containers to add.")
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(220.))
                .overflow_hidden()
                .children(candidates.into_iter().map(|c| {
                    let on = form.selected.contains(&c.id);
                    let cid = c.id.clone();
                    check(
                        format!("pod-pick-{}", c.id),
                        &format!("{} — {}", c.name(), c.image),
                        on,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            if let Some(f) = &mut this.res.pod_form
                                && !f.selected.remove(&cid)
                            {
                                f.selected.insert(cid.clone());
                            }
                            cx.notify();
                        },
                    ))
                }))
        };
        page(
            "Create pod",
            Some("A pod groups containers that share one network namespace".into()),
            actions,
            form_card()
                .child(form_field("Pod name", "Required.", &form.name))
                .child(form_field(
                    "Port mappings",
                    "Comma-separated HOST:CONTAINER pairs, published on the pod (TCP).",
                    &form.ports,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child("Add existing containers"),
                        )
                        .child(list)
                        .child(div().text_xs().text_color(theme::text_faint()).child(
                            "Podman can't move a container into a pod, so each one is recreated inside it \
                             (image, command, environment, labels and mounts are kept; its published \
                             ports move to the pod) and the original is removed. Volumes are preserved.",
                        )),
                ),
        )
    }

    pub fn submit_pod_create(&self, window: &Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.res.pod_form else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.toast_error("Enter a name for the pod", cx);
            return;
        }
        let mut ports = match forms::parse_ports(form.ports.read(cx).value().trim()) {
            Ok(p) => p,
            Err(msg) => {
                self.toast_error(msg, cx);
                return;
            }
        };
        let mut ids = Vec::new();
        for c in &self.engine.read(cx).snapshot.containers {
            if !form.selected.contains(&c.id) {
                continue;
            }
            ids.push(c.id.clone());
            // Published ports belong to the pod's shared network namespace.
            for p in c
                .ports
                .iter()
                .filter(|p| p.host_port > 0 && matches!(p.protocol.as_str(), "" | "tcp"))
            {
                let pair = (p.host_port, p.container_port);
                if !ports.contains(&pair) {
                    ports.push(pair);
                }
            }
        }
        self.res_op(
            "pod:create",
            window,
            cx,
            move |client| {
                let pod = client
                    .create_pod(&PodSpec {
                        name: name.clone(),
                        ports,
                    })
                    .map_err(|e| e.to_string())?;
                let mut any_running = false;
                for cid in &ids {
                    let (_, was_running) = client.adopt_container(cid, &pod).map_err(|e| {
                        format!(
                            "Pod “{name}” was created, but moving a container into it failed: {e}"
                        )
                    })?;
                    any_running |= was_running;
                }
                if any_running {
                    client.start_pod(&pod).map_err(|e| e.to_string())?;
                }
                Ok::<_, String>(pod)
            },
            |this, pod, window, cx| this.go(Route::Pod(pod), window, cx),
        );
    }

    pub fn play_kube_form(&self, cx: &Context<'_, Self>) -> Div {
        let Some(form) = &self.res.kube_form else {
            return page("Play Kube", None, div(), empty("Nothing to play", ""));
        };
        let busy = self.engine.read(cx).is_busy("kube:play");
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("kube-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Pods), window, cx),
                )),
            )
            .child(
                button("kube-file", "Open file…", Kind::Subtle, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.pick_kube_file(window, cx)),
                ),
            )
            .child(button("kube-go", "Play", Kind::Primary, busy).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.submit_play_kube(window, cx)),
            ));
        let start = check("kube-start", "Start pods after creating them", form.start).on_click(
            cx.listener(|this, _: &ClickEvent, _, cx| {
                if let Some(f) = &mut this.res.kube_form {
                    f.start = !f.start;
                }
                cx.notify();
            }),
        );
        page(
            "Play Kube",
            Some("Create pods, containers and volumes from Kubernetes YAML".into()),
            actions,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .max_w(px(900.))
                .child(Input::new(&form.yaml).border_2())
                .child(start)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child("Paste YAML above or open a file. Missing images are pulled, which can take a while."),
                ),
        )
    }

    pub fn submit_play_kube(&self, window: &Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.res.kube_form else {
            return;
        };
        let yaml = form.yaml.read(cx).value().to_string();
        let start = form.start;
        if yaml.trim().is_empty() {
            self.toast_error("Paste some Kubernetes YAML or open a file first", cx);
            return;
        }
        self.res_op(
            "kube:play",
            window,
            cx,
            move |client| client.play_kube(&yaml, start),
            |this, report, window, cx| {
                this.go(Route::Page(Page::Pods), window, cx);
                let mut msg = report.summary();
                if !report.errors.is_empty() {
                    msg.push_str(". Errors: ");
                    msg.push_str(&report.errors.join("; "));
                }
                this.res.notice = Some(msg);
            },
        );
    }
}

fn container_status_color(status: &str) -> gpui::Rgba {
    match status.to_lowercase().as_str() {
        "running" => theme::green(),
        "paused" | "created" | "configured" => theme::amber(),
        _ => theme::gray(),
    }
}
