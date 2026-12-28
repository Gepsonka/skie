//! The Registries page: the registries Skie keeps a login for, in the system's keychain.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_extensions::{
    ExtensionInfo, RegistryProvider, SuggestedRegistry, provided_logins, registry_providers,
    suggested_registries,
};
use skie_podman::registry::RegistryEntry;

use crate::engine::Command;
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, dispatch};
use crate::load::Load;
use crate::ops::Op;
use crate::picker::{Choice, Item, Picker};

/// A login as the page lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    /// The registry.
    pub registry: String,
    /// The account.
    pub username: String,
    /// The extension that provides it, unless it is in the system's keychain.
    pub extension: Option<String>,
}

impl Row for Login {
    fn id(&self) -> Cow<'_, str> {
        self.extension
            .as_ref()
            .map_or(Cow::Borrowed(&self.registry), |extension| {
                Cow::Owned(format!("{extension}: {}@{}", self.username, self.registry))
            })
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

    /// The saved logins and the ones `extensions` provide, the reason the saved ones could not be
    /// read, or `None` while waiting.
    #[must_use]
    pub fn logins(&self, extensions: &[ExtensionInfo]) -> Option<Result<Vec<Login>, String>> {
        let saved = match self.entries.as_ref()? {
            Ok(entries) => entries,
            Err(error) => return Some(Err(error.clone())),
        };
        let saved = saved.iter().map(|entry| Login {
            registry: entry.registry.clone(),
            username: entry.username.clone(),
            extension: None,
        });
        let provided = provided_logins(extensions).into_iter().map(|login| Login {
            registry: login.registry,
            username: login.username,
            extension: Some(login.extension),
        });
        Some(Ok(saved.chain(provided).collect()))
    }

    /// An answer arrived.
    pub fn apply(&mut self, entries: Result<Vec<RegistryEntry>, String>) {
        self.entries = Some(entries);
    }

    /// Handle one key press. `extensions` may provide logins, suggest registries and keep logins.
    pub fn handle_key(&mut self, key: KeyEvent, extensions: &[ExtensionInfo]) -> PageKey {
        let all = self
            .logins(extensions)
            .and_then(Result::ok)
            .unwrap_or_default();
        match dispatch(
            &mut self.list,
            key,
            &all,
            |registry, _| Command::Op(Op::Logout { registry }),
            None,
            own_key,
        ) {
            PageKey::Command(Command::Refresh) => PageKey::Command(Command::Load(Load::Registries)),
            // Marked rows may include ones that are not Skie's to forget.
            PageKey::Command(command) if !forgets_saved(&command, &all) => {
                PageKey::Refused("This login belongs to an extension".to_owned())
            }
            PageKey::Commands(mut commands) => {
                commands.retain(|command| forgets_saved(command, &all));
                PageKey::Commands(commands)
            }
            PageKey::Ignored if key.code == KeyCode::Char('s') => {
                suggestions(&suggested_registries(extensions))
            }
            PageKey::Ignored if key.code == KeyCode::Char('n') => {
                log_in(registry_providers(extensions))
            }
            other => other,
        }
    }
}

/// Whether `command` is about one of the logins Skie saved itself.
fn forgets_saved(command: &Command, all: &[Login]) -> bool {
    all.iter().any(|login| {
        login.extension.is_none()
            && matches!(command, Command::Op(Op::Logout { registry }) if *registry == login.registry)
    })
}

/// Ask for a login, after asking who keeps it if an extension can.
fn log_in(providers: Vec<RegistryProvider>) -> PageKey {
    let form = |provider| FormKind::Login {
        registry: String::new(),
        provider,
    };
    if providers.is_empty() {
        return PageKey::Form(form(None));
    }
    let keychain = Item::new("The system's keychain", "", Choice::Form(form(None)));
    let others = providers.into_iter().map(|provider| {
        Item::new(
            provider.name.clone(),
            provider.extension,
            Choice::Form(form(Some(provider.name))),
        )
    });
    PageKey::Pick(Picker::new(
        "Keep the login in",
        std::iter::once(keychain).chain(others).collect(),
    ))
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
                    provider: None,
                }),
            )
        })
        .collect();
    PageKey::Pick(Picker::new("Log in to a suggested registry", items))
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Login]) -> PageKey {
    let provided = list
        .selected(all)
        .and_then(|login| login.extension.as_ref())
        .filter(|_| list.marked_count() == 0);
    match (key.code, provided) {
        (KeyCode::Char('e' | 'd'), Some(extension)) => {
            PageKey::Refused(format!("This login belongs to the extension {extension}"))
        }
        (KeyCode::Char('e'), None) => list.selected(all).map_or(PageKey::Handled, |login| {
            PageKey::Form(FormKind::Login {
                registry: login.registry.clone(),
                provider: None,
            })
        }),
        (KeyCode::Char('d'), None) => {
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
    use crate::picker::Choice;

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

    #[test]
    fn an_extension_s_login_is_listed_but_only_the_extension_can_change_it() {
        let extensions = [crate::extensions::sample()];
        let press = |page: &mut Registries, letter| {
            page.handle_key(
                KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE),
                &extensions,
            )
        };
        let mut page = Registries::default();
        page.apply(Ok(Vec::new()));
        let logins = page
            .logins(&extensions)
            .and_then(Result::ok)
            .expect("logins");
        assert_eq!(logins.len(), 1, "the extension's");
        assert!(matches!(press(&mut page, 'd'), PageKey::Refused(_)));
        assert!(matches!(press(&mut page, 'e'), PageKey::Refused(_)));

        // Marked with one of the user's own, only that one is forgotten.
        page.apply(Ok(vec![RegistryEntry {
            registry: "quay.io".to_owned(),
            username: "me".to_owned(),
        }]));
        page.handle_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            &extensions,
        );
        press(&mut page, 'd');
        assert_eq!(
            press(&mut page, 'y'),
            PageKey::Commands(vec![Command::Op(Op::Logout {
                registry: "quay.io".to_owned()
            })])
        );
    }

    #[test]
    fn a_new_login_can_be_left_to_an_extension() {
        let mut page = Registries::default();
        let PageKey::Pick(picker) = page.handle_key(
            KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
            &[crate::extensions::sample()],
        ) else {
            panic!("asks who keeps it");
        };
        let choices: Vec<_> = picker.visible().iter().map(|item| &item.choice).collect();
        assert!(
            matches!(
                choices.as_slice(),
                [
                    Choice::Form(FormKind::Login { provider: None, .. }),
                    Choice::Form(FormKind::Login { provider: Some(vault), .. }),
                ] if vault == "Vault"
            ),
            "{choices:?}"
        );
    }
}
