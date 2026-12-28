//! The Volumes page: the shared list behaviour plus removing, exporting and importing volumes.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::Prune;
use skie_podman::models::{Volume, parse_rfc3339};

use crate::detail::Tab;
use crate::engine::{Command, Resource};
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, SortKey, dispatch};
use crate::ops::Op;

impl Row for Volume {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        [
            self.name.as_str(),
            self.driver.as_str(),
            self.mountpoint.as_str(),
        ]
        .iter()
        .any(|field| field.to_lowercase().contains(needle))
    }

    fn sort_columns() -> &'static [&'static str] {
        &["name", "newest", "size"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        match column {
            1 => SortKey::Number(
                parse_rfc3339(&self.created_at)
                    .unwrap_or(0)
                    .saturating_neg(),
            ),
            2 => SortKey::Weight,
            _ => SortKey::Text(self.name.to_lowercase()),
        }
    }
}

/// Handle one key press against the current volume list.
pub fn handle_key(list: &mut ListState, key: KeyEvent, all: &[Volume]) -> PageKey {
    dispatch(
        list,
        key,
        all,
        |name, _| Command::RemoveVolume { name },
        Some(Command::Op(Op::Prune(Prune::Volumes))),
        own_key,
    )
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Volume]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::Volume),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Char('P') => {
            list.ask_prune();
            PageKey::Handled
        }
        KeyCode::Char('E') => form(list, all, |name| FormKind::ExportVolume { name }),
        KeyCode::Char('I') => form(list, all, |name| FormKind::ImportVolume { name }),
        KeyCode::Enter | KeyCode::Char('v') => open(list, all, Tab::Summary),
        KeyCode::Char('i') => open(list, all, Tab::Inspect),
        _ => PageKey::Ignored,
    }
}

fn form(list: &ListState, all: &[Volume], kind: impl FnOnce(String) -> FormKind) -> PageKey {
    list.selected(all).map_or(PageKey::Handled, |row| {
        PageKey::Form(kind(row.name.clone()))
    })
}

fn open(list: &ListState, all: &[Volume], tab: Tab) -> PageKey {
    list.selected(all)
        .map_or(PageKey::Handled, |row| PageKey::Open {
            resource: Resource::Volume,
            id: row.name.clone(),
            name: row.name.clone(),
            tab,
        })
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::models::Volume;

    use super::handle_key;
    use crate::engine::Command;
    use crate::forms::FormKind;
    use crate::list::{ListState, Mode, PageKey};
    use crate::ops::Op;
    use skie_podman::Prune;

    fn volume(name: &str, driver: &str) -> Volume {
        Volume {
            name: name.to_owned(),
            driver: driver.to_owned(),
            mountpoint: format!("/var/lib/volumes/{name}/_data"),
            ..Volume::default()
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn removal_is_confirmed_and_uses_the_volume_name() {
        let all = [volume("pgdata", "local"), volume("cache", "local")];
        let mut list = ListState::default();
        // Sorted by name, so "cache" is first.
        handle_key(&mut list, key(KeyCode::Char('d')), &all);
        assert!(
            matches!(list.mode(), Mode::ConfirmRemove { .. }),
            "asks first"
        );
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('y')), &all),
            PageKey::Command(Command::RemoveVolume {
                name: "cache".to_owned()
            }),
            "y removes the selected volume"
        );
    }

    #[test]
    fn filter_matches_name_driver_and_mountpoint() {
        let all = [volume("pgdata", "local"), volume("cache", "nfs")];
        let mut list = ListState::default();
        handle_key(&mut list, key(KeyCode::Char('/')), &all);
        for typed in "nfs".chars() {
            handle_key(&mut list, key(KeyCode::Char(typed)), &all);
        }
        assert_eq!(list.visible(&all).len(), 1, "driver matches");
        handle_key(&mut list, key(KeyCode::Esc), &all);
        handle_key(&mut list, key(KeyCode::Char('/')), &all);
        for typed in "pgdata/_data".chars() {
            handle_key(&mut list, key(KeyCode::Char(typed)), &all);
        }
        assert_eq!(list.visible(&all).len(), 1, "mountpoint matches");
    }

    #[test]
    fn capital_p_then_y_prunes_unused_volumes() {
        let all = [volume("pgdata", "local")];
        let mut list = ListState::default();
        handle_key(&mut list, key(KeyCode::Char('P')), &all);
        assert_eq!(*list.mode(), Mode::ConfirmPrune, "asks first");
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('y')), &all),
            PageKey::Command(Command::Op(Op::Prune(Prune::Volumes))),
            "y prunes"
        );
        handle_key(&mut list, key(KeyCode::Char('P')), &[]);
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('n')), &[]),
            PageKey::Handled,
            "n cancels, even with no volumes listed"
        );
    }

    #[test]
    fn volumes_are_exported_and_imported_through_a_form() {
        let all = [volume("pgdata", "local")];
        let mut list = ListState::default();
        let name = || "pgdata".to_owned();
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('E')), &all),
            PageKey::Form(FormKind::ExportVolume { name: name() })
        );
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('I')), &all),
            PageKey::Form(FormKind::ImportVolume { name: name() })
        );
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('I')), &[]),
            PageKey::Handled,
            "nothing to import into"
        );
    }

    #[test]
    fn other_keys_are_left_alone() {
        let all = [volume("pgdata", "local")];
        let mut list = ListState::default();
        for code in ['s', 'x', 'p'] {
            assert_eq!(
                handle_key(&mut list, key(KeyCode::Char(code)), &all),
                PageKey::Ignored,
                "{code}"
            );
        }
        handle_key(&mut list, key(KeyCode::Char('d')), &[]);
        assert_eq!(*list.mode(), Mode::Browsing, "nothing to remove");
    }
}
