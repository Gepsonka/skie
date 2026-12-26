//! The Compose page: the projects Compose made, found by the labels on their containers.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::compose::{ComposeProject, ProjectStatus, service_of};

use crate::detail::Tab;
use crate::engine::{Command, Resource};
use crate::list::{ListKey, ListState, PageKey, Row, SortKey};
use crate::ops::{Op, ProjectOp};
use crate::picker::{Choice, Item, Picker};

impl Row for ComposeProject {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        std::iter::once(self.name.clone())
            .chain(self.services())
            .chain(self.working_dir.clone())
            .any(|field| field.to_lowercase().contains(needle))
    }

    fn sort_columns() -> &'static [&'static str] {
        &["name", "status"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        match (column, self.status()) {
            (1, ProjectStatus::Running) => SortKey::Number(0),
            (1, ProjectStatus::Partial) => SortKey::Number(1),
            (1, ProjectStatus::Stopped) => SortKey::Number(2),
            _ => SortKey::Text(self.name.to_lowercase()),
        }
    }
}

/// How a project stands, in words.
#[must_use]
pub fn status_text(project: &ComposeProject) -> String {
    match project.status() {
        ProjectStatus::Running => "running".to_owned(),
        ProjectStatus::Stopped => "stopped".to_owned(),
        ProjectStatus::Partial => format!(
            "{} of {} running",
            project.running(),
            project.containers.len()
        ),
    }
}

fn command(op: ProjectOp, project: &ComposeProject) -> Command {
    Command::Op(Op::Project {
        op,
        project: Box::new(project.clone()),
    })
}

/// Handle one key press against the current projects.
pub fn handle_key(list: &mut ListState, key: KeyEvent, all: &[ComposeProject]) -> PageKey {
    let remove = |id: &str| {
        all.iter()
            .find(|project| project.name == id)
            .map(|project| command(ProjectOp::Remove, project))
    };
    match list.handle_key(key, all) {
        ListKey::Handled | ListKey::Submitted(_) | ListKey::Prune => return PageKey::Handled,
        ListKey::Refresh => return PageKey::Command(Command::Refresh),
        ListKey::Remove { id, .. } => {
            return remove(&id).map_or(PageKey::Handled, PageKey::Command);
        }
        ListKey::RemoveMarked(rows) => {
            return PageKey::Commands(rows.iter().filter_map(|(id, _)| remove(id)).collect());
        }
        ListKey::Unhandled => {}
    }
    if key.code == KeyCode::Char('d') {
        list.ask_remove(all);
        return PageKey::Handled;
    }
    let targets = list.targets(all);
    let each = |op: ProjectOp| {
        PageKey::Commands(targets.iter().map(|project| command(op, project)).collect())
    };
    let Some(project) = list.selected(all) else {
        return PageKey::Ignored;
    };
    match key.code {
        KeyCode::Enter => open_container(project),
        KeyCode::Char('s') => each(ProjectOp::Start),
        KeyCode::Char('x') => each(ProjectOp::Stop),
        KeyCode::Char('r') => each(ProjectOp::Restart),
        KeyCode::Char('u') if project.can_up() => PageKey::Command(command(ProjectOp::Up, project)),
        KeyCode::Char('u') => PageKey::Refused(format!(
            "The files {} was made from are not known",
            project.name
        )),
        KeyCode::Char('D') => PageKey::Confirm {
            question: format!(
                "Take {} down? Its containers and networks go; volumes stay",
                project.name
            ),
            commands: vec![command(ProjectOp::Down, project)],
        },
        _ => PageKey::Ignored,
    }
}

/// Offer the project's containers, by service.
fn open_container(project: &ComposeProject) -> PageKey {
    let items = project
        .containers
        .iter()
        .map(|container| {
            Item::new(
                service_of(container),
                format!("{}  {}", container.name(), container.state),
                Choice::Open {
                    resource: Resource::Container,
                    id: container.id.clone(),
                    name: container.name().to_owned(),
                    tab: Tab::Logs,
                },
            )
        })
        .collect();
    PageKey::Pick(Picker::new(
        format!("Containers of {}", project.name),
        items,
    ))
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::compose::ComposeProject;
    use skie_podman::models::Container;

    use super::{handle_key, status_text};
    use crate::engine::Command;
    use crate::list::{ListState, PageKey};
    use crate::ops::{Op, ProjectOp};
    use crate::picker::PickerKey;

    fn project(name: &str, states: &[&str]) -> ComposeProject {
        ComposeProject {
            name: name.to_owned(),
            working_dir: None,
            config_files: Vec::new(),
            containers: states
                .iter()
                .enumerate()
                .map(|(index, state)| Container {
                    id: format!("{name}{index}"),
                    names: vec![format!("{name}-{index}")],
                    state: (*state).to_owned(),
                    ..Container::default()
                })
                .collect(),
        }
    }

    fn press(list: &mut ListState, code: char, all: &[ComposeProject]) -> PageKey {
        handle_key(
            list,
            KeyEvent::new(KeyCode::Char(code), KeyModifiers::NONE),
            all,
        )
    }

    #[test]
    fn the_status_counts_when_only_some_run() {
        assert_eq!(status_text(&project("a", &["running"])), "running");
        assert_eq!(status_text(&project("a", &["exited"])), "stopped");
        assert_eq!(
            status_text(&project("a", &["running", "exited"])),
            "1 of 2 running"
        );
    }

    #[test]
    fn removing_and_taking_down_ask_first() {
        let all = [project("shop", &["running"])];
        let mut list = ListState::default();
        assert_eq!(press(&mut list, 'd', &all), PageKey::Handled);
        let removed = press(&mut list, 'y', &all);
        assert!(
            matches!(
                &removed,
                PageKey::Command(Command::Op(Op::Project { op: ProjectOp::Remove, project }))
                    if project.name == "shop"
            ),
            "{removed:?}"
        );
        assert!(matches!(
            press(&mut list, 'D', &all),
            PageKey::Confirm { question, .. } if question.contains("shop")
        ));
        assert!(
            matches!(press(&mut list, 'u', &all), PageKey::Refused(_)),
            "without its files it cannot be brought up"
        );
    }

    #[test]
    fn enter_offers_its_containers() {
        let all = [project("shop", &["running", "exited"])];
        let mut list = ListState::default();
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let PageKey::Pick(mut picker) = handle_key(&mut list, enter, &all) else {
            panic!("a choice of containers");
        };
        assert_eq!(picker.visible().len(), 2);
        assert!(matches!(picker.handle_key(enter), PickerKey::Chosen(_)));
    }
}
