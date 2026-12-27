//! The Containers page: the shared list behaviour plus container actions and the detail view.
//!
//! Everything here is pure: it maps key presses and a container list to [`Command`]s, so it is
//! tested without a terminal or an engine.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::models::{Container, ContainerState, Network, PortMapping};
use skie_podman::{Prune, SshConnection};

use crate::detail::Tab;
use crate::engine::{Command, ContainerAction, Resource};
use crate::forms::FormKind;
use crate::list::{ListState, Mode, PageKey as KeyResult, Row, SortKey, dispatch, each};
use crate::load::Load;
use crate::local::{Console, Local};
use crate::ops::{ContainerOp, Op};
use crate::picker::{Choice, Item, Picker};

impl Row for Container {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.id)
    }

    fn label(&self) -> String {
        self.name().to_owned()
    }

    fn matches(&self, needle: &str) -> bool {
        [self.name(), &self.image, &self.state, self.short_id()]
            .iter()
            .any(|field| field.to_lowercase().contains(needle))
    }

    fn sort_columns() -> &'static [&'static str] {
        &["name", "image", "state", "newest"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        match column {
            1 => SortKey::Text(self.image.to_lowercase()),
            // Running first.
            2 => SortKey::Text(format!("{}{}", u8::from(!self.is_running()), self.state)),
            3 => SortKey::Number(self.created_unix().unwrap_or(0).saturating_neg()),
            _ => SortKey::Text(self.name().to_lowercase()),
        }
    }
}

/// Selection, filter and prompt state for the container list.
#[derive(Debug, Default)]
pub struct ContainersView {
    list: ListState,
    engine: Option<SshConnection>,
}

impl ContainersView {
    /// The current prompt state.
    #[must_use]
    pub const fn mode(&self) -> &Mode {
        self.list.mode()
    }

    /// The filter text, empty when none is set.
    #[must_use]
    pub fn filter(&self) -> &str {
        self.list.filter()
    }

    /// The containers matching the filter, sorted by name.
    #[must_use]
    pub fn visible<'a>(&self, all: &'a [Container]) -> Vec<&'a Container> {
        self.list.visible(all)
    }

    /// The row to highlight in `rows`, if there are any.
    #[must_use]
    pub fn selected_index(&self, rows: &[&Container]) -> Option<usize> {
        self.list.selected_index(rows)
    }

    /// The container under the cursor.
    #[must_use]
    pub fn selected<'a>(&self, all: &'a [Container]) -> Option<&'a Container> {
        self.list.selected(all)
    }

    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// The SSH engine the containers are on, or `None` for a local one.
    pub fn set_engine(&mut self, engine: Option<SshConnection>) {
        self.engine = engine;
    }

    /// Handle one key press against the current container list; `networks` are the ones a
    /// container can be connected to.
    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        all: &[Container],
        networks: &[Network],
    ) -> KeyResult {
        let remove = |id, name| Command::Container {
            action: ContainerAction::Remove,
            id,
            name,
        };
        if key.code == KeyCode::Char('N') && *self.list.mode() == Mode::Browsing {
            return self
                .selected(all)
                .map_or(KeyResult::Handled, |container| connect(container, networks));
        }
        if key.code == KeyCode::Char('b') && *self.list.mode() == Mode::Browsing {
            return self.selected(all).map_or(KeyResult::Handled, |container| {
                browse(container, self.engine.as_ref())
            });
        }
        dispatch(
            &mut self.list,
            key,
            all,
            remove,
            Some(Command::Op(Op::Prune(Prune::Containers))),
            own_key,
        )
    }
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Container]) -> KeyResult {
    match key.code {
        KeyCode::Char('n') => {
            return KeyResult::Form(FormKind::Run {
                image: String::new(),
            });
        }
        KeyCode::Char('d') => {
            list.ask_remove(all);
            return KeyResult::Handled;
        }
        KeyCode::Char('P') => {
            list.ask_prune();
            return KeyResult::Handled;
        }
        KeyCode::Char('s') => return act(list, all, ContainerAction::Start),
        KeyCode::Char('x') => return act(list, all, ContainerAction::Stop),
        KeyCode::Char('r') => return act(list, all, ContainerAction::Restart),
        KeyCode::Char('z') => return pause(list, all),
        KeyCode::Char('K') => return kill(list, all),
        KeyCode::Char('a') => {
            let containers = list
                .targets(all)
                .into_iter()
                .map(|container| container.name().to_owned())
                .collect();
            return KeyResult::Form(FormKind::Pod { containers });
        }
        _ => {}
    }
    let Some(container) = list.selected(all) else {
        return if ACTIONS.contains(&key.code) {
            KeyResult::Handled
        } else {
            KeyResult::Ignored
        };
    };
    let id = container.id.clone();
    let name = container.name().to_owned();
    match key.code {
        KeyCode::Enter | KeyCode::Char('o') => open(container, Tab::Logs),
        KeyCode::Char('v') => open(container, Tab::Summary),
        KeyCode::Char('u') if container.is_running() => open(container, Tab::Processes),
        KeyCode::Char('y') => open(container, Tab::Kube),
        KeyCode::Char('i') => open(container, Tab::Inspect),
        KeyCode::Char('t' | 'T') if container.is_running() => {
            let what = if key.code == KeyCode::Char('t') {
                Console::Shell
            } else {
                Console::Main
            };
            KeyResult::Command(Command::Local(Local::Terminal { what, id, name }))
        }
        KeyCode::Char('H') if container.is_running() => {
            KeyResult::Command(op(container, ContainerOp::CheckHealth))
        }
        KeyCode::Char('t' | 'T' | 'u' | 'H') => {
            KeyResult::Refused(format!("{name} is not running"))
        }
        KeyCode::Char('e') => KeyResult::Form(FormKind::Rename { id, name }),
        KeyCode::Char('c') => KeyResult::Form(FormKind::Commit { id, name }),
        KeyCode::Char('E') => KeyResult::Form(FormKind::Export { id, name }),
        KeyCode::Char('L') => KeyResult::Command(Command::Load(Load::Limits { id, name })),
        KeyCode::Char('f') => KeyResult::Form(FormKind::CopyOut { id, name }),
        KeyCode::Char('F') => KeyResult::Form(FormKind::CopyIn { id, name }),
        KeyCode::Char('D') => disconnect(container),
        _ => KeyResult::Ignored,
    }
}

/// The keys above that need a container under the cursor.
const ACTIONS: [KeyCode; 18] = [
    KeyCode::Enter,
    KeyCode::Char('o'),
    KeyCode::Char('v'),
    KeyCode::Char('u'),
    KeyCode::Char('y'),
    KeyCode::Char('i'),
    KeyCode::Char('t'),
    KeyCode::Char('T'),
    KeyCode::Char('b'),
    KeyCode::Char('H'),
    KeyCode::Char('e'),
    KeyCode::Char('c'),
    KeyCode::Char('E'),
    KeyCode::Char('L'),
    KeyCode::Char('f'),
    KeyCode::Char('F'),
    KeyCode::Char('D'),
    KeyCode::Char('N'),
];

/// Open a container's detail view on `tab`.
fn open(container: &Container, tab: Tab) -> KeyResult {
    KeyResult::Open {
        resource: Resource::Container,
        id: container.id.clone(),
        name: container.name().to_owned(),
        tab,
    }
}

fn op(container: &Container, op: ContainerOp) -> Command {
    Command::Op(Op::Container {
        op,
        id: container.id.clone(),
        name: container.name().to_owned(),
    })
}

/// Start, stop or restart, if it makes sense for the container's state.
fn act(list: &ListState, all: &[Container], action: ContainerAction) -> KeyResult {
    let (applies, refusal): (fn(ContainerState) -> bool, _) = match action {
        ContainerAction::Start => (
            |state| !matches!(state, ContainerState::Running | ContainerState::Paused),
            "is already running",
        ),
        ContainerAction::Stop => (
            |state| matches!(state, ContainerState::Running | ContainerState::Paused),
            "is not running",
        ),
        ContainerAction::Restart | ContainerAction::Remove => (|_| true, ""),
    };
    each(
        list,
        all,
        |container| applies(container.container_state()),
        refusal,
        |container| Command::Container {
            action,
            id: container.id.clone(),
            name: container.name().to_owned(),
        },
    )
}

/// Pause what is running and resume what is paused.
fn pause(list: &ListState, all: &[Container]) -> KeyResult {
    each(
        list,
        all,
        |container| container.is_running() || container.is_paused(),
        "is not running",
        |container| {
            op(
                container,
                if container.is_paused() {
                    ContainerOp::Resume
                } else {
                    ContainerOp::Pause
                },
            )
        },
    )
}

fn kill(list: &ListState, all: &[Container]) -> KeyResult {
    let killing = each(
        list,
        all,
        |container| container.is_running() || container.is_paused(),
        "is not running",
        |container| op(container, ContainerOp::Kill),
    );
    let commands = match killing {
        KeyResult::Command(command) => vec![command],
        KeyResult::Commands(commands) => commands,
        other => return other,
    };
    let question = match (commands.len(), commands.first()) {
        (1, Some(Command::Op(Op::Container { name, .. }))) => {
            format!("Kill {name}? It gets no chance to save anything")
        }
        (count, _) => format!("Kill {count} containers? They get no chance to save anything"),
    };
    KeyResult::Confirm { question, commands }
}

/// Offer the networks a container is not in yet.
fn connect(container: &Container, networks: &[Network]) -> KeyResult {
    let name = container.name();
    let mut names: Vec<&str> = networks
        .iter()
        .map(|network| network.name.as_str())
        .filter(|network| !container.networks.iter().any(|joined| joined == network))
        .collect();
    names.sort_unstable();
    if names.is_empty() {
        return KeyResult::Refused(format!("There is no other network to connect {name} to"));
    }
    let items = names
        .into_iter()
        .map(|network| {
            let connect = op(container, ContainerOp::Connect(network.to_owned()));
            Item::new(network, "", Choice::Run(connect))
        })
        .collect();
    KeyResult::Pick(Picker::new(format!("Connect {name} to"), items))
}

/// Offer the networks a container can leave.
fn disconnect(container: &Container) -> KeyResult {
    let name = container.name();
    let leave = |network: &String| op(container, ContainerOp::Disconnect(network.clone()));
    match container.networks.as_slice() {
        [] => KeyResult::Refused(format!("{name} is in no network")),
        [network] => KeyResult::Confirm {
            question: format!("Disconnect {name} from {network}, its only network?"),
            commands: vec![leave(network)],
        },
        networks => KeyResult::Pick(Picker::new(
            format!("Disconnect {name} from"),
            networks
                .iter()
                .map(|network| Item::new(network.clone(), "", Choice::Run(leave(network))))
                .collect(),
        )),
    }
}

/// Open a published port in the browser, asking which when there are several.
fn browse(container: &Container, engine: Option<&SshConnection>) -> KeyResult {
    let name = container.name();
    let mut urls: Vec<String> = container
        .ports
        .iter()
        .filter_map(|port| port.url_on(engine))
        .collect();
    urls.sort();
    urls.dedup();
    let open = |url: &String| Command::Local(Local::OpenUrl(url.clone()));
    match urls.as_slice() {
        [] => KeyResult::Refused(format!("{name} publishes no port that can be opened here")),
        _ if !container.is_running() => KeyResult::Refused(format!("{name} is not running")),
        [url] => KeyResult::Command(open(url)),
        urls => KeyResult::Pick(Picker::new(
            format!("Open a port of {name}"),
            urls.iter()
                .map(|url| Item::new(url.clone(), "", Choice::Run(open(url))))
                .collect(),
        )),
    }
}

/// Publishes in the compact form people expect: `8080->80/tcp`, `127.0.0.1:53->53/udp`.
#[must_use]
pub fn format_ports(ports: &[PortMapping]) -> String {
    ports
        .iter()
        .map(|port| {
            let host = if port.host_ip.is_empty() || port.host_ip == "0.0.0.0" {
                String::new()
            } else {
                format!("{}:", port.host_ip)
            };
            let span = |start: u16| {
                if port.range > 1 {
                    format!(
                        "{start}-{}",
                        start.saturating_add(port.range.saturating_sub(1))
                    )
                } else {
                    start.to_string()
                }
            };
            format!(
                "{host}{}->{}/{}",
                span(port.host_port),
                span(port.container_port),
                port.protocol
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::models::{Container, Network, PortMapping};

    use super::{ContainersView, KeyResult, format_ports};
    use crate::detail::Tab;
    use crate::engine::{Command, ContainerAction, Resource};
    use crate::forms::FormKind;
    use crate::list::Mode;
    use crate::local::{Console, Local};

    fn container(id: &str, name: &str, state: &str) -> Container {
        Container {
            id: id.to_owned(),
            names: vec![name.to_owned()],
            image: format!("registry/{name}:latest"),
            state: state.to_owned(),
            ..Container::default()
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn sample() -> Vec<Container> {
        vec![
            container("c3", "zeta", "exited"),
            container("c1", "alpha", "running"),
            container("c2", "Mid", "created"),
        ]
    }

    fn names(view: &ContainersView, all: &[Container]) -> Vec<String> {
        view.visible(all)
            .iter()
            .map(|row| row.name().to_owned())
            .collect()
    }

    #[test]
    fn t_opens_a_shell_and_shift_t_attaches_to_the_main_process() {
        let all = sample();
        let mut view = ContainersView::default();
        for (pressed, what) in [('t', Console::Shell), ('T', Console::Main)] {
            assert_eq!(
                view.handle_key(key(KeyCode::Char(pressed)), &all, &[]),
                KeyResult::Command(Command::Local(Local::Terminal {
                    what,
                    id: "c1".to_owned(),
                    name: "alpha".to_owned(),
                })),
                "{pressed}"
            );
        }
        view.handle_key(key(KeyCode::Char('j')), &all, &[]);
        assert_eq!(
            view.handle_key(key(KeyCode::Char('T')), &all, &[]),
            KeyResult::Refused("Mid is not running".to_owned()),
            "nothing to attach to"
        );
    }

    #[test]
    fn rows_are_sorted_by_name_ignoring_case() {
        let view = ContainersView::default();
        assert_eq!(
            names(&view, &sample()),
            ["alpha", "Mid", "zeta"],
            "sorted order"
        );
    }

    #[test]
    fn selection_moves_and_clamps_at_both_ends() {
        let all = sample();
        let mut view = ContainersView::default();
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("alpha"),
            "starts on top"
        );
        view.handle_key(key(KeyCode::Char('j')), &all, &[]);
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("Mid"),
            "j moves down"
        );
        view.handle_key(key(KeyCode::Down), &all, &[]);
        view.handle_key(key(KeyCode::Down), &all, &[]);
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("zeta"),
            "clamps at the end"
        );
        view.handle_key(key(KeyCode::Char('g')), &all, &[]);
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("alpha"),
            "g jumps to top"
        );
        view.handle_key(key(KeyCode::Char('k')), &all, &[]);
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("alpha"),
            "clamps at the top"
        );
        view.handle_key(key(KeyCode::Char('G')), &all, &[]);
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("zeta"),
            "G jumps to bottom"
        );
    }

    #[test]
    fn selection_follows_the_container_when_rows_reorder() {
        let mut all = sample();
        let mut view = ContainersView::default();
        view.handle_key(key(KeyCode::Char('j')), &all, &[]);
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("Mid"),
            "precondition"
        );
        all.push(container("c0", "aaa", "running"));
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("Mid"),
            "still on Mid"
        );
    }

    #[test]
    fn selection_lands_nearby_when_the_container_disappears() {
        let mut all = sample();
        let mut view = ContainersView::default();
        view.handle_key(key(KeyCode::End), &all, &[]);
        all.retain(|row| row.id != "c3");
        assert_eq!(
            view.selected(&all).map(Container::name),
            Some("Mid"),
            "clamped to the last row"
        );
        all.clear();
        assert!(view.selected(&all).is_none(), "nothing to select");
    }

    #[test]
    fn filter_narrows_rows_and_esc_clears_it() {
        let all = sample();
        let mut view = ContainersView::default();
        view.handle_key(key(KeyCode::Char('/')), &all, &[]);
        assert_eq!(*view.mode(), Mode::Filtering, "slash starts filtering");
        for typed in "ZE".chars() {
            view.handle_key(key(KeyCode::Char(typed)), &all, &[]);
        }
        assert_eq!(names(&view, &all), ["zeta"], "case-insensitive match");
        view.handle_key(key(KeyCode::Backspace), &all, &[]);
        assert_eq!(names(&view, &all), ["zeta"], "z still matches only zeta");
        view.handle_key(key(KeyCode::Enter), &all, &[]);
        assert_eq!(*view.mode(), Mode::Browsing, "enter keeps the filter");
        assert_eq!(view.filter(), "Z", "filter kept");
        assert_eq!(
            view.handle_key(key(KeyCode::Esc), &all, &[]),
            KeyResult::Handled,
            "esc clears"
        );
        assert_eq!(view.filter(), "", "filter cleared");
        assert_eq!(
            view.handle_key(key(KeyCode::Esc), &all, &[]),
            KeyResult::Ignored,
            "esc with no filter is left to the caller"
        );
    }

    #[test]
    fn typing_in_the_filter_never_triggers_actions() {
        let all = sample();
        let mut view = ContainersView::default();
        view.handle_key(key(KeyCode::Char('/')), &all, &[]);
        let result = view.handle_key(key(KeyCode::Char('d')), &all, &[]);
        assert_eq!(result, KeyResult::Handled, "d is text here");
        assert_eq!(view.filter(), "d", "d was typed");
        assert_eq!(*view.mode(), Mode::Filtering, "no prompt opened");
    }

    #[test]
    fn actions_only_apply_to_sensible_states() {
        let all = sample();
        let mut view = ContainersView::default();
        // "alpha" is running: start makes no sense, stop does.
        assert!(
            matches!(
                view.handle_key(key(KeyCode::Char('s')), &all, &[]),
                KeyResult::Refused(_)
            ),
            "no start"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Char('x')), &all, &[]),
            KeyResult::Command(Command::Container {
                action: ContainerAction::Stop,
                id: "c1".to_owned(),
                name: "alpha".to_owned(),
            }),
            "stop a running container"
        );
        // "zeta" is exited: stop makes no sense, start does.
        view.handle_key(key(KeyCode::End), &all, &[]);
        assert!(
            matches!(
                view.handle_key(key(KeyCode::Char('x')), &all, &[]),
                KeyResult::Refused(_)
            ),
            "no stop"
        );
        assert!(
            matches!(
                view.handle_key(key(KeyCode::Char('s')), &all, &[]),
                KeyResult::Command(Command::Container {
                    action: ContainerAction::Start,
                    ..
                })
            ),
            "start an exited container"
        );
    }

    #[test]
    fn removing_needs_a_confirming_y() {
        let all = sample();
        let mut view = ContainersView::default();
        assert_eq!(
            view.handle_key(key(KeyCode::Char('d')), &all, &[]),
            KeyResult::Handled,
            "prompt"
        );
        assert!(
            matches!(view.mode(), Mode::ConfirmRemove { id, .. } if id == "c1"),
            "asks first"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Char('n')), &all, &[]),
            KeyResult::Handled,
            "cancel"
        );
        assert_eq!(*view.mode(), Mode::Browsing, "n cancels");

        view.handle_key(key(KeyCode::Char('d')), &all, &[]);
        let result = view.handle_key(key(KeyCode::Char('y')), &all, &[]);
        assert_eq!(
            result,
            KeyResult::Command(Command::Container {
                action: ContainerAction::Remove,
                id: "c1".to_owned(),
                name: "alpha".to_owned(),
            }),
            "y confirms"
        );
        assert_eq!(*view.mode(), Mode::Browsing, "prompt closed");
    }

    #[test]
    fn enter_and_i_open_the_selected_container() {
        let all = sample();
        let mut view = ContainersView::default();
        view.handle_key(key(KeyCode::Char('j')), &all, &[]);
        let open = |tab| KeyResult::Open {
            resource: Resource::Container,
            id: "c2".to_owned(),
            name: "Mid".to_owned(),
            tab,
        };
        assert_eq!(
            view.handle_key(key(KeyCode::Enter), &all, &[]),
            open(Tab::Logs),
            "enter: logs"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Char('o')), &all, &[]),
            open(Tab::Logs),
            "o: logs"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Char('i')), &all, &[]),
            open(Tab::Inspect),
            "i: inspect"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Enter), &[], &[]),
            KeyResult::Handled,
            "nothing to open in an empty list"
        );
    }

    #[test]
    fn n_opens_the_run_form() {
        let mut view = ContainersView::default();
        assert_eq!(
            view.handle_key(key(KeyCode::Char('n')), &[], &[]),
            KeyResult::Form(FormKind::Run {
                image: String::new()
            }),
            "available even with no containers"
        );
    }

    #[test]
    fn actions_on_an_empty_list_do_nothing() {
        let mut view = ContainersView::default();
        for code in ['s', 'x', 'r', 'd'] {
            assert_eq!(
                view.handle_key(key(KeyCode::Char(code)), &[], &[]),
                KeyResult::Handled,
                "{code}"
            );
        }
        assert_eq!(
            *view.mode(),
            Mode::Browsing,
            "no prompt without a container"
        );
    }

    #[test]
    fn control_keys_and_unknown_keys_fall_through() {
        let all = sample();
        let mut view = ContainersView::default();
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(
            view.handle_key(ctrl_c, &all, &[]),
            KeyResult::Ignored,
            "ctrl-c is global"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Tab), &all, &[]),
            KeyResult::Ignored,
            "tab is global"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Char('R')), &all, &[]),
            KeyResult::Command(Command::Refresh),
            "R refreshes"
        );
    }

    #[test]
    fn ports_are_formatted_compactly() {
        let port = |host_ip: &str, host_port, container_port, range, protocol: &str| PortMapping {
            host_ip: host_ip.to_owned(),
            host_port,
            container_port,
            range,
            protocol: protocol.to_owned(),
        };
        assert_eq!(format_ports(&[]), "", "no ports");
        assert_eq!(
            format_ports(&[port("", 8080, 80, 1, "tcp")]),
            "8080->80/tcp",
            "plain"
        );
        assert_eq!(
            format_ports(&[
                port("0.0.0.0", 8080, 80, 0, "tcp"),
                port("127.0.0.1", 53, 53, 1, "udp")
            ]),
            "8080->80/tcp, 127.0.0.1:53->53/udp",
            "any-address hidden, specific address shown"
        );
        assert_eq!(
            format_ports(&[port("", 9000, 80, 3, "tcp")]),
            "9000-9002->80-82/tcp",
            "ranges"
        );
    }

    fn press(view: &mut ContainersView, code: char, all: &[Container]) -> KeyResult {
        let networks = ["podman", "app-net"].map(|name| Network {
            name: name.to_owned(),
            ..Network::default()
        });
        view.handle_key(key(KeyCode::Char(code)), all, &networks)
    }

    #[test]
    fn marked_containers_are_acted_on_together() {
        let all = sample();
        let mut view = ContainersView::default();
        view.handle_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &all,
            &[],
        );
        let KeyResult::Commands(commands) = press(&mut view, 'r', &all) else {
            panic!("restarts all of them");
        };
        assert_eq!(commands.len(), all.len());
        assert!(
            matches!(press(&mut view, 'x', &all), KeyResult::Command(_)),
            "only alpha runs"
        );
        press(&mut view, 'd', &all);
        let removed = press(&mut view, 'y', &all);
        assert!(
            matches!(&removed, KeyResult::Commands(list) if list.len() == all.len()),
            "{removed:?}"
        );
    }

    #[test]
    fn killing_asks_and_a_stopped_container_cannot_be_killed() {
        let all = sample();
        let mut view = ContainersView::default();
        let asked = press(&mut view, 'K', &all);
        assert!(
            matches!(&asked, KeyResult::Confirm { question, commands }
                if question.contains("Kill alpha?") && commands.len() == 1),
            "{asked:?}"
        );
        view.handle_key(key(KeyCode::End), &all, &[]);
        assert!(matches!(press(&mut view, 'K', &all), KeyResult::Refused(_)));
    }

    #[test]
    fn networks_it_is_not_in_yet_are_offered() {
        let mut all = sample();
        for container in &mut all {
            container.networks = vec!["podman".to_owned()];
        }
        let mut view = ContainersView::default();
        let KeyResult::Pick(picker) = press(&mut view, 'N', &all) else {
            panic!("offers networks");
        };
        let names: Vec<&str> = picker
            .visible()
            .iter()
            .map(|item| item.label.as_str())
            .collect();
        assert_eq!(names, ["app-net"]);
        assert!(
            matches!(press(&mut view, 'D', &all), KeyResult::Confirm { .. }),
            "leaving the only network is asked about"
        );
    }

    #[test]
    fn a_port_opens_in_the_browser_and_several_are_a_choice() {
        let mut all = sample();
        let port = |host_port| PortMapping {
            host_port,
            container_port: 80,
            range: 1,
            protocol: "tcp".to_owned(),
            ..PortMapping::default()
        };
        for container in &mut all {
            container.ports = vec![port(8080)];
        }
        let mut view = ContainersView::default();
        assert_eq!(
            press(&mut view, 'b', &all),
            KeyResult::Command(Command::Local(Local::OpenUrl(
                "http://localhost:8080".to_owned()
            )))
        );
        for container in &mut all {
            container.ports.push(port(9090));
        }
        assert!(matches!(press(&mut view, 'b', &all), KeyResult::Pick(_)));
    }
}
