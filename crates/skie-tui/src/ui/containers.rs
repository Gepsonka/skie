//! The Containers page.

use ratatui::Frame;
use ratatui::layout::{Constraint, Rect};
use ratatui::style::Style;
use ratatui::widgets::Cell;
use skie_podman::models::{Container, ContainerState};

use super::table::{self, Spec};
use crate::app::App;
use crate::containers::format_ports;
use crate::fmt::format_age;
use crate::theme;
use crate::watch::now_unix;

pub(super) fn render(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let view = app.containers();
    let all = &app.snapshot().containers;
    let rows = view.visible(all);
    // Names are what people look for, so give the longest one room (within reason) before the
    // flexible columns share what is left.
    let name_width = rows
        .iter()
        .map(|container| container.name().chars().count())
        .max()
        .unwrap_or(0)
        .clamp(8, 40);
    let name_width = u16::try_from(name_width).unwrap_or(40);
    let now = now_unix();
    let spec = Spec {
        title: "Containers",
        noun: "containers",
        empty: "No containers yet. Press n to run one.",
        header: &["NAME", "IMAGE", "STATE", "STARTED", "PORTS"],
        widths: &[
            Constraint::Length(name_width),
            Constraint::Fill(2),
            Constraint::Length(9),
            Constraint::Length(15),
            Constraint::Fill(2),
        ],
        cells: &|container: &Container| {
            vec![
                Cell::from(container.name().to_owned()),
                Cell::from(container.image.clone()),
                state(container),
                Cell::from(started(container, now)),
                Cell::from(format_ports(&container.ports)),
            ]
        },
        confirm: &|name| format!("Remove {name}? (y/N)"),
        prune: "Remove all stopped containers? (y/N)",
        prompt: "",
    };
    table::render_list(frame, area, &spec, view.list(), all);
}

/// The state in one word, or the health while it runs with a health check.
fn state(container: &Container) -> Cell<'static> {
    let (word, color) = match (container.container_state(), container.status.as_str()) {
        (ContainerState::Running, health @ "healthy") => (health, theme::green()),
        (ContainerState::Running, health @ "unhealthy") => (health, theme::red()),
        (ContainerState::Running, health @ "starting") => (health, theme::amber()),
        (ContainerState::Running, _) => (container.state.as_str(), theme::green()),
        (ContainerState::Paused, _) => (container.state.as_str(), theme::amber()),
        (ContainerState::Created | ContainerState::Exited, _) => {
            (container.state.as_str(), theme::gray())
        }
        (ContainerState::Other, _) => (container.state.as_str(), theme::text()),
    };
    Cell::from(word.to_owned()).style(Style::new().fg(color))
}

/// How long ago it was started; nothing if it never was.
fn started(container: &Container, now: i64) -> String {
    if container.started_at > 0 {
        format_age(container.started_at, now)
    } else {
        String::new()
    }
}
