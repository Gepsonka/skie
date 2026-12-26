//! The dashboard's Disk card.

use std::collections::BTreeMap;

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
    /// Measures what everything takes up. Podman reads every file for it, so only when asked.
    /// `labels` are for the first time and for later ones.
    pub fn measure_button(
        &self,
        id: &'static str,
        labels: [&'static str; 2],
        cx: &Context<'_, Self>,
    ) -> impl IntoElement + use<> {
        let loading = self.res.disk_loading;
        let [first, again] = labels;
        let label = match (loading, &self.res.disk) {
            (true, _) => "Measuring…",
            (false, None) => first,
            (false, Some(_)) => again,
        };
        button(id, label, Kind::Subtle, loading).on_click(cx.listener(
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
        ))
    }

    /// The size of each volume, as far as it has been measured.
    pub fn volume_sizes(&self) -> Option<&BTreeMap<String, u64>> {
        self.disk_usage().map(|usage| &usage.volume_sizes)
    }

    fn disk_usage(&self) -> Option<&DiskUsage> {
        self.res.disk.as_ref()?.as_ref().ok()
    }

    pub fn volume_size_text(&self, name: &str) -> String {
        self.volume_sizes()
            .and_then(|sizes| sizes.get(name))
            .map_or_else(|| "—".to_owned(), |size| fmt::bytes(*size))
    }

    pub fn disk_card(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let store = &engine.snapshot.info.store;
        card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Disk"))
                    .child(
                        self.measure_button("disk-measure", ["Measure", "Measure again"], cx),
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
            .children(measure_error(self.res.disk.as_ref()))
            .children(self.disk_usage().map(measured))
    }
}

/// Why there are no sizes, if measuring failed.
pub fn measure_error(result: Option<&Result<DiskUsage, String>>) -> Option<Div> {
    let error = result?.as_ref().err()?;
    Some(
        div()
            .debug_selector(|| "measure-error".into())
            .text_sm()
            .text_color(theme::red())
            .child(format!(
                "Couldn't measure images, containers and volumes: {error}"
            )),
    )
}

fn measured(usage: &DiskUsage) -> Div {
    div()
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
        ))
}
