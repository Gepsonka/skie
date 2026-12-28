//! The pages that are plain tables: plain tables over the shared list state.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Cell, Paragraph, Wrap};
use skie_extensions::{ExtState, ExtensionInfo};
use skie_podman::machine::{Machine, machines_supported};
use skie_podman::models::{Network, Pod, Volume, parse_rfc3339};

use super::table::{self, Spec};
use crate::app::App;
use crate::compose::status_text;
use crate::extensions::state_word;
use crate::fmt::{format_age, format_size};
use crate::machines::state_label;
use crate::networks::{format_flags, format_subnets};
use crate::pods::is_running;
use crate::quadlet_worker::unit_of;
use crate::registries::Login;
use crate::tasks::{Task, TaskState};
use crate::theme;
use crate::watch::now_unix;
use skie_podman::compose::{ComposeProject, ProjectStatus};
use skie_podman::tools::Seen;
use skie_podman::{Secret, SshAuth, SshConnection};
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
        empty: "No pods yet. Press n to create one.",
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
                Style::new().fg(theme::green())
            } else if pod.status.eq_ignore_ascii_case("degraded") {
                Style::new().fg(theme::amber())
            } else {
                Style::new().fg(theme::gray())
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
        prune: "Remove all stopped pods? (y/N)",
        prompt: "",
    };
    table::render_list(frame, area, &spec, app.pods(), &app.snapshot().pods);
}

pub(super) fn volumes(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let now = now_unix();
    // Adding the sizes up takes a moment; until then the column is empty.
    let size = |name: &str| match app.disk() {
        Some(Ok(disk)) => disk
            .volume_sizes
            .get(name)
            .map_or_else(String::new, |size| {
                format_size(i64::try_from(*size).unwrap_or(i64::MAX))
            }),
        _ => String::new(),
    };
    let spec = Spec {
        title: "Volumes",
        noun: "volumes",
        empty: "No volumes yet. Press n to create one.",
        header: &["NAME", "DRIVER", "SIZE", "MOUNTPOINT", "CREATED"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Fill(3),
            Constraint::Length(14),
        ],
        cells: &|volume: &Volume| {
            vec![
                Cell::from(volume.name.clone()),
                Cell::from(volume.driver.clone()),
                Cell::from(size(&volume.name)),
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
        empty: "No networks yet. Press n to create one.",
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

pub(super) fn compose(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let spec = Spec {
        title: "Compose",
        noun: "projects",
        empty: "No Compose projects. Start one with podman compose up and it shows here.",
        header: &["PROJECT", "STATUS", "SERVICES", "FOLDER"],
        widths: &[
            Constraint::Fill(1),
            Constraint::Length(18),
            Constraint::Fill(2),
            Constraint::Fill(2),
        ],
        cells: &|project: &ComposeProject| {
            let color = match project.status() {
                ProjectStatus::Running => theme::green(),
                ProjectStatus::Partial => theme::amber(),
                ProjectStatus::Stopped => theme::gray(),
            };
            vec![
                Cell::from(project.name.clone()),
                Cell::from(status_text(project)).style(Style::new().fg(color)),
                Cell::from(project.services().join(", ")),
                Cell::from(project.working_dir.clone().unwrap_or_default()),
            ]
        },
        confirm: &|name| format!("Remove the containers of {name}? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, app.compose(), app.projects());
}

pub(super) fn secrets(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let now = now_unix();
    let spec = Spec {
        title: "Secrets",
        noun: "secrets",
        empty: "No secrets yet. Press n to create one.",
        header: &["NAME", "ID", "CREATED", "CHANGED"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Fill(1),
            Constraint::Length(16),
            Constraint::Length(16),
        ],
        cells: &|secret: &Secret| {
            vec![
                Cell::from(secret.name.clone()),
                Cell::from(secret.id.chars().take(12).collect::<String>()),
                Cell::from(age(&secret.created_at, now)),
                Cell::from(age(&secret.updated_at, now)),
            ]
        },
        confirm: &|name| format!("Remove secret {name}? Its value is lost (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, app.secrets(), &app.snapshot().secrets);
}

pub(super) fn tools(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.tools();
    let Some(seen) = state.seen() else {
        frame.render_widget(
            Paragraph::new("Looking for the programs…")
                .style(Style::new().fg(theme::text()))
                .alignment(Alignment::Center)
                .block(theme::panel().title(" Tools ")),
            area,
        );
        return;
    };
    let spec = Spec {
        title: "Tools",
        noun: "tools",
        empty: "No tools.",
        header: &["PROGRAM", "VERSION", "NEWEST", "WHERE", "FOR"],
        widths: &[
            Constraint::Length(15),
            Constraint::Length(14),
            Constraint::Length(18),
            Constraint::Fill(2),
            Constraint::Fill(2),
        ],
        cells: &|seen: &Seen| {
            let version = seen.found.as_ref().map_or_else(
                || Cell::from("not installed").style(Style::new().fg(theme::amber())),
                |found| Cell::from(found.version.clone().unwrap_or_else(|| "?".to_owned())),
            );
            let newest = match (&seen.latest, seen.newer()) {
                (_, Some(newer)) => {
                    Cell::from(format!("{newer} (i)")).style(Style::new().fg(theme::amber()))
                }
                (Some(Ok(latest)), None) => Cell::from(latest.clone()),
                (Some(Err(_)), None) => {
                    Cell::from("not known").style(Style::new().fg(theme::red()))
                }
                (None, None) => Cell::from("u to check").style(Style::new().fg(theme::text_dim())),
            };
            let place = seen.found.as_ref().map_or_else(String::new, |found| {
                if found.own {
                    "Skie's own copy".to_owned()
                } else {
                    found.path.display().to_string()
                }
            });
            vec![
                Cell::from(seen.tool.program()),
                version,
                newest,
                Cell::from(place),
                Cell::from(seen.tool.purpose()),
            ]
        },
        confirm: &|name| format!("Remove Skie's own copy of {name}? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, state.list(), seen);
}

pub(super) fn connections(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.connections();
    let entries = state.entries();
    let spec = Spec {
        title: "SSH Connections",
        noun: "SSH engines",
        empty: "No saved SSH engines. Press n to add one.",
        header: &[
            "ACTIVE",
            "NAME",
            "DESTINATION",
            "PORT",
            "LOGIN",
            "CHANGES",
            "DEFAULT",
        ],
        widths: &[
            Constraint::Length(6),
            Constraint::Fill(1),
            Constraint::Fill(2),
            Constraint::Length(6),
            Constraint::Fill(2),
            Constraint::Length(9),
            Constraint::Length(7),
        ],
        cells: &|connection: &SshConnection| {
            vec![
                Cell::from(if state.active() == Some(connection.name.as_str()) {
                    "*"
                } else {
                    ""
                }),
                Cell::from(connection.name.clone()),
                Cell::from(connection.destination()),
                Cell::from(connection.port.to_string()),
                Cell::from(match (connection.auth, &connection.identity_file) {
                    (SshAuth::Password, _) => "password".to_owned(),
                    (SshAuth::Key, Some(path)) => path.display().to_string(),
                    (SshAuth::Key, None) => "SSH agent".to_owned(),
                }),
                Cell::from(if connection.read_only {
                    "read-only"
                } else {
                    "allowed"
                }),
                Cell::from(if state.is_default(&connection.name) {
                    "yes"
                } else {
                    ""
                }),
            ]
        },
        confirm: &|name| format!("Remove saved SSH engine {name}? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, state.list(), &entries);
}

pub(super) fn registries(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.registries();
    let (text, color) = match state.logins(app.extensions().all()) {
        Some(Ok(logins)) => {
            let spec = Spec {
                title: "Registries",
                noun: "registries",
                empty: "No saved logins. Press n to log in to a registry.",
                header: &["REGISTRY", "USER", "KEPT IN"],
                widths: &[
                    Constraint::Fill(1),
                    Constraint::Fill(1),
                    Constraint::Fill(1),
                ],
                cells: &|login: &Login| {
                    vec![
                        Cell::from(login.registry.clone()),
                        Cell::from(login.username.clone()),
                        Cell::from(login.extension.as_ref().map_or_else(
                            || "keychain".to_owned(),
                            |extension| format!("extension {extension}"),
                        )),
                    ]
                },
                confirm: &|name| format!("Forget the login for {name}? (y/N)"),
                prune: "",
                prompt: "",
            };
            table::render_list(frame, area, &spec, state.list(), &logins);
            return;
        }
        Some(Err(error)) => (format!("{error}\n\nR: try again"), theme::red()),
        None => ("Reading the saved logins…".to_owned(), theme::text()),
    };
    frame.render_widget(
        Paragraph::new(text)
            .style(Style::new().fg(color))
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(theme::panel().title(" Registries ")),
        area,
    );
}

pub(super) fn tasks(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let now = now_unix();
    let spec = Spec {
        title: "Tasks",
        noun: "tasks",
        empty: "Nothing yet. Pulls, builds and everything else that takes a while is listed here.",
        header: &["TASK", "STATE", "", "STARTED"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Length(8),
            Constraint::Fill(3),
            Constraint::Length(14),
        ],
        cells: &|task: &Task| {
            let (state, text, color) = match &task.state {
                TaskState::Running(text) => ("running", text, theme::amber()),
                TaskState::Done(text) => ("done", text, theme::green()),
                TaskState::Failed(text) => ("failed", text, theme::red()),
            };
            vec![
                Cell::from(task.title.clone()),
                Cell::from(state).style(Style::new().fg(color)),
                Cell::from(text.lines().next().unwrap_or_default().to_owned()),
                Cell::from(format_age(task.started, now)),
            ]
        },
        confirm: &str::to_owned,
        prune: "",
        prompt: "",
    };
    let tasks = app.tasks();
    table::render_list(frame, area, &spec, tasks.list(), tasks.items());
}

pub(super) fn extensions(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.extensions();
    let spec = Spec {
        title: "Extensions",
        noun: "extensions",
        empty: if state.installed().is_some() {
            "No extensions yet. Press n to install one from a folder, p from an image."
        } else {
            "Starting the extensions…"
        },
        header: &["NAME", "VERSION", "STATE", "ABOUT"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Length(10),
            Constraint::Length(9),
            Constraint::Fill(4),
        ],
        cells: &|extension: &ExtensionInfo| {
            let (color, about) = match &extension.state {
                ExtState::Active => (theme::green(), &extension.description),
                ExtState::Disabled => (theme::gray(), &extension.description),
                ExtState::Failed(error) => (theme::red(), error),
            };
            vec![
                Cell::from(extension.name.clone()),
                Cell::from(extension.version.clone()),
                Cell::from(state_word(&extension.state)).style(Style::new().fg(color)),
                Cell::from(about.lines().next().unwrap_or_default().to_owned()),
            ]
        },
        confirm: &|name| format!("Uninstall {name} and delete its folder? (y/N)"),
        prune: "",
        prompt: "",
    };
    let installed = state.installed().unwrap_or_default();
    table::render_list(frame, area, &spec, state.list(), installed);
}

pub(super) fn machines(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.machines();
    let mut message = |text: String, color: Color| {
        frame.render_widget(
            Paragraph::new(text)
                .style(Style::new().fg(color))
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true })
                .block(theme::panel().title(" Machines ")),
            area,
        );
    };
    match state.machines() {
        None => message("Listing the Podman machines…".to_owned(), theme::text()),
        Some(Err(error)) if !machines_supported() => message(
            format!("Podman runs natively on this system, so it has no machines. ({error})"),
            theme::text(),
        ),
        Some(Err(error)) => message(
            format!("{error}\n\nn: create a machine   R: try again"),
            theme::red(),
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
                        Style::new().fg(theme::green())
                    } else if machine.starting {
                        Style::new().fg(theme::amber())
                    } else {
                        Style::new().fg(theme::gray())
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
                .block(theme::panel().title(" Quadlets ")),
            area,
        );
    };
    match state.loaded() {
        None => message("Listing the quadlets…".to_owned(), theme::text()),
        Some(Err(error)) => message(format!("{error}\n\nR: try again"), theme::red()),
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
                        Style::new().fg(theme::green())
                    } else if quadlet.is_failed() {
                        Style::new().fg(theme::red())
                    } else {
                        Style::new().fg(theme::gray())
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
