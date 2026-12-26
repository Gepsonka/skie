//! The Troubleshooting page: what is wrong on the way to Podman, what to do about it, and a
//! report to add to an issue.

use std::path::Path;

use skie_podman::diagnostics::{Diagnosis, Endpoint, EndpointState};
use skie_podman::machine::Machine;

use crate::detail::sanitize;
use crate::engine::Connection;
use crate::fmt::{count, format_age, format_size};
use crate::info::{Lines, Look};
use crate::machines::state_label;

/// The first thing that is wrong, and what helps.
#[derive(Debug, PartialEq, Eq)]
struct Advice {
    fine: bool,
    title: String,
    text: String,
}

fn problem(title: impl Into<String>, text: impl Into<String>) -> Advice {
    Advice {
        fine: false,
        title: title.into(),
        text: text.into(),
    }
}

/// The first thing that is wrong on the way to the engine; later ones only follow from it.
/// `custom_socket`: the engine address comes from the settings.
fn advise(connection: &Connection, found: &Diagnosis, custom_socket: bool) -> Advice {
    if found.answers() {
        if let Connection::Unreachable(error) = connection {
            return problem(
                "Podman answers, but not properly",
                format!(
                    "It replied to a first contact, then something went wrong: {error}\nPress R to try again, or r to restart its machine."
                ),
            );
        }
        return Advice {
            fine: true,
            title: "Podman is working".to_owned(),
            text: "Skie can reach it. If something else is wrong, the report below helps to find out what: c copies it, w saves it.".to_owned(),
        };
    }
    if custom_socket {
        return problem(
            "The engine socket from the settings does not work",
            "Skie only tries that one while it is set. Correct it on the Settings page, or clear it to let Skie find Podman by itself.",
        );
    }
    if found.podman.is_none() {
        return problem(
            "Podman was not found",
            "If it is installed in an unusual place, enter its path on the Settings page. The dashboard says how to install it.",
        );
    }
    if let Some(Err(error)) = &found.version {
        return problem("The podman program does not run", error.clone());
    }
    match &found.machines {
        Some(Err(error)) => problem("Podman cannot list its machines", error.clone()),
        Some(Ok(machines)) => found.machine().map_or_else(
            || {
                problem(
                    "There is no Podman machine yet",
                    "On this system, containers run in a small virtual machine that Podman manages. Create one on the Machines page (7).",
                )
            },
            |machine| advise_machine(machine, machines),
        ),
        // Podman runs directly on this system.
        None if found
            .endpoints
            .iter()
            .any(|endpoint| endpoint.state == EndpointState::Denied) =>
        {
            problem(
                "Skie may not open Podman's socket",
                "It belongs to another user, probably root. Use your own user's Podman service instead:\nsystemctl --user enable --now podman.socket",
            )
        }
        None => problem(
            "The Podman service is not answering",
            "Skie talks to Podman through a socket that a system service provides. To turn it on:\nsystemctl --user enable --now podman.socket",
        ),
    }
}

fn advise_machine(machine: &Machine, machines: &[Machine]) -> Advice {
    let name = &machine.name;
    if machine.starting {
        return problem(
            format!("Machine {name} is starting"),
            "This can take a minute. If it does not get any further, press r to restart it.",
        );
    }
    if machine.running {
        return problem(
            format!("Machine {name} is running, but Podman in it does not answer"),
            "This can happen after the computer was asleep. Restarting the machine usually helps: press r.",
        );
    }
    machines.iter().find(|other| other.running).map_or_else(
        || {
            problem(
                format!("Machine {name} is stopped"),
                "Containers run inside it, so nothing works until it is started: press s.",
            )
        },
        |other| {
            problem(
                format!("The default machine, {name}, is stopped"),
                format!(
                    "{} is running, but Skie uses the default one. Press s to start {name}, or make {} the default on the Machines page (7).",
                    other.name, other.name
                ),
            )
        },
    )
}

fn endpoint_text(state: &EndpointState) -> String {
    match state {
        EndpointState::Answers(took) => format!("answers ({} ms)", took.as_millis()),
        EndpointState::Missing => "not there".to_owned(),
        EndpointState::NotListening => "there, but nothing listens on it".to_owned(),
        EndpointState::Denied => "no permission to open it".to_owned(),
        EndpointState::Silent => "accepts connections, but does not reply".to_owned(),
        EndpointState::Failed(error) => error.clone(),
    }
}

fn machine_text(machine: &Machine) -> String {
    let size = |bytes| format_size(i64::try_from(bytes).unwrap_or(i64::MAX));
    format!(
        "{}, {}, {}, {} memory, {} disk{}{}",
        state_label(machine),
        machine.vm_type,
        count(usize::try_from(machine.cpus).unwrap_or(usize::MAX), "CPU"),
        size(machine.memory),
        size(machine.disk_size),
        if machine.rootful { ", rootful" } else { "" },
        if machine.default { ", default" } else { "" },
    )
}

/// What the page knows besides the diagnosis.
#[derive(Debug, Clone, Copy)]
pub struct Situation<'a> {
    /// Where the connection stands.
    pub connection: &'a Connection,
    /// The engine's version; empty while it is not connected.
    pub engine: &'a str,
    /// How the connection changed since the start, with the time (unix seconds).
    pub history: &'a [(i64, String)],
    /// Whether the settings name the engine's socket.
    pub custom_socket: bool,
    /// The user's home folder.
    pub home: Option<&'a Path>,
    /// Unix seconds.
    pub now: i64,
}

/// Plain text for an issue. It leaves out what containers, images and the like are called, and
/// the home folder, which usually contains the user's name.
#[must_use]
pub fn report(found: &Diagnosis, about: &Situation<'_>) -> String {
    let mut lines = vec![
        format!(
            "skie-tui {} on {} {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
        format!("Connection: {}", about.connection.describe()),
        format!(
            "Podman program: {}",
            match (&found.podman, &found.version) {
                (Some(path), Some(Ok(version))) => format!("{version} at {}", path.display()),
                (Some(path), Some(Err(error))) => format!("{}: {error}", path.display()),
                (Some(path), None) => path.display().to_string(),
                (None, _) => "not found".to_owned(),
            }
        ),
    ];
    if !about.engine.is_empty() {
        lines.push(format!("Podman engine: {}", about.engine));
    }
    match &found.machines {
        None => {}
        Some(Err(error)) => lines.push(format!("Machines: {error}")),
        Some(Ok(machines)) if machines.is_empty() => lines.push("Machines: none".to_owned()),
        Some(Ok(machines)) => lines.extend(
            machines
                .iter()
                .map(|machine| format!("Machine {}: {}", machine.name, machine_text(machine))),
        ),
    }
    for Endpoint { path, state } in &found.endpoints {
        lines.push(format!(
            "Socket {}: {}",
            path.display(),
            endpoint_text(state)
        ));
    }
    lines.push(String::new());
    lines.push("Connection changes:".to_owned());
    for (at, change) in about.history {
        lines.push(format!("  {}: {change}", format_age(*at, about.now)));
    }
    for log in &found.logs {
        lines.push(String::new());
        lines.push(format!("End of {}:", log.path.display()));
        lines.extend(log.lines.iter().map(|line| format!("  {}", sanitize(line))));
    }
    let text = lines.join("\n");
    match about.home.map(Path::to_string_lossy) {
        Some(home) if home.len() > 1 => text.replace(home.as_ref(), "~"),
        _ => text,
    }
}

/// The page.
#[must_use]
pub fn page(found: Option<&Diagnosis>, about: &Situation<'_>) -> Lines {
    let mut lines = Lines::default();
    let Some(found) = found else {
        lines.push(Look::Dim, "Trying every step of the way to Podman…");
        return lines;
    };
    let advice = advise(about.connection, found, about.custom_socket);
    lines.push(
        if advice.fine { Look::Good } else { Look::Bad },
        advice.title,
    );
    lines.text(Look::Plain, &advice.text);
    lines.heading("Report");
    lines.text(Look::Dim, &report(found, about));
    lines
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use skie_podman::diagnostics::{Diagnosis, Endpoint, EndpointState, LogTail};
    use skie_podman::machine::Machine;

    use super::{Situation, advise, page, report};
    use crate::engine::Connection;

    fn machine(name: &str, default: bool, running: bool) -> Machine {
        Machine {
            name: name.to_owned(),
            default,
            running,
            ..Machine::default()
        }
    }

    fn found(machines: Option<Vec<Machine>>, state: EndpointState) -> Diagnosis {
        Diagnosis {
            podman: Some("/home/someone/bin/podman".into()),
            version: Some(Ok("5.0.0".to_owned())),
            machines: machines.map(Ok),
            endpoints: vec![Endpoint {
                path: "/run/podman.sock".into(),
                state,
            }],
            logs: vec![LogTail {
                path: "/home/someone/machine.log".into(),
                lines: vec!["\u{1b}[31mfailed\u{1b}[0m".to_owned()],
            }],
        }
    }

    fn title(connection: &Connection, diagnosis: &Diagnosis, custom: bool) -> String {
        advise(connection, diagnosis, custom).title
    }

    #[test]
    fn the_first_thing_wrong_is_the_one_named() {
        let connecting = Connection::Connecting;
        let missing = EndpointState::Missing;
        let running = found(Some(vec![machine("m", true, true)]), missing.clone());
        let named = title(&connecting, &running, false);
        assert!(named.contains("m is running, but"), "{named}");
        assert!(title(&connecting, &running, true).contains("from the settings"));

        let stopped = found(Some(vec![machine("m", true, false)]), missing.clone());
        assert_eq!(title(&connecting, &stopped, false), "Machine m is stopped");
        let other = found(
            Some(vec![machine("m", true, false), machine("o", false, true)]),
            missing.clone(),
        );
        assert!(
            advise(&connecting, &other, false)
                .text
                .contains("o is running")
        );
        assert!(
            title(&connecting, &found(Some(vec![]), missing), false).contains("no Podman machine")
        );
        let denied = found(None, EndpointState::Denied);
        assert!(title(&connecting, &denied, false).contains("may not open"));
    }

    #[test]
    fn a_working_engine_is_fine_unless_listing_failed() {
        let answers = found(None, EndpointState::Answers(Duration::from_millis(3)));
        assert!(advise(&Connection::Running, &answers, false).fine);
        let failed = Connection::Unreachable("HTTP 500".to_owned());
        assert!(!advise(&failed, &answers, false).fine);
    }

    #[test]
    fn the_report_hides_the_home_folder_and_escape_codes() {
        let diagnosis = found(None, EndpointState::Missing);
        let history = [(0, "Connected".to_owned())];
        let about = Situation {
            connection: &Connection::Running,
            engine: "5.6.0",
            history: &history,
            custom_socket: false,
            home: Some(Path::new("/home/someone")),
            now: 120,
        };
        let text = report(&diagnosis, &about);
        assert!(text.contains("5.0.0 at ~/bin/podman"), "{text}");
        assert!(text.contains("2 minutes ago: Connected"), "{text}");
        assert!(text.contains("  failed"), "{text}");
        assert!(
            !text.contains("someone") && !text.contains('\u{1b}'),
            "{text}"
        );
        assert!(page(None, &about).plain().contains("Trying every step"));
    }
}
