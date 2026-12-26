//! The Registries page: the registries Skie keeps a login for, in the system's keychain.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_extensions::SuggestedRegistry;
use skie_podman::registry::RegistryEntry;

use crate::engine::Command;
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, dispatch};
use crate::load::Load;
use crate::ops::Op;
use crate::picker::{Choice, Item, Picker};

impl Row for RegistryEntry {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.registry)
    }

    fn label(&self) -> String {
        self.registry.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        self.registry.to_lowercase().contains(needle)
            || self.username.to_lowercase().contains(needle)
    }
}

/// The page's state: the list, and the last answer.
#[derive(Debug, Default)]
pub struct Registries {
    list: ListState,
    /// `None` until the first answer.
    entries: Option<Result<Vec<RegistryEntry>, String>>,
}

impl Registries {
    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// The registries, the reason they could not be read, or `None` while waiting.
    #[must_use]
    pub const fn entries(&self) -> Option<&Result<Vec<RegistryEntry>, String>> {
        self.entries.as_ref()
    }

    /// An answer arrived.
    pub fn apply(&mut self, entries: Result<Vec<RegistryEntry>, String>) {
        self.entries = Some(entries);
    }

    /// Handle one key press. `suggested` are the registries extensions suggest.
    pub fn handle_key(&mut self, key: KeyEvent, suggested: &[SuggestedRegistry]) -> PageKey {
        let all = match &self.entries {
            Some(Ok(entries)) => entries.as_slice(),
            _ => &[],
        };
        match dispatch(
            &mut self.list,
            key,
            all,
            |registry, _| Command::Op(Op::Logout { registry }),
            None,
            own_key,
        ) {
            PageKey::Command(Command::Refresh) => PageKey::Command(Command::Load(Load::Registries)),
            PageKey::Ignored if key.code == KeyCode::Char('s') => suggestions(suggested),
            other => other,
        }
    }
}

/// Offer to log in to one of the registries extensions suggest.
fn suggestions(suggested: &[SuggestedRegistry]) -> PageKey {
    if suggested.is_empty() {
        return PageKey::Refused("No extension suggests a registry".to_owned());
    }
    let items = suggested
        .iter()
        .map(|registry| {
            Item::new(
                registry.name.clone(),
                format!("{} · {}", registry.url, registry.extension),
                Choice::Form(FormKind::Login {
                    registry: registry.url.clone(),
                }),
            )
        })
        .collect();
    PageKey::Pick(Picker::new("Log in to a suggested registry", items))
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[RegistryEntry]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::Login {
            registry: String::new(),
        }),
        KeyCode::Char('e') => list.selected(all).map_or(PageKey::Handled, |entry| {
            PageKey::Form(FormKind::Login {
                registry: entry.registry.clone(),
            })
        }),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        _ => PageKey::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::registry::RegistryEntry;

    use super::Registries;
    use crate::engine::Command;
    use crate::forms::FormKind;
    use crate::list::PageKey;
    use crate::load::Load;
    use crate::ops::Op;

    fn press(page: &mut Registries, letter: char) -> PageKey {
        page.handle_key(
            KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE),
            &[],
        )
    }

    #[test]
    fn logging_in_works_before_there_is_a_list_and_logging_out_asks() {
        let mut page = Registries::default();
        assert!(matches!(
            press(&mut page, 'n'),
            PageKey::Form(FormKind::Login { .. })
        ));
        assert_eq!(
            press(&mut page, 'R'),
            PageKey::Command(Command::Load(Load::Registries))
        );
        page.apply(Ok(vec![RegistryEntry {
            registry: "quay.io".to_owned(),
            username: "me".to_owned(),
        }]));
        assert_eq!(press(&mut page, 'd'), PageKey::Handled, "asks");
        assert_eq!(
            press(&mut page, 'y'),
            PageKey::Command(Command::Op(Op::Logout {
                registry: "quay.io".to_owned()
            }))
        );
    }
}
