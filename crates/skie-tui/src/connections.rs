//! Saved SSH Podman engines. The desktop and terminal apps share the same connection file.

use std::borrow::Cow;
use std::io;
use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::{RemoteEngines, SshConnection};

use crate::engine::Command;
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, dispatch};

impl Row for SshConnection {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        self.name.to_lowercase().contains(needle)
            || self.host.to_lowercase().contains(needle)
            || self.user.to_lowercase().contains(needle)
    }
}

/// Connection records, their startup default and the currently selected engine.
#[derive(Debug, Default)]
pub struct RemoteConnections {
    engines: RemoteEngines,
    list: ListState,
    active: Option<String>,
    path: Option<PathBuf>,
}

impl RemoteConnections {
    /// Load the shared connection file. A missing file is an empty collection.
    ///
    /// # Errors
    /// Returns an error when the file cannot be read or contains invalid connection data.
    pub fn load() -> io::Result<Self> {
        let path = RemoteEngines::default_path();
        let engines = match path.as_deref() {
            Some(path) => RemoteEngines::load(path)?,
            None => RemoteEngines::default(),
        };
        Ok(Self::new(engines, path))
    }

    /// Wrap an already loaded collection. `path` is used for subsequent saves.
    #[must_use]
    pub fn new(engines: RemoteEngines, path: Option<PathBuf>) -> Self {
        let active = engines
            .default_connection()
            .map(|connection| connection.name.clone());
        Self {
            engines,
            list: ListState::default(),
            active,
            path,
        }
    }

    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    #[must_use]
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// The saved rows in stable name order.
    #[must_use]
    pub fn entries(&self) -> Vec<SshConnection> {
        self.engines.connections()
    }

    /// The saved engine with this name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SshConnection> {
        self.engines.get(name)
    }

    /// Whether a saved engine logs in with the secret saved under this name.
    #[must_use]
    pub fn uses_secret(&self, account: &str) -> bool {
        self.entries()
            .iter()
            .any(|engine| engine.keychain_account() == account)
    }

    /// The active saved engine, or `None` for local discovery.
    #[must_use]
    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// Whether this row is the startup default.
    #[must_use]
    pub fn is_default(&self, name: &str) -> bool {
        self.engines.default_name() == Some(name)
    }

    /// The engine request that applies the initial selection.
    #[must_use]
    pub fn initial_command(&self) -> Command {
        Command::UseRemote(self.active_connection().cloned())
    }

    fn active_connection(&self) -> Option<&SshConnection> {
        self.active
            .as_deref()
            .and_then(|name| self.engines.get(name))
    }

    /// Select local discovery or a saved engine.
    ///
    /// # Errors
    /// Returns an error if the named engine is not saved.
    pub fn select(&mut self, name: Option<&str>) -> Result<Command, String> {
        let connection = match name {
            Some(name) => Some(
                self.engines
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("SSH engine {name:?} is not saved"))?,
            ),
            None => None,
        };
        self.active = connection
            .as_ref()
            .map(|connection| connection.name.clone());
        Ok(Command::UseRemote(connection))
    }

    /// Save an engine, optionally replacing the old name, and select it.
    ///
    /// # Errors
    /// Returns an error if validation or the atomic settings-file write fails.
    pub fn save(
        &mut self,
        connection: SshConnection,
        previous: Option<&str>,
    ) -> Result<Command, String> {
        self.update(|engines| {
            let replacing = previous != Some(connection.name.as_str());
            if replacing && engines.get(&connection.name).is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("an engine named '{}' already exists", connection.name),
                ));
            }
            let transfer_default =
                previous.is_some_and(|previous| engines.default_name() == Some(previous));
            engines
                .upsert(connection.clone())
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
            if let Some(previous) = previous
                && previous != connection.name
            {
                engines.remove(previous);
                if transfer_default {
                    engines
                        .set_default(Some(&connection.name))
                        .map_err(|error| {
                            io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
                        })?;
                }
            }
            Ok(())
        })?;
        self.active = Some(connection.name.clone());
        self.list.select_id(&connection.name);
        Ok(Command::UseRemote(Some(connection)))
    }

    /// Remove a saved engine. Removing the active engine returns to local discovery.
    ///
    /// # Errors
    /// Returns an error if the engine is absent or the settings-file write fails.
    pub fn remove(&mut self, name: &str) -> Result<Command, String> {
        self.update(|engines| {
            if engines.remove(name).is_some() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("SSH engine {name:?} is not saved"),
                ))
            }
        })?;
        if self.active.as_deref() == Some(name) {
            self.active = None;
        }
        Ok(Command::UseRemote(self.active_connection().cloned()))
    }

    /// Set the startup default without changing the active engine.
    ///
    /// # Errors
    /// Returns an error if the engine is absent or the settings-file write fails.
    pub fn set_default(&mut self, name: &str) -> Result<(), String> {
        self.update(|engines| {
            engines
                .set_default(Some(name))
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))
        })
    }

    fn update(
        &mut self,
        update: impl FnOnce(&mut RemoteEngines) -> io::Result<()>,
    ) -> Result<(), String> {
        let path = self
            .path
            .clone()
            .or_else(RemoteEngines::default_path)
            .ok_or_else(|| "Cannot find a home directory for saved SSH engines".to_owned())?;
        self.engines = RemoteEngines::update(&path, update)
            .map_err(|error| format!("Could not update {}: {error}", path.display()))?;
        Ok(())
    }

    /// Handle one key press on the Connections page.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageKey {
        let all = self.engines.connections();
        dispatch(
            &mut self.list,
            key,
            &all,
            |name, _| Command::RemoveConnection(name),
            None,
            own_key,
        )
    }
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[SshConnection]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::Connection { existing: None }),
        KeyCode::Char('e') => list.selected(all).map_or(PageKey::Handled, |connection| {
            PageKey::Form(FormKind::Connection {
                existing: Some(connection.clone()),
            })
        }),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Enter => list.selected(all).map_or(PageKey::Handled, |connection| {
            PageKey::Command(Command::SelectConnection(Some(connection.name.clone())))
        }),
        KeyCode::Char('L') => PageKey::Command(Command::SelectConnection(None)),
        KeyCode::Char('D') => list.selected(all).map_or(PageKey::Handled, |connection| {
            PageKey::Command(Command::DefaultConnection(connection.name.clone()))
        }),
        _ => PageKey::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use skie_podman::SshAuth;

    use super::*;

    fn connection(name: &str) -> SshConnection {
        SshConnection {
            name: name.into(),
            host: format!("{name}.example.test"),
            user: "podman".into(),
            port: 22,
            auth: SshAuth::Key,
            identity_file: None,
            read_only: true,
        }
    }

    fn state_path(names: &[&str]) -> PathBuf {
        let thread = std::thread::current();
        let test = thread.name().unwrap_or("test").replace(':', "_");
        std::env::temp_dir().join(format!(
            "skie-tui-connections-{}-{test}-{}.json",
            std::process::id(),
            names.join("-")
        ))
    }

    fn state(names: &[&str]) -> RemoteConnections {
        let mut engines = RemoteEngines::default();
        for name in names {
            engines.upsert(connection(name)).unwrap();
        }
        let path = state_path(names);
        engines.save(&path).unwrap();
        RemoteConnections::new(engines, Some(path))
    }

    #[test]
    fn local_is_the_startup_engine_until_a_default_is_chosen() {
        let mut state = state(&["one", "two"]);
        assert!(matches!(state.initial_command(), Command::UseRemote(None)));
        state.set_default("two").unwrap();
        let loaded = RemoteConnections::new(state.engines, None);
        assert_eq!(loaded.active(), Some("two"));
        assert!(matches!(
            loaded.initial_command(),
            Command::UseRemote(Some(connection)) if connection.name == "two"
        ));
        let _ = std::fs::remove_file(state_path(&["one", "two"]));
    }

    #[test]
    fn connection_keys_select_edit_and_return_to_local() {
        let mut state = state(&["one"]);
        let key = |code| KeyEvent::new(code, ratatui::crossterm::event::KeyModifiers::NONE);
        assert!(matches!(
            state.handle_key(key(KeyCode::Enter)),
            PageKey::Command(Command::SelectConnection(Some(name))) if name == "one"
        ));
        assert!(matches!(
            state.handle_key(key(KeyCode::Char('e'))),
            PageKey::Form(FormKind::Connection { existing: Some(connection) })
                if connection.name == "one"
        ));
        assert!(matches!(
            state.handle_key(key(KeyCode::Char('L'))),
            PageKey::Command(Command::SelectConnection(None))
        ));
    }

    #[test]
    fn renaming_replaces_the_old_record_and_removing_active_uses_local() {
        let mut state = state(&["old"]);
        state.save(connection("new"), Some("old")).unwrap();
        assert_eq!(state.entries()[0].name, "new");
        assert_eq!(state.active(), Some("new"));
        assert!(matches!(
            state.remove("new").unwrap(),
            Command::UseRemote(None)
        ));
        assert!(state.entries().is_empty());
        let _ = std::fs::remove_file(state_path(&["old"]));
    }

    #[test]
    fn rename_rejects_collisions_and_transfers_the_default() {
        let mut state = state(&["one", "two"]);
        state.set_default("one").unwrap();
        let error = state.save(connection("two"), Some("one")).unwrap_err();
        assert!(error.contains("already exists"));
        assert_eq!(state.entries().len(), 2);
        assert!(state.is_default("one"));

        state.save(connection("renamed"), Some("one")).unwrap();
        assert!(state.is_default("renamed"));
        assert_eq!(state.entries().len(), 2);
        assert!(state.entries().iter().all(|entry| entry.name != "one"));
        let _ = std::fs::remove_file(state_path(&["one", "two"]));
    }

    #[test]
    fn updates_preserve_entries_written_by_another_process() {
        let path = state_path(&["one", "shared"]);
        let mut state = state(&["one", "shared"]);
        let mut external = RemoteEngines::load(&path).unwrap();
        external.upsert(connection("external")).unwrap();
        external.save(&path).unwrap();

        state.save(connection("new"), None).unwrap();
        let saved = RemoteEngines::load(&path).unwrap();
        assert!(saved.get("one").is_some());
        assert!(saved.get("external").is_some());
        assert!(saved.get("new").is_some());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn an_invalid_shared_file_is_not_replaced_by_a_save() {
        let path = state_path(&["invalid"]);
        std::fs::write(&path, "{invalid").unwrap();
        let mut state = RemoteConnections::new(RemoteEngines::default(), Some(path.clone()));
        assert!(state.save(connection("new"), None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{invalid");
        let _ = std::fs::remove_file(path);
    }
}
