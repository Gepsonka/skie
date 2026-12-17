//! Privacy preferences, stored as `~/.skie/privacy.json`. Everything defaults to **off**.
//!
//! Environment overrides (handy for CI and testing): `SKIE_CHECK_UPDATES=1|0`,
//! `SKIE_AUTO_UPDATE=1|0`, `SKIE_CRASH_REPORTS=1|0`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Ask GitHub's releases API whether a newer Skie exists (once at startup, then daily).
    pub check_updates: bool,
    /// When a newer release is found, download it in the background, verify its signature and
    /// offer "Restart to update" (see [`crate::autoupdate`]). Needs `check_updates`.
    pub auto_update: bool,
    /// Offer crash reports for upload. Reports are *always* written locally; this only
    /// controls whether a (future) uploader may be used. Currently a stub: nothing is sent.
    pub crash_reports: bool,
}

impl Prefs {
    #[must_use]
    pub fn path() -> PathBuf {
        crate::data_dir().join("privacy.json")
    }

    /// Loads preferences, applying environment overrides. Missing or malformed files yield
    /// the all-off defaults.
    #[must_use]
    pub fn load() -> Self {
        let mut prefs = Self::load_from(&Self::path());
        if let Some(v) = env_flag("SKIE_CHECK_UPDATES") {
            prefs.check_updates = v;
        }
        if let Some(v) = env_flag("SKIE_AUTO_UPDATE") {
            prefs.auto_update = v;
        }
        if let Some(v) = env_flag("SKIE_CRASH_REPORTS") {
            prefs.crash_reports = v;
        }
        prefs
    }

    #[must_use]
    pub fn load_from(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Writes the preferences to their default location.
    ///
    /// # Errors
    ///
    /// As for [`Self::save_to`].
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    /// Writes the preferences as pretty JSON to `path`, creating its directory.
    ///
    /// # Errors
    ///
    /// Fails if the directory cannot be created or the file cannot be written.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }
}

fn env_flag(name: &str) -> Option<bool> {
    match std::env::var(name)
        .ok()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_off_and_roundtrip() {
        assert_eq!(
            Prefs::default(),
            Prefs {
                check_updates: false,
                auto_update: false,
                crash_reports: false
            }
        );
        let dir = std::env::temp_dir().join(format!("skie-prefs-{}", std::process::id()));
        let path = dir.join("privacy.json");
        let prefs = Prefs {
            check_updates: true,
            auto_update: true,
            crash_reports: false,
        };
        prefs.save_to(&path).unwrap();
        assert_eq!(Prefs::load_from(&path), prefs);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Prefs::load_from(&path), Prefs::default());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn partial_files_fill_defaults() {
        let parsed: Prefs = serde_json::from_str(r#"{"check_updates": true}"#).unwrap();
        assert!(parsed.check_updates && !parsed.auto_update && !parsed.crash_reports);
    }
}
