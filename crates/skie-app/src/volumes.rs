//! Volumes: list, create, details (usage + inspect), export and import, prune.

use crate::ui::Clickable as _;
use gpui::{ClickEvent, Context, Div, Window, div, prelude::*};
use skie_podman::{VolumeSpec, models::Volume};

use crate::{
    app::{Page, Route, Skie},
    disk::measure_error,
    engine::Engine,
    fmt, forms,
    pages::{matches_filter, run},
    resources::{ResTab, form_card, form_field},
    sort::{List, SortKey, sort_volumes},
    theme,
    ui::{Kind, W, button, card, cell, eid, empty, kv, page, table, table_row, text_cell},
};

impl Skie {
    pub fn volumes(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let s = &engine.snapshot;
        let q = self.query(cx);
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.search_box())
            .child(self.measure_button("measure-volumes", ["Measure sizes", "Measure again"], cx))
            .child(Self::prune_button(List::Volumes, engine, cx))
            .child(
                button("create-volume", "Create volume", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.go(Route::VolumeCreate, window, cx);
                    }),
                ),
            );
        self.gated(
            engine,
            cx,
            "Volumes",
            fmt::count(s.volumes.len(), "volume"),
            actions,
            || {
                if s.volumes.is_empty() {
                    return empty(
                        "No volumes",
                        "Create a volume, or run a container with one.",
                    );
                }
                let cols = [
                    ("Name", W::Flex),
                    ("Driver", W::Fixed(90.)),
                    ("Mountpoint", W::Flex),
                    ("Size", W::Fixed(90.)),
                    ("Created", W::Fixed(110.)),
                    ("", W::Fixed(90.)),
                ];
                let mut visible: Vec<&Volume> = s
                    .volumes
                    .iter()
                    .filter(|v| matches_filter(&q, &[&v.name, &v.mountpoint]))
                    .collect();
                sort_volumes(
                    &mut visible,
                    self.volume_sizes(),
                    self.lists.sort(List::Volumes),
                );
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
                                    .clickable()
                                    .text_color(theme::accent_text())
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.go(Route::Volume(open.clone()), window, cx);
                                        },
                                    ))
                                    .child(v.name.clone()),
                            ))
                            .child(text_cell(cols[1].1, v.driver.clone()))
                            .child(text_cell(cols[2].1, v.mountpoint.clone()))
                            .child(text_cell(cols[3].1, self.volume_size_text(&v.name)))
                            .child(text_cell(cols[4].1, fmt::date(&v.created_at)))
                            .child(cell(
                                cols[5].1,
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
                    &[
                        Some(SortKey::Name),
                        None,
                        None,
                        Some(SortKey::Size),
                        Some(SortKey::Age),
                        None,
                    ],
                    ids,
                    cx,
                );
                let list = self.with_bulk_bar(
                    List::Volumes,
                    engine,
                    table("volumes-table", header, rows),
                    cx,
                );
                match measure_error(self.res.disk.as_ref()) {
                    None => list,
                    Some(error) => div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .min_h_0()
                        .gap_2()
                        .child(error)
                        .child(list),
                }
            },
        )
    }

    pub fn volume_detail(&self, name: &str, engine: &Engine, cx: &Context<'_, Self>) -> Div {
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
        let busy = engine.is_busy(&key);
        let ename = v.name.clone();
        let export = button("vd-export", "Export…", Kind::Subtle, busy).on_click(
            cx.listener(move |_, _: &ClickEvent, _, cx| Self::export_volume(ename.clone(), cx)),
        );
        let iname = v.name.clone();
        let import = button("vd-import", "Import…", Kind::Subtle, busy).on_click(cx.listener(
            move |_, _: &ClickEvent, window, cx| {
                let route = Route::Volume(iname.clone());
                Self::pick_files(false, window, cx, move |this, paths, _, cx| {
                    // Another volume may be on screen by now.
                    if this.route == route {
                        this.res.volume_import = paths.into_iter().next();
                        cx.notify();
                    }
                });
            },
        ));
        let delete = button("vd-delete", "Delete", Kind::Danger, busy).on_click(cx.listener(
            move |this, _: &ClickEvent, window, cx| {
                let n = vname.clone();
                this.res_op(
                    key.clone(),
                    window,
                    cx,
                    move |c| c.remove_volume(&n, false),
                    |this, (), window, cx| this.go(Route::Page(Page::Volumes), window, cx),
                );
            },
        ));

        let tabs = self.res_tabs(
            cx,
            &[(ResTab::Summary, "Summary"), (ResTab::Inspect, "Inspect")],
        );
        let body = if self.res.tab == ResTab::Inspect {
            Self::text_panel(
                cx,
                "vol-inspect",
                &self.res.inspect,
                &self.res.inspect_scroll,
                "details",
                format!("{}-inspect.json", v.name),
                None,
            )
        } else {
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
                        .child(kv("Size", self.volume_size_text(&v.name)))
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
        };
        page(
            &v.name,
            Some(format!("{} volume", v.driver)),
            div()
                .flex()
                .gap_2()
                .child(back)
                .child(export)
                .child(import)
                .child(delete),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .children(self.volume_import_question(&v.name, busy, cx))
                .child(tabs)
                .child(body),
        )
    }

    pub fn volume_create(&self, cx: &Context<'_, Self>) -> Div {
        let Some(form) = &self.res.volume_form else {
            return page("Create volume", None, div(), empty("Nothing to create", ""));
        };
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("vol-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Volumes), window, cx);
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
                    this.submit_volume_create(window, cx);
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

    pub fn submit_volume_create(&self, window: &Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.res.volume_form else {
            return;
        };
        let read = |s: &gpui::Entity<gpui_component::input::InputState>| {
            s.read(cx).value().trim().to_owned()
        };
        let Ok(labels) = forms::parse_env(&read(&form.labels)) else {
            self.toast_error("Invalid label (expected key=value, comma-separated)", cx);
            return;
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
