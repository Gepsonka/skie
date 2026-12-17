//! The Images page.

use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::widgets::Cell;
use skie_podman::models::Image;

use super::table::{self, Data, Spec};
use crate::app::App;
use crate::fmt::{format_age, format_size};

pub(super) fn render(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let view = app.images();
    let all = &app.snapshot().images;
    let rows = view.visible(all);
    let now = now_unix();
    let spec = Spec {
        title: "Images",
        noun: "images",
        empty: "No images yet. Press p to pull one.",
        header: &[
            "REPOSITORY",
            "TAG",
            "IMAGE ID",
            "CREATED",
            "SIZE",
            "USED BY",
        ],
        widths: &[
            Constraint::Fill(3),
            Constraint::Fill(1),
            Constraint::Length(13),
            Constraint::Length(14),
            Constraint::Length(10),
            Constraint::Length(8),
        ],
        cells: &|image: &Image| {
            let (repository, tag) = image.primary_tag();
            let used = if image.containers > 0 {
                image.containers.to_string()
            } else {
                String::new()
            };
            vec![
                Cell::from(repository),
                Cell::from(tag),
                Cell::from(image.short_id().to_owned()),
                Cell::from(format_age(image.created, now)),
                Cell::from(format_size(image.size)),
                Cell::from(used),
            ]
        },
        confirm: &|name| format!("Remove {name}? (y/N)"),
        prune: "",
        prompt: "Pull image:",
    };
    let data = Data {
        mode: view.mode(),
        filter: view.filter(),
        selected: view.selected_index(&rows),
        rows: &rows,
        total: all.len(),
    };
    table::render(frame, area, &spec, &data);
}

/// Seconds since the epoch; the clock is read here, at the edge, so age formatting stays pure.
pub(super) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .unwrap_or(0)
}
