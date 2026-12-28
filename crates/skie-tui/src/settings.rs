//! The settings shared with the desktop app: where Podman is, the proxy, and the first page.
//!
//! They live in the desktop app's `settings.json`. Only what this app knows is changed there;
//! everything else in the file stays as it is.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use skie_podman::machine;
use skie_podman::proxy::{self, Proxy, ProxyMode};

use crate::page::Page;

/// What this app reads and writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// Path to the `podman` program; empty to look for it.
    pub podman_path: String,
    /// Podman's API socket; empty to look for it.
    pub socket_path: String,
    /// Where the proxy comes from: `system`, `manual` or `off`; empty from before there was a
    /// choice.
    pub proxy_mode: String,
    /// `HTTP_PROXY` for Podman and downloads, when the proxy is `manual`.
    pub http_proxy: String,
    /// `HTTPS_PROXY`.
    pub https_proxy: String,
    /// `NO_PROXY`: hosts that are reached without the proxy.
    pub no_proxy: String,
    /// The page to start on, by its slug; empty for Containers.
    pub startup_page: String,
    /// The colours: `system`, `light`, `dark` or `pastel-neon`; empty for `system`.
    pub appearance: String,
}

/// Where each setting is in the file.
const KEYS: [&[&str]; 8] = [
    &["podman_path"],
    &["socket_path"],
    &["proxy", "mode"],
    &["proxy", "http"],
    &["proxy", "https"],
    &["proxy", "no_proxy"],
    &["startup_page"],
    &["appearance"],
];

impl Settings {
    /// `<config dir>/skie/settings.json`, or in `$SKIE_CONFIG_DIR`.
    #[must_use]
    pub fn path() -> Option<PathBuf> {
        let folder = match std::env::var_os("SKIE_CONFIG_DIR") {
            Some(folder) => PathBuf::from(folder),
            None => dirs::config_dir()?.join("skie"),
        };
        Some(folder.join("settings.json"))
    }

    const fn values_mut(&mut self) -> [&mut String; 8] {
        [
            &mut self.podman_path,
            &mut self.socket_path,
            &mut self.proxy_mode,
            &mut self.http_proxy,
            &mut self.https_proxy,
            &mut self.no_proxy,
            &mut self.startup_page,
            &mut self.appearance,
        ]
    }

    /// Read them; what is missing or unreadable is empty.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let file = read(path).unwrap_or_default();
        let mut settings = Self::default();
        for (keys, value) in KEYS.into_iter().zip(settings.values_mut()) {
            let found = keys
                .split_first()
                .and_then(|(first, rest)| {
                    let start = file.get(*first)?;
                    rest.iter().try_fold(start, |at, key| at.get(*key))
                })
                .and_then(Value::as_str);
            if let Some(found) = found {
                found.trim().clone_into(value);
            }
        }
        settings
    }

    /// Write them, keeping everything else that is in the file.
    ///
    /// # Errors
    ///
    /// When the file holds something other than settings, or cannot be written.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let failed =
            |error: &dyn std::fmt::Display| format!("Could not save {}: {error}", path.display());
        let mut file = if path.exists() {
            read(path).ok_or_else(|| failed(&"it does not hold settings"))?
        } else {
            Map::new()
        };
        for (keys, value) in KEYS.into_iter().zip(self.clone().values_mut()) {
            let Some((last, folders)) = keys.split_last() else {
                continue;
            };
            let mut at = &mut file;
            for folder in folders {
                let entry = at
                    .entry((*folder).to_owned())
                    .or_insert_with(|| Value::Object(Map::new()));
                if !entry.is_object() {
                    *entry = Value::Object(Map::new());
                }
                match entry {
                    Value::Object(inner) => at = inner,
                    _ => return Err(failed(&"it does not hold settings")),
                }
            }
            // Leave out what was never set, so that the other app keeps its own default.
            if !value.is_empty() || at.contains_key(*last) {
                at.insert((*last).to_owned(), Value::String(std::mem::take(value)));
            }
        }
        let text = serde_json::to_string_pretty(&file).map_err(|error| failed(&error))?;
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder).map_err(|error| failed(&error))?;
        }
        let draft = path.with_extension("json.tui-tmp");
        std::fs::write(&draft, text + "\n")
            .and_then(|()| std::fs::rename(&draft, path))
            .map_err(|error| failed(&error))
    }

    /// Tell the engine crate which program and proxy to use.
    pub fn apply(&self) {
        let program = Some(&self.podman_path).filter(|path| !path.is_empty());
        machine::set_podman_path(program.map(PathBuf::from));
        proxy::set(self.proxy_mode(), self.manual_proxy());
    }

    /// The socket to use instead of looking for one.
    #[must_use]
    pub fn socket(&self) -> Option<PathBuf> {
        skie_podman::transport::parse_endpoint(&self.socket_path)
            .filter(|_| !self.socket_path.is_empty())
    }

    /// The page to start on, if one was chosen.
    #[must_use]
    pub fn startup(&self) -> Option<Page> {
        Page::from_slug(&self.startup_page)
    }

    /// Where the proxy comes from.
    #[must_use]
    pub fn proxy_mode(&self) -> ProxyMode {
        ProxyMode::from_settings(&self.proxy_mode, &self.manual_proxy())
    }

    fn manual_proxy(&self) -> Proxy {
        Proxy {
            http: self.http_proxy.clone(),
            https: self.https_proxy.clone(),
            bypass: self.no_proxy.clone(),
        }
    }
}

fn read(path: &Path) -> Option<Map<String, Value>> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::{ProxyMode, Settings};
    use crate::page::Page;

    #[test]
    fn saving_keeps_what_the_desktop_app_wrote() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("deep/settings.json");
        let mut settings = Settings::load(&path);
        assert_eq!(settings, Settings::default(), "no file yet");
        "https://proxy:1".clone_into(&mut settings.https_proxy);
        settings.save(&path).expect("saved");

        let other =
            r#"{"appearance":"dark","proxy":{"http":"a","extra":1},"startup_page":"images"}"#;
        std::fs::write(&path, other).expect("written");
        let mut settings = Settings::load(&path);
        assert_eq!(settings.http_proxy, "a");
        assert_eq!(settings.startup(), Some(Page::Images));
        "/x/podman".clone_into(&mut settings.podman_path);
        settings.http_proxy.clear();
        settings.save(&path).expect("saved");
        let text = std::fs::read_to_string(&path).expect("read");
        for kept in [
            "\"dark\"",
            "\"extra\": 1",
            "\"/x/podman\"",
            "\"http\": \"\"",
        ] {
            assert!(text.contains(kept), "{kept} missing from {text}");
        }
        assert!(!text.contains("socket_path"), "never set: {text}");
    }

    #[test]
    fn a_file_with_something_else_in_it_is_left_alone() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("settings.json");
        std::fs::write(&path, "not json").expect("written");
        assert!(Settings::default().save(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "not json");
    }

    #[test]
    fn a_proxy_from_before_there_was_a_choice_still_counts() {
        let mut settings = Settings::default();
        assert_eq!(settings.proxy_mode(), ProxyMode::System);
        assert_eq!(settings.socket(), None, "not set");
        "http://p:1".clone_into(&mut settings.http_proxy);
        assert_eq!(settings.proxy_mode(), ProxyMode::Manual);
        "off".clone_into(&mut settings.proxy_mode);
        assert_eq!(settings.proxy_mode(), ProxyMode::Off);
    }
}
