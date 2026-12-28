//! The pages that are text instead of a list: the dashboard, Docker, troubleshooting and the
//! settings. They are built as [`Line`]s from plain data; scrolling is a [`Scroll`].

use std::cell::Cell;
use std::path::Path;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::DiskUsage;
use skie_podman::compose::ComposeProject;
use skie_podman::docker_compat::{Compat, Guidance, Os, Status, guidance};
use skie_podman::stats::Totals;

use crate::engine::{Connection, Snapshot};
use crate::extensions::{Extensions, provider_line};
use crate::fmt::{bar, count, format_size};
use skie_podman::proxy::ProxyMode;

use crate::settings::Settings;
use crate::theme;

/// How a line looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Ordinary text.
    Plain,
    /// The name of a section.
    Heading,
    /// Something is as it should be.
    Good,
    /// Something needs a look.
    Bad,
    /// Less important.
    Dim,
    /// A command to type or copy.
    Command,
}

/// One line of a text page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// What it says.
    pub text: String,
    /// How it looks.
    pub look: Look,
}

/// The lines of a text page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lines(Vec<Line>);

/// Width of the labels.
const LABEL: usize = 15;
/// Width of a bar.
const BAR: usize = 24;

impl Lines {
    /// Add a line.
    pub fn push(&mut self, look: Look, text: impl Into<String>) {
        self.0.push(Line {
            text: text.into(),
            look,
        });
    }

    /// Add a heading, with an empty line before it.
    pub fn heading(&mut self, text: &str) {
        if !self.0.is_empty() {
            self.push(Look::Plain, "");
        }
        self.push(Look::Heading, text);
    }

    /// Add a labelled value; nothing when there is none.
    pub fn pair(&mut self, label: &str, value: &str) {
        if !value.is_empty() {
            self.push(Look::Plain, format!("{label:<LABEL$} {value}"));
        }
    }

    /// Add every line of a longer text.
    pub fn text(&mut self, look: Look, text: &str) {
        for line in text.lines() {
            self.push(look, line);
        }
    }

    /// The lines, broken at spaces to fit `width`.
    #[must_use]
    pub fn wrapped(&self, width: usize) -> Vec<Line> {
        let width = width.max(1);
        let mut out = Vec::new();
        for line in &self.0 {
            // Commands stay whole: broken ones cannot be copied.
            if line.look == Look::Command || line.text.chars().count() <= width {
                out.push(line.clone());
                continue;
            }
            let mut row = String::new();
            for word in line.text.split(' ').flat_map(|word| pieces(word, width)) {
                let longer = row
                    .chars()
                    .count()
                    .saturating_add(word.chars().count())
                    .saturating_add(1);
                if !row.trim().is_empty() && longer > width {
                    out.push(Line {
                        text: std::mem::take(&mut row),
                        look: line.look,
                    });
                } else if !row.is_empty() || word.is_empty() {
                    row.push(' ');
                }
                row.push_str(&word);
            }
            out.push(Line {
                text: row,
                look: line.look,
            });
        }
        out
    }

    /// Everything as plain text.
    #[must_use]
    pub fn plain(&self) -> String {
        self.0
            .iter()
            .flat_map(|line| [line.text.as_str(), "\n"])
            .collect()
    }
}

/// A word cut into parts that fit `width`: itself, unless it is a very long one such as a path.
fn pieces(word: &str, width: usize) -> Vec<String> {
    let letters: Vec<char> = word.chars().collect();
    if letters.len() <= width {
        return vec![word.to_owned()];
    }
    letters
        .chunks(width)
        .map(|part| part.iter().collect())
        .collect()
}

/// How far a text is scrolled down. Drawing tells it how much there is.
#[derive(Debug, Default)]
pub struct Scroll {
    top: usize,
    /// Rows that fit, and the last row it can start with.
    fits: Cell<(usize, usize)>,
}

impl Scroll {
    /// The first row to show, when `rows` of them have to fit in `height`.
    pub fn first_row(&self, rows: usize, height: usize) -> usize {
        let last = rows.saturating_sub(height);
        self.fits.set((height, last));
        self.top.min(last)
    }

    /// Back to the top.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Scroll, if this is a key for it.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        let (height, last) = self.fits.get();
        let top = self.top.min(last);
        let page = height.saturating_sub(1).max(1);
        self.top = match key.code {
            KeyCode::Down | KeyCode::Char('j') => top.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => top.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => top.saturating_add(page),
            KeyCode::PageUp => top.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            _ => return false,
        }
        .min(last);
        true
    }
}

/// What to do when there is no engine, as the first thing on the pages that need one.
#[must_use]
pub fn offline(connection: &Connection) -> Lines {
    let mut lines = Lines::default();
    match connection {
        Connection::Running => {}
        Connection::Connecting => lines.push(Look::Dim, connection.describe()),
        Connection::NoPodman => {
            lines.push(
                Look::Bad,
                "Podman is not installed, or not where Skie looks for it.",
            );
            lines.heading("To install it");
            match std::env::consts::OS {
                "macos" => lines.push(Look::Command, "brew install podman"),
                "windows" => lines.push(Look::Command, "winget install RedHat.Podman"),
                _ => {
                    lines.push(Look::Command, "sudo apt install podman");
                    lines.push(Look::Command, "sudo dnf install podman");
                }
            }
            lines.heading("If it is installed");
            lines.push(
                Look::Plain,
                "Enter its path on the Settings page. R looks for it again.",
            );
        }
        Connection::NoMachine => {
            lines.push(Look::Bad, "There is no Podman machine yet.");
            lines.push(
                Look::Plain,
                "On this system, containers run in a small virtual machine that Podman manages.",
            );
            lines.push(Look::Plain, "Press n to create one.");
        }
        Connection::MachineStopped(name) => {
            lines.push(Look::Bad, format!("Podman machine {name} is stopped."));
            lines.push(Look::Plain, "Press s to start it.");
        }
        Connection::MachineStarting(name) => {
            lines.push(Look::Dim, format!("Podman machine {name} is starting…"));
        }
        Connection::Unreachable(reason) => {
            lines.push(Look::Bad, "Podman cannot be reached.");
            lines.text(Look::Plain, reason);
            lines.push(
                Look::Plain,
                "The Troubleshooting page finds out why. R tries again.",
            );
        }
        Connection::Ssh { name, problem, .. } => {
            lines.push(
                Look::Bad,
                format!("The SSH engine {name} cannot be used yet."),
            );
            lines.text(Look::Plain, &problem.to_string());
            lines.push(
                Look::Plain,
                "R tries again. On the Connections page, e edits the engine and L returns to the local one.",
            );
        }
    }
    lines
}

/// What the dashboard is made of.
#[derive(Debug, Clone, Copy)]
pub struct Overview<'a> {
    /// Where the connection stands.
    pub connection: &'a Connection,
    /// Everything the engine has.
    pub snapshot: &'a Snapshot,
    /// The Compose projects among the containers.
    pub projects: &'a [ComposeProject],
    /// What the running containers use together.
    pub usage: Option<&'a Totals>,
    /// What takes up space, once it is known.
    pub disk: Option<&'a Result<DiskUsage, String>>,
    /// The operations going on.
    pub running: &'a [String],
    /// What extensions provide and show.
    pub extensions: &'a Extensions,
}

/// Share of `part` in `whole`, for a bar.
#[expect(
    clippy::cast_precision_loss,
    clippy::as_conversions,
    reason = "a bar has two dozen steps"
)]
fn share(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 / whole as f64
    }
}

fn size(bytes: u64) -> String {
    format_size(i64::try_from(bytes).unwrap_or(i64::MAX))
}

/// A rate in bytes per second.
#[expect(
    clippy::cast_possible_truncation,
    clippy::as_conversions,
    reason = "a float cast saturates, and nobody reads fractions of a byte"
)]
fn rate(bytes_per_second: f64) -> String {
    format!("{}/s", format_size(bytes_per_second as i64))
}

/// The dashboard.
#[must_use]
pub fn dashboard(about: &Overview<'_>) -> Lines {
    if *about.connection != Connection::Running {
        return offline(about.connection);
    }
    let mut lines = Lines::default();
    let snapshot = about.snapshot;
    let host = &snapshot.info.host;
    lines.push(
        Look::Good,
        format!("● Podman {} is running", snapshot.info.version.version),
    );
    lines.pair("Host", &host.hostname);
    lines.pair(
        "System",
        &format!("{} {}, {}", host.os, host.arch, host.kernel),
    );
    lines.pair(
        "Has",
        &format!(
            "{}, {} memory",
            count(usize::try_from(host.cpus).unwrap_or(usize::MAX), "CPU"),
            size(host.mem_total)
        ),
    );

    lines.heading("Running containers use");
    match about.usage {
        None => lines.push(Look::Dim, "Measuring…"),
        Some(usage) => {
            let cores = f64::from(host.cpus.max(1));
            lines.pair(
                "CPU",
                &format!(
                    "{} {:.1}% of {}",
                    bar(usage.cpu_percent / 100.0 / cores, BAR),
                    usage.cpu_percent / cores,
                    count(usize::try_from(host.cpus).unwrap_or(usize::MAX), "CPU"),
                ),
            );
            lines.pair(
                "Memory",
                &format!(
                    "{} {} of {}",
                    bar(share(usage.mem_usage, host.mem_total), BAR),
                    size(usage.mem_usage),
                    size(host.mem_total)
                ),
            );
            lines.pair(
                "Network",
                &format!(
                    "↓ {}   ↑ {}",
                    rate(usage.net_rx_bps),
                    rate(usage.net_tx_bps)
                ),
            );
        }
    }

    lines.heading("There are");
    let running = snapshot
        .containers
        .iter()
        .filter(|container| container.is_running())
        .count();
    lines.pair(
        "Containers",
        &format!("{}, {running} running", snapshot.containers.len()),
    );
    for (label, number) in [
        ("Pods", snapshot.pods.len()),
        ("Images", snapshot.images.len()),
        ("Volumes", snapshot.volumes.len()),
        ("Networks", snapshot.networks.len()),
        ("Compose", about.projects.len()),
        ("Secrets", snapshot.secrets.len()),
    ] {
        lines.pair(label, &number.to_string());
    }

    lines.heading("They take up");
    match about.disk {
        None => lines.push(Look::Dim, "Adding up…"),
        Some(Err(error)) => lines.text(Look::Bad, error),
        Some(Ok(disk)) => {
            let free = |unused: u64| {
                if unused == 0 {
                    String::new()
                } else {
                    format!(", {} of it not in use", size(unused))
                }
            };
            lines.pair(
                "Images",
                &format!("{}{}", size(disk.images), free(disk.unused_images)),
            );
            lines.pair("Containers", &size(disk.containers));
            lines.pair(
                "Volumes",
                &format!("{}{}", size(disk.volumes), free(disk.unused_volumes)),
            );
        }
    }
    let store = &snapshot.info.store;
    if store.allocated > 0 {
        lines.pair(
            "Disk",
            &format!(
                "{} {} of {}",
                bar(share(store.used, store.allocated), BAR),
                size(store.used),
                size(store.allocated)
            ),
        );
    }

    let providers = about.extensions.providers();
    let status = about.extensions.status();
    if !(providers.is_empty() && status.is_empty()) {
        lines.heading("Extensions");
        for provider in &providers {
            lines.push(Look::Plain, provider_line(provider));
        }
        for (name, text) in &status {
            lines.push(Look::Plain, format!("{name}: {text}"));
        }
    }

    if !about.running.is_empty() {
        lines.heading("Going on");
        for task in about.running {
            lines.push(Look::Plain, task.clone());
        }
    }
    lines
}

/// The Docker page: who answers `docker` commands, and how to make it Podman.
#[must_use]
pub fn docker(compat: &Compat, podman: Option<&Path>) -> Lines {
    let mut lines = Lines::default();
    let status = compat.status();
    let (look, title, more) = match &status {
        Status::PodmanCompat { socket } => (
            Look::Good,
            "On: docker commands run against Podman",
            format!("{} is served by Podman", socket.display()),
        ),
        Status::Docker { socket } => (
            Look::Bad,
            "A real Docker engine is in use",
            format!("{} is served by Docker", socket.display()),
        ),
        Status::Remote { host } => (
            Look::Bad,
            "DOCKER_HOST points at a remote engine",
            host.clone(),
        ),
        Status::Stale { socket } => (
            Look::Bad,
            "The Docker socket exists but nothing answers",
            format!("{} is stale or its target is stopped", socket.display()),
        ),
        Status::Other { socket } => (
            Look::Bad,
            "An engine Skie does not know answers on the Docker socket",
            socket.display().to_string(),
        ),
        Status::Disabled => (
            Look::Dim,
            "Off: there is no Docker socket",
            "docker commands have no engine to talk to".to_owned(),
        ),
    };
    lines.push(look, title);
    lines.push(Look::Plain, more);
    for step in advice(compat, podman) {
        lines.heading(&step.title);
        lines.push(Look::Plain, step.detail);
        for command in step.commands {
            lines.push(Look::Command, format!("  {command}"));
        }
    }
    let engines = compat.docker_engines();
    if !engines.is_empty() {
        lines.heading("Docker engines on this computer");
        for engine in engines {
            lines.pair(
                engine.label,
                &format!("{} at {}", engine.version, engine.socket.display()),
            );
        }
    }
    lines
}

/// What to do about `docker` commands, with the commands to copy.
#[must_use]
pub fn advice(compat: &Compat, podman: Option<&Path>) -> Vec<Guidance> {
    guidance(&compat.status(), Os::current(), podman)
}

/// The Settings page. `system_proxy` is what is known about the computer's own proxy.
#[must_use]
pub fn settings(
    settings: &Settings,
    system_proxy: Option<&str>,
    check_updates: bool,
    path: Option<&Path>,
) -> Lines {
    let or = |value: &str, otherwise: &str| {
        if value.is_empty() {
            otherwise.to_owned()
        } else {
            value.to_owned()
        }
    };
    let mut lines = Lines::default();
    lines.heading("Podman");
    lines.pair("Program", &or(&settings.podman_path, "found by itself"));
    lines.pair("Socket", &or(&settings.socket_path, "found by itself"));
    lines.heading("Proxy for pulls and other downloads");
    let mode = settings.proxy_mode();
    lines.pair("From", mode.label());
    match mode {
        ProxyMode::System => lines.push(Look::Dim, system_proxy.unwrap_or("Looking…")),
        ProxyMode::Manual => {
            lines.pair("HTTP", &or(&settings.http_proxy, "none"));
            lines.pair("HTTPS", &or(&settings.https_proxy, "none"));
            lines.pair("Without it", &or(&settings.no_proxy, "nothing"));
        }
        ProxyMode::Off => {}
    }
    lines.push(
        Look::Dim,
        "A Podman machine takes over a change when it next starts from here.",
    );
    lines.heading("This app");
    let colors = theme::APPEARANCES
        .iter()
        .find(|(_, value)| *value == settings.appearance)
        .map_or("System", |(label, _)| *label);
    lines.pair("Appearance", colors);
    lines.pair("First page", &or(&settings.startup_page, "containers"));
    lines.pair(
        "New versions",
        if check_updates {
            "looked for at every start"
        } else {
            "looked for with U"
        },
    );
    lines.push(Look::Plain, "");
    match path {
        Some(path) => lines.push(
            Look::Dim,
            format!(
                "Shared with the desktop app, in {}. Enter changes them.",
                path.display()
            ),
        ),
        None => lines.push(Look::Bad, "There is no folder to keep settings in."),
    }
    lines
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::DiskUsage;
    use skie_podman::models::Container;
    use skie_podman::stats::Totals;

    use super::{Lines, Look, Overview, Scroll, dashboard, offline};
    use crate::engine::{Connection, Snapshot};
    use crate::extensions::Extensions;

    #[test]
    fn long_lines_break_at_spaces_but_commands_stay_whole() {
        let mut lines = Lines::default();
        lines.push(Look::Plain, "one two three four");
        lines.push(Look::Command, "podman machine start somewhere");
        let wrapped: Vec<String> = lines.wrapped(9).into_iter().map(|line| line.text).collect();
        assert_eq!(
            wrapped,
            ["one two", "three", "four", "podman machine start somewhere"]
        );
    }

    #[test]
    fn scrolling_stops_at_both_ends() {
        let mut scroll = Scroll::default();
        let press = |scroll: &mut Scroll, code| {
            assert!(scroll.handle_key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        assert_eq!(scroll.first_row(30, 10), 0);
        press(&mut scroll, KeyCode::Up);
        assert_eq!(scroll.first_row(30, 10), 0);
        press(&mut scroll, KeyCode::PageDown);
        assert_eq!(scroll.first_row(30, 10), 9);
        press(&mut scroll, KeyCode::End);
        press(&mut scroll, KeyCode::Down);
        assert_eq!(scroll.first_row(30, 10), 20);
        assert_eq!(scroll.first_row(5, 10), 0, "everything fits again");
        assert!(!scroll.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
    }

    #[test]
    fn the_dashboard_adds_up_what_there_is() {
        let mut snapshot = Snapshot::default();
        snapshot.info.version.version = "5.6.0".to_owned();
        snapshot.info.host.cpus = 4;
        snapshot.info.host.mem_total = 8_000_000_000;
        snapshot.containers = ["running", "exited"]
            .map(|state| Container {
                state: state.to_owned(),
                ..Container::default()
            })
            .to_vec();
        let usage = Totals {
            cpu_percent: 200.0,
            mem_usage: 2_000_000_000,
            ..Totals::default()
        };
        let disk = Ok(DiskUsage {
            images: 3_000_000_000,
            unused_images: 1_000_000_000,
            ..DiskUsage::default()
        });
        let about = Overview {
            connection: &Connection::Running,
            snapshot: &snapshot,
            projects: &[],
            usage: Some(&usage),
            disk: Some(&disk),
            extensions: &Extensions::default(),
            running: &["Pulling alpine".to_owned()],
        };
        let text = dashboard(&about).plain();
        for expected in [
            "Podman 5.6.0 is running",
            "50.0% of 4 CPUs",
            "2.0 GB of 8.0 GB",
            "2, 1 running",
            "3.0 GB, 1.0 GB of it not in use",
            "Pulling alpine",
        ] {
            assert!(text.contains(expected), "{expected} in:\n{text}");
        }
    }

    #[test]
    fn without_an_engine_it_says_which_key_helps() {
        let text = offline(&Connection::MachineStopped("dev".to_owned())).plain();
        assert!(
            text.contains("dev is stopped") && text.contains("Press s"),
            "{text}"
        );
        let text = offline(&Connection::NoMachine).plain();
        assert!(text.contains("Press n"), "{text}");
    }
}
