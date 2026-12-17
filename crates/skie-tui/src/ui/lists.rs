//! The Pods, Volumes and Networks pages: plain tables over the shared list state.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Cell, Paragraph, Wrap};
use skie_podman::machine::{Machine, machines_supported};
use skie_podman::models::{Network, Pod, Volume, parse_rfc3339};

use super::images::now_unix;
use super::table::{self, Spec};
use crate::app::App;
use crate::fmt::{format_age, format_size};
use crate::machines::state_label;
use crate::networks::{format_flags, format_subnets};
use crate::pods::is_running;
use crate::quadlet_worker::unit_of;
use skie_quadlet::{Kind, Quadlet};

/// How long ago a Podman RFC 3339 timestamp was, or empty when it cannot be read.
fn age(created: &str, now: i64) -> String {
    parse_rfc3339(created).map_or_else(String::new, |at| format_age(at, now))
}

pub(super) fn pods(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let now = now_unix();
    let spec = Spec {
        title: "Pods",
        noun: "pods",
        empty: "No pods yet.",
        header: &["NAME", "ID", "STATUS", "CONTAINERS", "CREATED"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Length(13),
            Constraint::Length(10),
            Constraint::Length(12),
            Constraint::Fill(1),
        ],
        cells: &|pod: &Pod| {
            let status = if is_running(pod) {
                Style::new().fg(Color::Green)
            } else if pod.status.eq_ignore_ascii_case("degraded") {
                Style::new().fg(Color::Yellow)
            } else {
                Style::new().fg(Color::DarkGray)
            };
            vec![
                Cell::from(pod.name.clone()),
                Cell::from(pod.short_id().to_owned()),
                Cell::from(pod.status.clone()).style(status),
                Cell::from(pod.containers.len().to_string()),
                Cell::from(age(&pod.created, now)),
            ]
        },
        confirm: &|name| format!("Remove pod {name} and its containers? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, app.pods(), &app.snapshot().pods);
}

pub(super) fn volumes(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let now = now_unix();
    let spec = Spec {
        title: "Volumes",
        noun: "volumes",
        empty: "No volumes yet.",
        header: &["NAME", "DRIVER", "MOUNTPOINT", "CREATED"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Length(9),
            Constraint::Fill(3),
            Constraint::Length(14),
        ],
        cells: &|volume: &Volume| {
            vec![
                Cell::from(volume.name.clone()),
                Cell::from(volume.driver.clone()),
                Cell::from(volume.mountpoint.clone()),
                Cell::from(age(&volume.created_at, now)),
            ]
        },
        confirm: &|name| format!("Remove volume {name}? (y/N)"),
        prune: "Delete ALL unused volumes and their data? (y/N)",
        prompt: "",
    };
    table::render_list(frame, area, &spec, app.volumes(), &app.snapshot().volumes);
}

pub(super) fn networks(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let now = now_unix();
    let spec = Spec {
        title: "Networks",
        noun: "networks",
        empty: "No networks yet.",
        header: &["NAME", "DRIVER", "SUBNETS", "OPTIONS", "CREATED"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Length(9),
            Constraint::Fill(2),
            Constraint::Fill(1),
            Constraint::Length(14),
        ],
        cells: &|network: &Network| {
            vec![
                Cell::from(network.name.clone()),
                Cell::from(network.driver.clone()),
                Cell::from(format_subnets(network)),
                Cell::from(format_flags(network)),
                Cell::from(age(&network.created, now)),
            ]
        },
        confirm: &|name| format!("Remove network {name}? (y/N)"),
        prune: "Remove all unused networks? (y/N)",
        prompt: "",
    };
    table::render_list(frame, area, &spec, app.networks(), &app.snapshot().networks);
}

pub(super) fn machines(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.machines();
    let mut message = |text: String, color: Color| {
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::new().fg(color))
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(Block::bordered().title(" Machines ")),
            area,
        );
    };
    match state.machines() {
        None => message("Listing the Podman machines…".to_owned(), Color::Reset),
        Some(Err(error)) if !machines_supported() => message(
            format!("Podman runs natively on this system, so it has no machines. ({error})"),
            Color::Reset,
        ),
        Some(Err(error)) => message(
            format!("{error}\n\nn: create a machine   R: try again"),
            Color::Red,
        ),
        Some(Ok(machines)) => {
            let spec = Spec {
                title: "Machines",
                noun: "machines",
                empty: "No Podman machines yet. Press n to create one.",
                header: &["", "NAME", "VM TYPE", "STATE", "CPUS", "MEMORY", "DISK"],
                widths: &[
                    Constraint::Length(2),
                    Constraint::Fill(2),
                    Constraint::Length(10),
                    Constraint::Length(10),
                    Constraint::Length(6),
                    Constraint::Length(10),
                    Constraint::Length(10),
                ],
                cells: &|machine: &Machine| {
                    let style = if machine.running {
                        Style::new().fg(Color::Green)
                    } else if machine.starting {
                        Style::new().fg(Color::Yellow)
                    } else {
                        Style::new().fg(Color::DarkGray)
                    };
                    vec![
                        Cell::from(if machine.default { "*" } else { "" }),
                        Cell::from(machine.name.clone()),
                        Cell::from(machine.vm_type.clone()),
                        Cell::from(state_label(machine)).style(style),
                        Cell::from(machine.cpus.to_string()),
                        Cell::from(format_size(
                            i64::try_from(machine.memory).unwrap_or(i64::MAX),
                        )),
                        Cell::from(format_size(
                            i64::try_from(machine.disk_size).unwrap_or(i64::MAX),
                        )),
                    ]
                },
                confirm: &|name| format!("Delete machine {name} and its disk? (y/N)"),
                prune: "",
                prompt: "",
            };
            table::render_list(frame, area, &spec, state.list(), machines);
        }
    }
}

pub(super) fn quadlets(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.quadlets();
    let mut message = |text: String, color: Color| {
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::new().fg(color))
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(Block::bordered().title(" Quadlets ")),
            area,
        );
    };
    match state.loaded() {
        None => message("Listing the quadlets…".to_owned(), Color::Reset),
        Some(Err(error)) => message(format!("{error}\n\nR: try again"), Color::Red),
        Some(Ok(found)) => {
            let title = format!("Quadlets on {}", found.place);
            let spec = Spec {
                title: &title,
                noun: "quadlets",
                empty: "No quadlets yet. Press n to create one.",
                header: &["NAME", "KIND", "STATE", "UNIT", "APP"],
                widths: &[
                    Constraint::Fill(2),
                    Constraint::Length(10),
                    Constraint::Length(18),
                    Constraint::Fill(2),
                    Constraint::Fill(1),
                ],
                cells: &|quadlet: &Quadlet| {
                    let style = if quadlet.is_active() {
                        Style::new().fg(Color::Green)
                    } else if quadlet.is_failed() {
                        Style::new().fg(Color::Red)
                    } else {
                        Style::new().fg(Color::DarkGray)
                    };
                    vec![
                        Cell::from(quadlet.name.clone()),
                        Cell::from(quadlet.kind().map_or("", Kind::label)),
                        Cell::from(if quadlet.status.is_empty() {
                            "unknown".to_owned()
                        } else {
                            quadlet.status.clone()
                        })
                        .style(style),
                        Cell::from(unit_of(quadlet)),
                        Cell::from(quadlet.app.clone()),
                    ]
                },
                confirm: &|name| format!("Stop and delete quadlet {name}? (y/N)"),
                prune: "",
                prompt: "",
            };
            table::render_list(frame, area, &spec, state.list(), &found.quadlets);
        }
    }
}
