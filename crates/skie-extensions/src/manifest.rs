//! `package.json` parsing, compatible with the fields Podman Desktop extensions declare.

use std::path::{Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub name: String,
    pub publisher: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    pub version: String,
    pub description: String,
    pub main: String,
    pub contributes: Contributes,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Contributes {
    pub commands: Vec<CommandContribution>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CommandContribution {
    pub command: String,
    pub title: String,
}

impl Manifest {
    pub fn read(dir: &Path) -> Result<Self, String> {
        let path = dir.join("package.json");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let m: Manifest =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if m.name.is_empty() {
            return Err(format!("{}: missing \"name\"", path.display()));
        }
        if m.main.is_empty() {
            return Err(format!("{}: missing \"main\"", path.display()));
        }
        Ok(m)
    }

    /// `publisher.name`, or just `name` without a publisher.
    pub fn id(&self) -> String {
        if self.publisher.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.publisher, self.name)
        }
    }

    pub fn title(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }

    pub fn main_path(&self, dir: &Path) -> PathBuf {
        dir.join(self.main.trim_start_matches("./"))
    }
}
