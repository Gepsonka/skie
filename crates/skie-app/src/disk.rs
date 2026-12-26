//! The dashboard's Disk card.

use gpui::{ClickEvent, Context, Div, FontWeight, div, prelude::*};
use skie_podman::DiskUsage;

use crate::{
    app::Skie,
    engine::Engine,
    fmt, theme,
    ui::{Kind, button, card},
};

/// A size, and how much of it nothing uses.
fn with_unused(total: u64, unused: u64) -> String {
    if unused == 0 {
        fmt::bytes(total)
    } else {
        format!("{} ({} not in use)", fmt::bytes(total), fmt::bytes(unused))
    }
}

fn row(name: &str, value: String) -> Div {
    div()
        .flex()
        .justify_between()
        .child(div().text_color(theme::text_dim()).child(name.to_owned()))
        .child(value)
}

impl Skie {
    pub fn disk_card(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let store = &engine.snapshot.info.store;
        let loading = self.res.disk_loading;
        let label = match (loading, &self.res.disk) {
            (true, _) => "Measuring…",
            (false, None) => "Measure",
            (false, Some(_)) => "Measure again",
        };
        card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Disk"))
                    .child(
                        button("disk-measure", label, Kind::Subtle, loading).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.res.disk_loading = true;
                                this.load(
                                    cx,
                                    |c| c.disk_usage(),
                                    |r, v| {
                                        r.disk = Some(v);
                                        r.disk_loading = false;
                                    },
                                );
                                cx.notify();
                            },
                        )),
                    ),
            )
            // Missing from old versions of Podman.
            .when(store.allocated > 0, |card| {
                card.child(row(
                    "Used on the engine's disk",
                    format!(
                        "{} of {}",
                        fmt::bytes(store.used),
                        fmt::bytes(store.allocated)
                    ),
                ))
            })
            .children(self.res.disk.as_ref().map(measured))
    }
}

fn measured(result: &Result<DiskUsage, String>) -> Div {
    match result {
        Err(e) => div().text_sm().text_color(theme::red()).child(format!(
            "Couldn't measure images, containers and volumes: {e}"
        )),
        Ok(usage) => div()
            .flex()
            .flex_col()
            .gap_2()
            .child(row(
                "Images",
                with_unused(usage.images, usage.unused_images),
            ))
            .child(row("Written by containers", fmt::bytes(usage.containers)))
            .child(row(
                "Volumes",
                with_unused(usage.volumes, usage.unused_volumes),
            )),
    }
}
