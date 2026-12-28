//! The Machines page: the VMs Podman runs in on macOS and Windows.
//!
//! Machines are managed with the `podman machine` command, not the API, so this page works
//! while the engine is down; that is exactly when it is needed.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::machine::{Machine, MachineResources};

use crate::engine::{Command, MachineCommand};
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, dispatch};

impl Row for Machine {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        [self.name.as_str(), self.vm_type.as_str()]
            .iter()
            .any(|field| field.to_lowercase().contains(needle))
    }
}

/// What a machine is doing, as one word.
#[must_use]
pub const fn state_label(machine: &Machine) -> &'static str {
    if machine.running {
        "Running"
    } else if machine.starting {
        "Starting"
    } else {
        "Stopped"
    }
}

/// The page's state: the list, and the last answer to a listing request.
#[derive(Debug, Default)]
pub struct MachinesState {
    list: ListState,
    /// `None` until the first answer.
    machines: Option<Result<Vec<Machine>, String>>,
}

impl MachinesState {
    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// The machines, the reason they could not be listed, or `None` while waiting.
    #[must_use]
    pub const fn machines(&self) -> Option<&Result<Vec<Machine>, String>> {
        self.machines.as_ref()
    }

    /// A listing arrived.
    pub fn apply(&mut self, result: Result<Vec<Machine>, String>) {
        self.machines = Some(result);
    }

    /// The command that lists the machines; sent whenever the page is shown.
    #[must_use]
    pub const fn on_show() -> Command {
        Command::Machine(MachineCommand::List)
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageKey {
        let Some(Ok(machines)) = &self.machines else {
            // Nothing to act on yet, but creating the first machine must stay possible.
            return match key.code {
                KeyCode::Char('n') => PageKey::Form(FormKind::Machine),
                KeyCode::Char('R') | KeyCode::F(5) => PageKey::Command(Self::on_show()),
                _ => PageKey::Ignored,
            };
        };
        match dispatch(
            &mut self.list,
            key,
            machines,
            |name, _| Command::Machine(MachineCommand::Remove { name }),
            None,
            own_key,
        ) {
            // Refreshing here means re-listing the machines, not the containers.
            PageKey::Command(Command::Refresh) => PageKey::Command(Self::on_show()),
            other => other,
        }
    }
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Machine]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::Machine),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Char('s') => act(list, all, true),
        KeyCode::Char('x') => act(list, all, false),
        KeyCode::Char('r') => list.selected(all).map_or(PageKey::Handled, restart),
        KeyCode::Char('e') => list.selected(all).map_or(PageKey::Handled, |machine| {
            if machine.running || machine.starting {
                PageKey::Refused(format!("Stop {} first (x), then change it", machine.name))
            } else {
                PageKey::Form(FormKind::MachineResources {
                    name: machine.name.clone(),
                    current: MachineResources {
                        cpus: machine.cpus,
                        memory_mib: machine.memory >> 20,
                        disk_gib: machine.disk_size >> 30,
                        rootful: machine.rootful,
                    },
                })
            }
        }),
        KeyCode::Char('u') => list.selected(all).map_or(PageKey::Handled, |machine| {
            PageKey::Command(Command::Machine(MachineCommand::MakeDefault {
                name: machine.name.clone(),
                rootful: machine.rootful,
            }))
        }),
        _ => PageKey::Ignored,
    }
}

/// Restarting stops everything in the machine, so it asks first.
fn restart(machine: &Machine) -> PageKey {
    let name = &machine.name;
    if !(machine.running || machine.starting) {
        return PageKey::Refused(format!("{name} is not running"));
    }
    PageKey::Confirm {
        question: format!("Restart machine {name}? Its containers stop"),
        commands: vec![Command::Machine(MachineCommand::Restart {
            name: name.clone(),
        })],
    }
}

/// Start (`start`) or stop the selected machine, if it is in a state where that makes sense.
fn act(list: &ListState, all: &[Machine], start: bool) -> PageKey {
    let Some(machine) = list.selected(all) else {
        return PageKey::Handled;
    };
    let name = machine.name.clone();
    if start && !machine.running && !machine.starting {
        PageKey::Command(Command::Machine(MachineCommand::Start { name }))
    } else if !start && machine.running {
        PageKey::Command(Command::Machine(MachineCommand::Stop { name }))
    } else {
        let state = if start {
            "already running"
        } else {
            "not running"
        };
        PageKey::Refused(format!("{name} is {state}"))
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::machine::Machine;

    use super::{MachinesState, state_label};
    use crate::engine::{Command, MachineCommand};
    use crate::forms::FormKind;
    use crate::list::{Mode, PageKey};

    fn machine(name: &str, running: bool, starting: bool) -> Machine {
        Machine {
            name: name.to_owned(),
            running,
            starting,
            vm_type: "wsl".to_owned(),
            ..Machine::default()
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn with(machines: Vec<Machine>) -> MachinesState {
        let mut state = MachinesState::default();
        state.apply(Ok(machines));
        state
    }

    fn command(machine: MachineCommand) -> PageKey {
        PageKey::Command(Command::Machine(machine))
    }

    #[test]
    fn states_are_named() {
        assert_eq!(
            state_label(&machine("a", true, false)),
            "Running",
            "running"
        );
        assert_eq!(
            state_label(&machine("a", false, true)),
            "Starting",
            "starting"
        );
        assert_eq!(
            state_label(&machine("a", false, false)),
            "Stopped",
            "stopped"
        );
    }

    #[test]
    fn start_applies_only_to_stopped_machines_and_stop_only_to_running_ones() {
        // Sorted: down, up, warming.
        let mut state = with(vec![
            machine("up", true, false),
            machine("down", false, false),
            machine("warming", false, true),
        ]);
        assert_eq!(
            state.handle_key(key(KeyCode::Char('s'))),
            command(MachineCommand::Start {
                name: "down".to_owned()
            }),
            "a stopped machine starts"
        );
        assert!(
            matches!(
                state.handle_key(key(KeyCode::Char('x'))),
                PageKey::Refused(_)
            ),
            "not running"
        );
        state.handle_key(key(KeyCode::Char('j')));
        assert!(
            matches!(
                state.handle_key(key(KeyCode::Char('s'))),
                PageKey::Refused(_)
            ),
            "already running"
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('x'))),
            command(MachineCommand::Stop {
                name: "up".to_owned()
            }),
            "a running machine stops"
        );
        state.handle_key(key(KeyCode::Char('j')));
        assert!(
            matches!(
                state.handle_key(key(KeyCode::Char('s'))),
                PageKey::Refused(_)
            ),
            "already starting"
        );
        assert!(
            matches!(
                state.handle_key(key(KeyCode::Char('x'))),
                PageKey::Refused(_)
            ),
            "not running yet"
        );
    }

    #[test]
    fn removing_asks_first() {
        let mut state = with(vec![machine("dev", false, false)]);
        state.handle_key(key(KeyCode::Char('d')));
        assert!(
            matches!(state.list().mode(), Mode::ConfirmRemove { name, .. } if name == "dev"),
            "asks about the machine"
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('y'))),
            command(MachineCommand::Remove {
                name: "dev".to_owned()
            }),
            "y removes"
        );
    }

    #[test]
    fn refresh_relists_machines_instead_of_refreshing_containers() {
        let mut state = with(vec![machine("dev", false, false)]);
        assert_eq!(
            state.handle_key(key(KeyCode::Char('R'))),
            PageKey::Command(MachinesState::on_show()),
            "R"
        );
    }

    #[test]
    fn a_new_machine_can_be_created_even_before_any_listing_arrived_or_when_it_failed() {
        for mut state in [MachinesState::default(), {
            let mut failed = MachinesState::default();
            failed.apply(Err("no podman".to_owned()));
            failed
        }] {
            assert_eq!(
                state.handle_key(key(KeyCode::Char('n'))),
                PageKey::Form(FormKind::Machine),
                "n opens the form"
            );
            assert_eq!(
                state.handle_key(key(KeyCode::Char('R'))),
                PageKey::Command(MachinesState::on_show()),
                "R lists again"
            );
            assert_eq!(
                state.handle_key(key(KeyCode::Char('s'))),
                PageKey::Ignored,
                "nothing to start"
            );
        }
    }

    #[test]
    fn empty_lists_are_safe() {
        let mut state = with(Vec::new());
        for code in ['s', 'x', 'd'] {
            assert_eq!(
                state.handle_key(key(KeyCode::Char(code))),
                PageKey::Handled,
                "{code}"
            );
        }
        assert_eq!(
            *state.list().mode(),
            Mode::Browsing,
            "no prompt without a machine"
        );
    }
}
