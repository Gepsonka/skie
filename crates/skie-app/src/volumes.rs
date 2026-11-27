//! Volumes: list, create, details (usage + inspect), prune.

use gpui::{ClickEvent, Context, Div, Window, div, prelude::*};
use skie_podman::{VolumeSpec, models::Volume};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    fmt, forms,
    pages::{matches_filter, run},
    resources::{ResTab, form_card, form_field},
    sort::{List, SortKey, sort_volumes},
    theme,
    ui::{Kind, W, button, card, cell, eid, empty, kv, page, table, table_row, text_cell},
};

impl Skie {
    pub fn volumes(&self, engine: &Engine, cx: &Context<Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        let prune = button(
            "prune-volumes",
            if self.res.prune_armed {
                "Click again to prune"
            } else {
                "Prune unused"
            },
            if self.res.prune_armed {
                Kind::Danger
            } else {
                Kind::Subtle
            },
            engine.is_busy("volume:prune"),
        )
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
            if !this.res.prune_armed {
                this.res.prune_armed = true;
                cx.notify();
                return;
            }
            this.res.prune_armed = false;
            this.res_op(
                "volume:prune",
                window,
                cx,
                |c| c.prune_volumes(),
                |this, pruned, _, cx| {
                    let removed = pruned.iter().filter(|p| p.error.is_none()).count();
                    let freed: u64 = pruned.iter().map(|p| p.size).sum();
                    let failed: Vec<_> = pruned.iter().filter_map(|p| p.error.as_deref()).collect();
                    let mut msg = if removed == 0 && failed.is_empty() {
                        "No unused volumes to remove.".to_owned()
                    } else {
                        format!(
                            "Removed {removed} unused volume{} ({} freed).",
                            if removed == 1 { "" } else { "s" },
                            fmt::bytes(freed)
                        )
                    };
                    if !failed.is_empty() {
                        msg.push_str(&format!(" Failed: {}", failed.join("; ")));
                    }
                    this.res.notice = Some(msg);
                    cx.notify();
                },
            );
        }));
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.search_box())
            .child(prune)
            .child(
                button("create-volume", "Create volume", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.go(Route::VolumeCreate, window, cx)
                    }),
                ),
            );
        self.gated(
            engine,
            cx,
            "Volumes",
            format!("{} volumes", s.volumes.len()),
            actions,
            || {
                let notice = self.notice_bar(cx);
                let wrap = |inner: Div| {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .gap_3()
                        .children(notice)
                        .child(inner)
                };
                if s.volumes.is_empty() {
                    return wrap(empty(
                        "No volumes",
                        "Create a volume, or run a container with one.",
                    ));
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
                        let open = v.name.clone();
                        table_row()
                            .child(self.row_checkbox(List::Volumes, &v.name, cx))
                            .child(cell(
                                cols[0].1,
                                div()
                                    .id(eid(format!("open-vol-{}", v.name)))
                                    .truncate()
                                    .cursor_pointer()
                                    .text_color(theme::accent_hover())
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.go(Route::Volume(open.clone()), window, cx)
                                        },
                                    ))
                                    .child(v.name.clone()),
                            ))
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
                wrap(self.with_bulk_bar(
                    List::Volumes,
                    engine,
                    table("volumes-table", header, rows),
                    cx,
                ))
            },
        )
    }

    pub fn volume_detail(&self, name: &str, engine: &Engine, cx: &Context<Self>) -> Div {
        let back = button("back-volumes", "← Volumes", Kind::Subtle, false).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Volumes), window, cx),
        ));
        let Some(v) = engine.snapshot.volumes.iter().find(|v| v.name == name) else {
            return page(
                "Volume",
                None,
                back,
                if engine.is_running() {
                    empty("This volume no longer exists", "It may have been removed.")
                } else {
                    self.offline(engine, cx)
                },
            );
        };
        let key = format!("volume:{}", v.name);
        let vname = v.name.clone();
        let delete = button("vd-delete", "Delete", Kind::Danger, engine.is_busy(&key)).on_click(
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                let n = vname.clone();
                this.res_op(
                    key.clone(),
                    window,
                    cx,
                    move |c| c.remove_volume(&n, false),
                    |this, _, window, cx| this.go(Route::Page(Page::Volumes), window, cx),
                );
            }),
        );

        let tabs = self.res_tabs(
            cx,
            &[(ResTab::Summary, "Summary"), (ResTab::Inspect, "Inspect")],
        );
        let body = match self.res.tab {
            ResTab::Inspect => self.text_panel(
                cx,
                "vol-inspect",
                &self.res.inspect,
                &self.res.inspect_scroll,
                "details",
                format!("{}-inspect.json", v.name),
                None,
            ),
            _ => {
                let mut labels: Vec<_> = v.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
                labels.sort();
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        card()
                            .flex_none()
                            .child(kv("Name", v.name.clone()))
                            .child(kv("Driver", v.driver.clone()))
                            .child(kv("Scope", v.scope.clone()))
                            .child(kv("Mountpoint", v.mountpoint.clone()))
                            .child(kv("Created", fmt::date(&v.created_at)))
                            .child(kv(
                                "Labels",
                                if labels.is_empty() {
                                    "—".into()
                                } else {
                                    labels.join(", ")
                                },
                            )),
                    )
                    .child(self.used_by(cx, engine, "volume"))
            }
        };
        page(
            &v.name,
            Some(format!("{} volume", v.driver)),
            div().flex().gap_2().child(back).child(delete),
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

    pub fn volume_create(&self, cx: &Context<Self>) -> Div {
        let Some(form) = &self.res.volume_form else {
            return page("Create volume", None, div(), empty("Nothing to create", ""));
        };
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("vol-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Volumes), window, cx)
                    },
                )),
            )
            .child(
                button(
                    "vol-create-go",
                    "Create volume",
                    Kind::Primary,
                    self.engine.read(cx).is_busy("volume:create"),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.submit_volume_create(window, cx)
                })),
            );
        page(
            "Create volume",
            Some("Persistent storage that containers can mount".into()),
            actions,
            form_card()
                .child(form_field(
                    "Name",
                    "Leave empty for a random name.",
                    &form.name,
                ))
                .child(form_field(
                    "Driver",
                    "Leave empty for the default (local).",
                    &form.driver,
                ))
                .child(form_field(
                    "Labels",
                    "Comma-separated key=value pairs.",
                    &form.labels,
                )),
        )
    }

    pub fn submit_volume_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.res.volume_form else {
            return;
        };
        let read = |s: &gpui::Entity<gpui_component::input::InputState>| {
            s.read(cx).value().trim().to_owned()
        };
        let labels = match forms::parse_env(&read(&form.labels)) {
            Ok(l) => l,
            Err(_) => {
                self.toast_error("Invalid label (expected key=value, comma-separated)", cx);
                return;
            }
        };
        let spec = VolumeSpec {
            name: read(&form.name),
            driver: read(&form.driver),
            labels,
        };
        self.res_op(
            "volume:create",
            window,
            cx,
            move |c| c.create_volume(&spec),
            |this, vol, window, cx| this.go(Route::Volume(vol.name), window, cx),
        );
    }
}
