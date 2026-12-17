//! The quadlet side of the engine bridge: runs `skie-quadlet` operations off the UI thread.
//!
//! Quadlets are systemd units. On Linux they live on this computer; on macOS and Windows the
//! Podman client is remote and has no `quadlet` command, so the same scripts run inside the
//! running Podman machine over `podman machine ssh`. Like the machines, this never needs the
//! Podman API, so it works while the engine is down as long as a machine is up.

use skie_podman::machine;
use skie_quadlet::manager::UnitAction;
use skie_quadlet::model::{Quadlet, validate_name};
use skie_quadlet::{Backend, Quadlets, Shell, SystemShell};

use crate::engine::{Msg, Resource};

/// Journal lines fetched for the logs view.
const LOG_TAIL: u32 = 500;

/// Why there is nowhere to run quadlets.
const NO_PLACE: &str = "Quadlets are systemd units, which live inside the Podman machine: start \
one on the Machines page (7), then press R.";

/// Which text to fetch for a quadlet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuadletView {
    /// The quadlet file itself.
    Definition,
    /// The systemd unit Podman generates from it, or why it generates none.
    Generated,
    /// `systemctl status` of the unit.
    Status,
    /// The unit's recent journal.
    Logs,
}

impl QuadletView {
    /// The viewer's tab label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Definition => "Definition",
            Self::Generated => "Generated unit",
            Self::Status => "Status",
            Self::Logs => "Logs",
        }
    }
}

/// The installed quadlets and where they were found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuadletList {
    /// Every quadlet, sorted by file name.
    pub quadlets: Vec<Quadlet>,
    /// A phrase for where they live: `this computer` or `machine podman-machine-default`.
    pub place: String,
}

/// A request about quadlets. Each runs on its own thread, since a script can take seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuadletCommand {
    /// List the quadlets; answered with [`Msg::Quadlets`].
    List,
    /// Start, stop or restart a quadlet's unit, then list again.
    Unit {
        /// What to do.
        action: UnitAction,
        /// The quadlet's file name, for the notice.
        name: String,
        /// The systemd unit to act on.
        unit: String,
    },
    /// Stop a quadlet, delete its file and list again.
    Remove {
        /// The quadlet's file name.
        name: String,
    },
    /// Create a quadlet from the starter template for its kind, then list again.
    Create {
        /// The new file name, such as `web.container`.
        name: String,
    },
    /// Replace a quadlet's text, then list again.
    Save {
        /// The quadlet's file name.
        name: String,
        /// The whole new file.
        content: String,
    },
    /// Read a quadlet's file so the UI can edit it; answered with [`Msg::QuadletSource`].
    Read {
        /// The quadlet's file name.
        name: String,
    },
    /// Fetch some text about a quadlet; answered with [`Msg::Inspect`] under `key`.
    Text {
        /// Identifies the answer; the viewer and the reply share it.
        key: String,
        /// The quadlet's file name.
        name: String,
        /// The systemd unit of the quadlet.
        unit: String,
        /// Which text.
        view: QuadletView,
    },
}

/// The systemd unit a quadlet file generates. Podman names it after the file, and appends the
/// kind for everything but containers and kube files.
#[must_use]
pub fn unit_name(file: &str) -> String {
    let (base, ext) = file.rsplit_once('.').unwrap_or((file, ""));
    match ext {
        "container" | "kube" => format!("{base}.service"),
        other => format!("{base}-{other}.service"),
    }
}

/// The unit of an installed quadlet: what Podman reported, else what the naming rule gives.
#[must_use]
pub fn unit_of(quadlet: &Quadlet) -> String {
    if quadlet.unit_name.is_empty() {
        unit_name(&quadlet.name)
    } else {
        quadlet.unit_name.clone()
    }
}

/// Where quadlets can run right now: the default running machine, or this computer on Linux.
fn backend() -> Result<Backend, String> {
    let machines = machine::list_machines().unwrap_or_default();
    let running = machines
        .iter()
        .filter(|candidate| candidate.running)
        .find(|candidate| candidate.default)
        .or_else(|| machines.iter().find(|candidate| candidate.running));
    Backend::detect(running.map(|found| found.name.as_str())).ok_or_else(|| NO_PLACE.to_owned())
}

/// Do one command against the real system and report it. `send` returns `false` once the UI is
/// gone.
pub fn run(command: QuadletCommand, send: &dyn Fn(Msg) -> bool) {
    match backend() {
        Ok(place) => {
            let label = place.label();
            handle(
                &Quadlets::new(SystemShell::new(place)),
                &label,
                command,
                send,
            );
        }
        Err(error) => drop(report_failure(command, error, send)),
    }
}

/// Tell the UI that `command` could not even start.
fn report_failure(command: QuadletCommand, error: String, send: &dyn Fn(Msg) -> bool) -> bool {
    match command {
        QuadletCommand::List => send(Msg::Quadlets(Err(error))),
        QuadletCommand::Text { key, .. } => send(Msg::Inspect {
            resource: Resource::Kube,
            id: key,
            result: Err(error),
        }),
        QuadletCommand::Read { .. }
        | QuadletCommand::Unit { .. }
        | QuadletCommand::Remove { .. }
        | QuadletCommand::Create { .. }
        | QuadletCommand::Save { .. } => send(Msg::Done(Err(error))),
    }
}

/// Run `command` through `quadlets` and report. `place` names where they live.
pub fn handle<S: Shell>(
    quadlets: &Quadlets<S>,
    place: &str,
    command: QuadletCommand,
    send: &dyn Fn(Msg) -> bool,
) {
    let changed = match command {
        QuadletCommand::List => {
            list_and_report(quadlets, place, send);
            return;
        }
        QuadletCommand::Unit { action, name, unit } => {
            let verb = match action {
                UnitAction::Start => ("Started", "start"),
                UnitAction::Stop => ("Stopped", "stop"),
                UnitAction::Restart => ("Restarted", "restart"),
            };
            outcome(
                send,
                quadlets.act(&unit, action),
                &format!("{} {name}", verb.0),
                &format!("{} {name}", verb.1),
            )
        }
        QuadletCommand::Remove { name } => {
            let unit = quadlets
                .list()
                .ok()
                .and_then(|all| all.iter().find(|found| found.name == name).map(unit_of));
            outcome(
                send,
                quadlets.remove(&name, &unit.unwrap_or_else(|| unit_name(&name))),
                &format!("Removed {name}"),
                &format!("remove {name}"),
            )
        }
        QuadletCommand::Create { name } => {
            let result = validate_name(&name).and_then(|kind| {
                let base = name
                    .rsplit_once('.')
                    .map_or(name.as_str(), |(base, _)| base);
                quadlets.save(&name, &kind.template(base), true)
            });
            outcome(
                send,
                result,
                &format!("Created {name}; press e to edit it"),
                &format!("create {name}"),
            )
        }
        QuadletCommand::Save { name, content } => outcome(
            send,
            quadlets.save(&name, &content, false),
            &format!("Saved {name}"),
            &format!("save {name}"),
        ),
        QuadletCommand::Read { name } => {
            let result = quadlets.read(&name).map_err(|error| error.to_string());
            send(Msg::QuadletSource { name, result });
            return;
        }
        QuadletCommand::Text {
            key,
            name,
            unit,
            view,
        } => {
            let result = text(quadlets, &name, &unit, view).map_err(|error| error.to_string());
            send(Msg::Inspect {
                resource: Resource::Kube,
                id: key,
                result,
            });
            return;
        }
    };
    if changed {
        list_and_report(quadlets, place, send);
    }
}

/// Report one change as a notice. `true` when it succeeded and the list should be refreshed.
fn outcome(
    send: &dyn Fn(Msg) -> bool,
    result: skie_quadlet::Result<()>,
    done: &str,
    failed: &str,
) -> bool {
    match result {
        Ok(()) => {
            send(Msg::Done(Ok(done.to_owned())));
            true
        }
        Err(error) => {
            send(Msg::Done(Err(format!("Could not {failed}: {error}"))));
            false
        }
    }
}

fn list_and_report<S: Shell>(quadlets: &Quadlets<S>, place: &str, send: &dyn Fn(Msg) -> bool) {
    let result = quadlets
        .list()
        .map(|found| QuadletList {
            quadlets: found,
            place: place.to_owned(),
        })
        .map_err(|error| error.to_string());
    send(Msg::Quadlets(result));
}

fn text<S: Shell>(
    quadlets: &Quadlets<S>,
    name: &str,
    unit: &str,
    view: QuadletView,
) -> skie_quadlet::Result<String> {
    match view {
        QuadletView::Definition => quadlets.read(name),
        QuadletView::Generated => quadlets.generated_unit(unit),
        QuadletView::Status => quadlets.status(unit),
        QuadletView::Logs => quadlets.logs(unit, LOG_TAIL),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use skie_quadlet::shell::Output;
    use skie_quadlet::{Quadlets, Shell};

    use super::{QuadletCommand, QuadletView, handle, unit_name};
    use crate::engine::{Msg, Resource};
    use skie_quadlet::manager::UnitAction;

    /// Answers `podman quadlet list` with one quadlet and records every other script.
    #[derive(Default)]
    struct Fake {
        scripts: Mutex<Vec<(String, Option<String>)>>,
        fail: bool,
    }

    impl Shell for Fake {
        fn sh(&self, script: &str, stdin: Option<&str>) -> skie_quadlet::Result<Output> {
            if let Ok(mut scripts) = self.scripts.lock() {
                scripts.push((script.to_owned(), stdin.map(str::to_owned)));
            }
            let stdout = if script.starts_with("podman quadlet list") {
                r#"[{"Name":"web.container","UnitName":"web.service","Path":"/p/web.container","Status":"active/running"}]"#
            } else if script.starts_with("cat ") {
                "[Container]\nImage=nginx\n"
            } else {
                ""
            };
            Ok(Output {
                ok: !self.fail || script.starts_with("podman quadlet list"),
                stdout: stdout.to_owned(),
                stderr: if self.fail && !script.starts_with("podman quadlet list") {
                    "boom".to_owned()
                } else {
                    String::new()
                },
            })
        }
    }

    fn run(fake: &Fake, command: QuadletCommand) -> Vec<Msg> {
        let sent = Mutex::new(Vec::new());
        handle(&Quadlets::new(fake), "this computer", command, &|msg| {
            if let Ok(mut sent) = sent.lock() {
                sent.push(msg);
            }
            true
        });
        sent.into_inner().unwrap_or_default()
    }

    impl Shell for &Fake {
        fn sh(&self, script: &str, stdin: Option<&str>) -> skie_quadlet::Result<Output> {
            Fake::sh(self, script, stdin)
        }
    }

    fn saw(fake: &Fake, needle: &str) -> bool {
        fake.scripts
            .lock()
            .is_ok_and(|scripts| scripts.iter().any(|(script, _)| script.contains(needle)))
    }

    #[test]
    fn units_are_named_the_way_podman_names_them() {
        assert_eq!(unit_name("web.container"), "web.service");
        assert_eq!(unit_name("app.kube"), "app.service");
        assert_eq!(unit_name("data.volume"), "data-volume.service");
        assert_eq!(unit_name("lan.network"), "lan-network.service");
    }

    #[test]
    fn listing_reports_the_quadlets_and_where_they_are() {
        let msgs = run(&Fake::default(), QuadletCommand::List);
        let [Msg::Quadlets(Ok(list))] = msgs.as_slice() else {
            panic!("one listing expected, got {msgs:?}");
        };
        assert_eq!(list.place, "this computer", "the place is carried along");
        assert_eq!(list.quadlets.len(), 1, "one quadlet");
    }

    #[test]
    fn starting_a_unit_reports_it_and_lists_again() {
        let fake = Fake::default();
        let msgs = run(
            &fake,
            QuadletCommand::Unit {
                action: UnitAction::Start,
                name: "web.container".to_owned(),
                unit: "web.service".to_owned(),
            },
        );
        assert!(saw(&fake, "systemctl --user start 'web.service'"), "start");
        assert!(
            matches!(msgs.first(), Some(Msg::Done(Ok(text))) if text == "Started web.container"),
            "{msgs:?}"
        );
        assert!(
            matches!(msgs.get(1), Some(Msg::Quadlets(Ok(_)))),
            "{msgs:?}"
        );
    }

    #[test]
    fn a_failing_action_is_an_error_notice_and_does_not_relist() {
        let fake = Fake {
            fail: true,
            ..Fake::default()
        };
        let msgs = run(
            &fake,
            QuadletCommand::Unit {
                action: UnitAction::Stop,
                name: "web.container".to_owned(),
                unit: "web.service".to_owned(),
            },
        );
        assert_eq!(msgs.len(), 1, "no listing after a failure: {msgs:?}");
        assert!(
            matches!(msgs.first(), Some(Msg::Done(Err(text))) if text.contains("boom") && text.starts_with("Could not stop web.container")),
            "{msgs:?}"
        );
    }

    #[test]
    fn removing_stops_the_unit_it_found_and_deletes_the_file() {
        let fake = Fake::default();
        run(
            &fake,
            QuadletCommand::Remove {
                name: "web.container".to_owned(),
            },
        );
        assert!(saw(&fake, "systemctl --user stop 'web.service'"), "stops");
        assert!(saw(&fake, "rm -f"), "deletes the file");
    }

    #[test]
    fn creating_writes_the_starter_template_and_refuses_bad_names() {
        let fake = Fake::default();
        let msgs = run(
            &fake,
            QuadletCommand::Create {
                name: "db.container".to_owned(),
            },
        );
        let wrote = fake.scripts.lock().is_ok_and(|scripts| {
            scripts.iter().any(|(script, stdin)| {
                script.contains("cat >")
                    && stdin
                        .as_deref()
                        .is_some_and(|text| text.contains("[Container]"))
            })
        });
        assert!(wrote, "the container template is written");
        assert!(matches!(msgs.first(), Some(Msg::Done(Ok(_)))), "{msgs:?}");

        let bad = run(
            &Fake::default(),
            QuadletCommand::Create {
                name: "db.txt".to_owned(),
            },
        );
        assert!(
            matches!(bad.as_slice(), [Msg::Done(Err(text))] if text.contains("extension")),
            "{bad:?}"
        );
    }

    #[test]
    fn reading_hands_the_file_back_for_editing() {
        let msgs = run(
            &Fake::default(),
            QuadletCommand::Read {
                name: "web.container".to_owned(),
            },
        );
        assert!(
            matches!(msgs.as_slice(), [Msg::QuadletSource { name, result: Ok(text) }] if name == "web.container" && text.contains("nginx")),
            "{msgs:?}"
        );
    }

    #[test]
    fn text_answers_the_viewer_that_asked() {
        let msgs = run(
            &Fake::default(),
            QuadletCommand::Text {
                key: "quadlet-definition:web.container".to_owned(),
                name: "web.container".to_owned(),
                unit: "web.service".to_owned(),
                view: QuadletView::Definition,
            },
        );
        assert!(
            matches!(msgs.as_slice(), [Msg::Inspect { resource: Resource::Kube, id, result: Ok(text) }] if id == "quadlet-definition:web.container" && text.contains("Image=nginx")),
            "{msgs:?}"
        );
    }
}
