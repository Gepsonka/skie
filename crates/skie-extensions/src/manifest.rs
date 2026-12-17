//! `package.json` parsing, compatible with the fields Podman Desktop extensions declare.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer};
use serde_json::Value;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Manifest {
    pub name: String,
    pub publisher: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    pub version: String,
    pub description: String,
    /// `CommonJS` entry point of a JavaScript extension.
    pub main: String,
    /// Component-model `.wasm` file of a WASM extension (instead of `main`).
    pub wasm: String,
    pub contributes: Contributes,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Contributes {
    pub commands: Vec<CommandContribution>,
    /// Podman Desktop allows one section object or an array of them.
    #[serde(deserialize_with = "one_or_many")]
    pub configuration: Vec<ConfigSection>,
    /// Menu id (`dashboard/container`, `dashboard/image`) -> entries.
    pub menus: BTreeMap<String, Vec<MenuContribution>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CommandContribution {
    pub command: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct MenuContribution {
    pub command: String,
    /// Overrides the command's own title in this menu.
    pub title: String,
    /// A `when` clause (see [`crate::when`]); the entry is shown only where it holds. Empty means
    /// always.
    pub when: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ConfigSection {
    pub title: String,
    pub properties: BTreeMap<String, ConfigProperty>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct ConfigProperty {
    /// `"string" | "number" | "integer" | "boolean"` (other types are shown read-only).
    #[serde(rename = "type")]
    pub kind: Value,
    pub default: Value,
    pub description: String,
    #[serde(rename = "markdownDescription")]
    pub markdown_description: String,
    #[serde(rename = "enum")]
    pub choices: Vec<Value>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub hidden: bool,
}

impl ConfigProperty {
    pub fn kind_name(&self) -> &str {
        match &self.kind {
            Value::String(s) => s,
            Value::Array(a) => a.first().and_then(Value::as_str).unwrap_or(""),
            _ => "",
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        if self.description.is_empty() {
            &self.markdown_description
        } else {
            &self.description
        }
    }

    /// Checks `value` against this property's type, enum and range.
    ///
    /// # Errors
    ///
    /// Describes the first violation: wrong JSON type, a non-integral `integer`, a value not in
    /// the `enum`, or a number outside `minimum`/`maximum`.
    pub fn validate(&self, value: &Value) -> Result<(), String> {
        let kind = self.kind_name();
        match (kind, value) {
            ("boolean", Value::Bool(_))
            | ("string", Value::String(_))
            | ("number", Value::Number(_))
            // No declared type: anything goes.
            | ("", _) => {}
            ("integer", Value::Number(n)) => {
                if n.as_i64().is_none() && n.as_f64().is_none_or(|f| f.fract() != 0.0) {
                    return Err(format!("{value} is not an integer"));
                }
            }
            (kind, v) => return Err(format!("expected a {kind}, got {v}")),
        }
        if !self.choices.is_empty() && !self.choices.contains(value) {
            return Err(format!("{value} is not one of the allowed values"));
        }
        if let Some(n) = value.as_f64() {
            if let Some(min) = self.minimum
                && n < min
            {
                return Err(format!("{n} is below the minimum {min}"));
            }
            if let Some(max) = self.maximum
                && n > max
            {
                return Err(format!("{n} is above the maximum {max}"));
            }
        }
        Ok(())
    }
}

fn one_or_many<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<ConfigSection>, D::Error> {
    let value = Value::deserialize(d)?;
    let items = match value {
        Value::Null => return Ok(Vec::new()),
        Value::Array(items) => items,
        other => vec![other],
    };
    items
        .into_iter()
        .map(|v| serde_json::from_value(v).map_err(serde::de::Error::custom))
        .collect()
}

/// How an extension's code is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    JavaScript,
    Wasm,
}

impl Manifest {
    /// Reads and checks `dir/package.json`.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be read or parsed, has no `name`, or declares neither or both
    /// of `main` and `wasm`.
    pub fn read(dir: &Path) -> Result<Self, String> {
        let path = dir.join("package.json");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let m: Self =
            serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        if m.name.is_empty() {
            return Err(format!("{}: missing \"name\"", path.display()));
        }
        match (m.main.is_empty(), m.wasm.is_empty()) {
            (true, true) => Err(format!(
                "{}: missing \"main\" (JavaScript) or \"wasm\" (component)",
                path.display()
            )),
            (false, false) => Err(format!(
                "{}: declare either \"main\" or \"wasm\", not both",
                path.display()
            )),
            _ => Ok(m),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> Kind {
        if self.wasm.is_empty() {
            Kind::JavaScript
        } else {
            Kind::Wasm
        }
    }

    /// `publisher.name`, or just `name` without a publisher.
    #[must_use]
    pub fn id(&self) -> String {
        if self.publisher.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.publisher, self.name)
        }
    }

    #[must_use]
    pub fn title(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }

    /// The file that holds the extension's code (`main` or `wasm`).
    #[must_use]
    pub fn entry_path(&self, dir: &Path) -> PathBuf {
        let entry = if self.wasm.is_empty() {
            &self.main
        } else {
            &self.wasm
        };
        dir.join(entry.trim_start_matches("./"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Manifest {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn configuration_accepts_an_object_or_an_array() {
        let one = parse(
            r#"{"contributes":{"configuration":{"title":"A","properties":{"a.b":{"type":"string","default":"x"}}}}}"#,
        );
        assert_eq!(one.contributes.configuration.len(), 1);
        let many = parse(
            r#"{"contributes":{"configuration":[{"title":"A","properties":{}},{"title":"B","properties":{}}]}}"#,
        );
        assert_eq!(many.contributes.configuration.len(), 2);
        assert!(parse("{}").contributes.configuration.is_empty());
    }

    #[test]
    fn property_validation() {
        let p = |json: &str| serde_json::from_str::<ConfigProperty>(json).unwrap();
        let int = p(r#"{"type":"integer","minimum":1,"maximum":10}"#);
        assert!(int.validate(&Value::from(5)).is_ok());
        assert!(int.validate(&Value::from(0)).is_err());
        assert!(int.validate(&Value::from(11)).is_err());
        assert!(int.validate(&Value::from(2.5)).is_err());
        assert!(int.validate(&Value::from("5")).is_err());
        let choice = p(r#"{"type":"string","enum":["a","b"]}"#);
        assert!(choice.validate(&Value::from("a")).is_ok());
        assert!(choice.validate(&Value::from("c")).is_err());
        let b = p(r#"{"type":"boolean"}"#);
        assert!(b.validate(&Value::Bool(true)).is_ok());
        assert!(b.validate(&Value::from("true")).is_err());
    }

    #[test]
    fn entry_kind_is_main_xor_wasm() {
        let dir = std::env::temp_dir().join(format!("skie-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |json: &str| std::fs::write(dir.join("package.json"), json).unwrap();
        write(r#"{"name":"a","main":"./x.js"}"#);
        assert_eq!(Manifest::read(&dir).unwrap().kind(), Kind::JavaScript);
        write(r#"{"name":"a","wasm":"./x.wasm"}"#);
        let m = Manifest::read(&dir).unwrap();
        assert_eq!(m.kind(), Kind::Wasm);
        assert_eq!(m.entry_path(&dir), dir.join("x.wasm"));
        write(r#"{"name":"a"}"#);
        assert!(Manifest::read(&dir).is_err());
        write(r#"{"name":"a","main":"x.js","wasm":"x.wasm"}"#);
        assert!(Manifest::read(&dir).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
