//! The Tools page: the command line programs Skie uses, and Skie's own copies of them.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::tools::{self, Seen, Tool, Toolbox};

use crate::engine::Command;
use crate::list::{ListState, PageKey, Row, dispatch};
use crate::load::Load;
use crate::local::Local;
use crate::ops::Op;

impl Row for Seen {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.tool.program())
    }

    fn label(&self) -> String {
        self.tool.program().to_owned()
    }

    fn matches(&self, needle: &str) -> bool {
        self.tool.program().contains(needle) || self.tool.purpose().to_lowercase().contains(needle)
    }
}

/// The page's state: the list, and what is known about each tool.
#[derive(Debug, Default)]
pub struct Tools {
    list: ListState,
    /// `None` until the first answer.
    seen: Option<Vec<Seen>>,
}

impl Tools {
    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// The tools, or `None` while waiting.
    #[must_use]
    pub fn seen(&self) -> Option<&[Seen]> {
        self.seen.as_deref()
    }

    /// An answer arrived. The newest versions stay known when it is not about them.
    pub fn apply(&mut self, mut seen: Vec<Seen>) {
        for new in &mut seen {
            if new.latest.is_none() {
                new.latest = self
                    .seen
                    .iter()
                    .flatten()
                    .find(|old| old.tool == new.tool)
                    .and_then(|old| old.latest.clone());
            }
        }
        self.seen = Some(seen);
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageKey {
        let all = self.seen.as_deref().unwrap_or_default();
        match dispatch(&mut self.list, key, all, |id, _| remove(&id), None, own_key) {
            PageKey::Command(Command::Refresh) => {
                PageKey::Command(Command::Load(Load::Tools { check: false }))
            }
            // Marked rows may include ones that are not Skie's to remove.
            PageKey::Commands(mut commands) => {
                commands.retain(|command| removes_own(command, all));
                PageKey::Commands(commands)
            }
            other => other,
        }
    }
}

fn remove(program: &str) -> Command {
    Tool::ALL
        .into_iter()
        .find(|tool| tool.program() == program)
        .map_or(Command::Load(Load::Tools { check: false }), |tool| {
            Command::Op(Op::RemoveTool(tool))
        })
}

fn removes_own(command: &Command, all: &[Seen]) -> bool {
    all.iter().any(|seen| {
        seen.is_own() && matches!(command, Command::Op(Op::RemoveTool(tool)) if *tool == seen.tool)
    })
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Seen]) -> PageKey {
    match key.code {
        KeyCode::Char('i') => list.selected(all).map_or(PageKey::Handled, install),
        KeyCode::Char('u') => PageKey::Command(Command::Load(Load::Tools { check: true })),
        KeyCode::Char('d') => {
            let foreign = list
                .selected(all)
                .filter(|seen| list.marked_count() == 0 && !seen.is_own());
            if let Some(seen) = foreign {
                return PageKey::Refused(format!(
                    "Skie has no copy of its own of {}",
                    seen.tool.program()
                ));
            }
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Char('c') => PageKey::Command(Command::Local(Local::Copy(tools::path_line(
            Toolbox::system().dir(),
        )))),
        _ => PageKey::Ignored,
    }
}

/// Install a tool, or a newer version of it. Asks first if Skie would stop using a copy the user
/// installed.
fn install(seen: &Seen) -> PageKey {
    let command = Command::Op(Op::InstallTool(seen.tool));
    let name = seen.tool.program();
    match &seen.found {
        Some(found) if !found.own => PageKey::Confirm {
            question: format!(
                "Download {name} from {} for Skie to use instead of {}?",
                seen.tool.source(),
                found.path.display()
            ),
            commands: vec![command],
        },
        Some(_) if matches!(seen.latest, Some(Ok(_))) && seen.newer().is_none() => {
            PageKey::Refused(format!("Skie's {name} is the newest version"))
        }
        _ => PageKey::Command(command),
    }
}

#[cfg(test)]
pub(crate) fn sample() -> Vec<Seen> {
    use skie_podman::tools::Found;

    vec![
        Seen {
            tool: Tool::Compose,
            found: Some(Found {
                path: "/usr/local/bin/docker-compose".into(),
                version: Some("5.6.0".to_owned()),
                own: false,
            }),
            latest: None,
        },
        Seen {
            tool: Tool::Kubectl,
            found: None,
            latest: None,
        },
    ]
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::tools::{Found, Seen, Tool};

    use super::{Tools, sample};
    use crate::engine::Command;
    use crate::list::PageKey;
    use crate::load::Load;
    use crate::ops::Op;

    fn press(page: &mut Tools, letter: char) -> PageKey {
        page.handle_key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE))
    }

    fn own(version: &str, latest: Option<&str>) -> Vec<Seen> {
        vec![Seen {
            tool: Tool::Kubectl,
            found: Some(Found {
                path: "/home/me/.skie/bin/kubectl".into(),
                version: Some(version.to_owned()),
                own: true,
            }),
            latest: latest.map(|version| Ok(version.to_owned())),
        }]
    }

    #[test]
    fn a_missing_tool_is_installed_and_another_copy_is_only_replaced_after_asking() {
        let mut page = Tools::default();
        assert_eq!(press(&mut page, 'i'), PageKey::Handled, "nothing known yet");
        page.apply(sample());
        let PageKey::Confirm { question, commands } = press(&mut page, 'i') else {
            panic!("asks first");
        };
        assert!(question.contains("/usr/local/bin/docker-compose"));
        assert_eq!(commands, [Command::Op(Op::InstallTool(Tool::Compose))]);
        press(&mut page, 'j');
        assert_eq!(
            press(&mut page, 'i'),
            PageKey::Command(Command::Op(Op::InstallTool(Tool::Kubectl)))
        );
    }

    #[test]
    fn only_skie_s_own_copy_can_be_removed() {
        let mut page = Tools::default();
        page.apply(sample());
        assert!(matches!(press(&mut page, 'd'), PageKey::Refused(_)));
        page.apply(own("1.38.0", None));
        assert_eq!(press(&mut page, 'd'), PageKey::Handled, "asks");
        assert_eq!(
            press(&mut page, 'y'),
            PageKey::Command(Command::Op(Op::RemoveTool(Tool::Kubectl)))
        );
    }

    #[test]
    fn the_newest_versions_are_asked_for_with_a_key_and_remembered() {
        let mut page = Tools::default();
        assert_eq!(
            press(&mut page, 'R'),
            PageKey::Command(Command::Load(Load::Tools { check: false }))
        );
        assert_eq!(
            press(&mut page, 'u'),
            PageKey::Command(Command::Load(Load::Tools { check: true }))
        );
        page.apply(own("1.31.0", Some("v1.38.0")));
        assert!(matches!(press(&mut page, 'i'), PageKey::Command(_)));
        page.apply(own("1.38.0", None));
        assert!(
            matches!(press(&mut page, 'i'), PageKey::Refused(_)),
            "it is the newest now"
        );
    }
}
