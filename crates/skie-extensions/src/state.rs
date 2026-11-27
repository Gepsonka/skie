//! Persisted extension state: which extensions are disabled and the configuration values.
//!
//! Stored as `.skie-state.json` next to the extension folders. Writes are atomic (temp + rename).

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manifest::ConfigProperty;

pub const STATE_FILE: &str = ".skie-state.json";

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Persisted {
    disabled: BTreeSet<String>,
    config: BTreeMap<String, Value>,
}

struct SchemaEntry {
    extension: String,
    property: ConfigProperty,
}

pub struct Store {
    path: PathBuf,
    data: Persisted,
    schema: BTreeMap<String, SchemaEntry>,
}

impl Store {
    /// Loads `<dir>/.skie-state.json`; a missing or unreadable file starts empty.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(STATE_FILE);
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Self {
            path,
            data,
            schema: BTreeMap::new(),
        }
    }

    fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))
    }

    pub fn is_disabled(&self, id: &str) -> bool {
        self.data.disabled.contains(id)
    }

    pub fn set_disabled(&mut self, id: &str, disabled: bool) -> Result<(), String> {
        if disabled {
            self.data.disabled.insert(id.to_owned());
        } else {
            self.data.disabled.remove(id);
        }
        self.save()
    }

    pub fn register_schema(&mut self, extension: &str, key: &str, property: &ConfigProperty) {
        self.schema.insert(
            key.to_owned(),
            SchemaEntry {
                extension: extension.to_owned(),
                property: property.clone(),
            },
        );
    }

    pub fn unregister_schema(&mut self, extension: &str) {
        self.schema.retain(|_, e| e.extension != extension);
    }

    /// The explicitly set value, else the schema default, else `null`.
    pub fn get(&self, key: &str) -> Value {
        self.explicit(key)
            .or_else(|| self.schema.get(key).map(|e| e.property.default.clone()))
            .unwrap_or(Value::Null)
    }

    /// The value the user (or an extension) set, ignoring defaults.
    pub fn explicit(&self, key: &str) -> Option<Value> {
        self.data.config.get(key).cloned()
    }

    /// Validates against the schema (when the key has one) and persists. `null` resets to default.
    pub fn set(&mut self, key: &str, value: Value) -> Result<(), String> {
        if value.is_null() {
            self.data.config.remove(key);
        } else {
            if let Some(entry) = self.schema.get(key) {
                entry
                    .property
                    .validate(&value)
                    .map_err(|e| format!("{key}: {e}"))?;
            }
            self.data.config.insert(key.to_owned(), value);
        }
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skie-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn disabled_set_and_config_survive_a_restart() {
        let dir = tmp("persist");
        let prop: ConfigProperty =
            serde_json::from_str(r#"{"type":"integer","default":3,"minimum":1}"#).unwrap();
        let mut s = Store::load(&dir);
        s.register_schema("a.b", "a.count", &prop);
        assert_eq!(s.get("a.count"), Value::from(3));
        s.set("a.count", Value::from(7)).unwrap();
        s.set_disabled("a.b", true).unwrap();

        let mut again = Store::load(&dir);
        again.register_schema("a.b", "a.count", &prop);
        assert!(again.is_disabled("a.b"));
        assert_eq!(again.get("a.count"), Value::from(7));
        again.set("a.count", Value::Null).unwrap();
        assert_eq!(again.get("a.count"), Value::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_values_are_rejected_and_not_saved() {
        let dir = tmp("invalid");
        let prop: ConfigProperty =
            serde_json::from_str(r#"{"type":"integer","default":3,"minimum":1}"#).unwrap();
        let mut s = Store::load(&dir);
        s.register_schema("a.b", "a.count", &prop);
        assert!(s.set("a.count", Value::from(0)).is_err());
        assert!(s.set("a.count", Value::from("x")).is_err());
        assert_eq!(s.get("a.count"), Value::from(3));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_corrupt_state_file_starts_empty() {
        let dir = tmp("corrupt");
        std::fs::write(dir.join(STATE_FILE), "{ nope").unwrap();
        let s = Store::load(&dir);
        assert!(!s.is_disabled("x"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
