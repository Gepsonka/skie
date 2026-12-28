//! What a front end shows of the extensions: their entries for its menus, their providers and
//! registries, and settings as text the user can edit. Pure functions over
//! [`ExtensionHost::list`](crate::ExtensionHost::list).

use serde_json::Value;

use crate::bridge::ProviderInfo;
use crate::host::{ConfigKind, ExtensionInfo, MenuInfo};
use crate::services::ImageChecker;
use crate::when::Context;

/// A registry suggested by a running extension, and which extension that was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestedRegistry {
    /// The extension's display name.
    pub extension: String,
    pub name: String,
    pub url: String,
}

/// A registry login that a running extension provides. Its secret is only in
/// [`RegistryLogins`](crate::RegistryLogins).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvidedLogin {
    /// The extension's display name.
    pub extension: String,
    pub registry: String,
    pub username: String,
}

/// A running extension that can log in to registries and keep the logins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryProvider {
    /// The extension's display name.
    pub extension: String,
    /// What [`log_in`](crate::ExtensionHost::log_in) knows it by.
    pub name: String,
}

fn running(list: &[ExtensionInfo]) -> impl Iterator<Item = &ExtensionInfo> {
    list.iter().filter(|extension| extension.is_active())
}

/// Registries the running extensions suggest, sorted by name, without duplicate hosts.
#[must_use]
pub fn suggested_registries(list: &[ExtensionInfo]) -> Vec<SuggestedRegistry> {
    let mut out: Vec<SuggestedRegistry> = Vec::new();
    for extension in running(list) {
        for registry in &extension.registries {
            if !out.iter().any(|known| known.url == registry.url) {
                out.push(SuggestedRegistry {
                    extension: extension.name.clone(),
                    name: registry.name.clone(),
                    url: registry.url.clone(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What the running extensions check images with, sorted by name.
#[must_use]
pub fn image_checkers(list: &[ExtensionInfo]) -> Vec<ImageChecker> {
    let mut out: Vec<ImageChecker> = running(list)
        .flat_map(|extension| extension.image_checkers.iter().cloned())
        .collect();
    out.sort_by(|a, b| a.label.cmp(&b.label));
    out
}

/// The registry logins that running extensions provide, sorted by registry.
#[must_use]
pub fn provided_logins(list: &[ExtensionInfo]) -> Vec<ProvidedLogin> {
    let mut out: Vec<ProvidedLogin> = running(list)
        .flat_map(|extension| {
            extension
                .registry_logins
                .iter()
                .map(|(registry, username)| ProvidedLogin {
                    extension: extension.name.clone(),
                    registry: registry.clone(),
                    username: username.clone(),
                })
        })
        .collect();
    out.sort_by(|a, b| a.registry.cmp(&b.registry));
    out
}

/// Which running extensions can log in to registries.
#[must_use]
pub fn registry_providers(list: &[ExtensionInfo]) -> Vec<RegistryProvider> {
    running(list)
        .flat_map(|extension| {
            extension
                .registry_providers
                .iter()
                .map(|name| RegistryProvider {
                    extension: extension.name.clone(),
                    name: name.clone(),
                })
        })
        .collect()
}

/// Menu entries contributed to `menu` by running extensions: `(extension id, entry)`.
///
/// `context` describes the row the entries would act on (see
/// [`menu_context`](crate::when::menu_context)); entries whose `when` clause does not hold for
/// it are left out.
#[must_use]
pub fn menu_items(
    list: &[ExtensionInfo],
    menu: &str,
    context: &Context,
) -> Vec<(String, MenuInfo)> {
    running(list)
        .flat_map(|extension| {
            extension
                .menus
                .iter()
                .filter(|entry| entry.menu == menu && entry.is_visible(context))
                .map(|entry| (extension.id.clone(), entry.clone()))
        })
        .collect()
}

/// Providers registered by running extensions: `(extension id, provider)`.
#[must_use]
pub fn providers(list: &[ExtensionInfo]) -> Vec<(String, ProviderInfo)> {
    running(list)
        .flat_map(|extension| {
            extension
                .providers
                .iter()
                .map(|provider| (extension.id.clone(), provider.clone()))
        })
        .collect()
}

/// A setting's value as text; empty for one that is not set.
#[must_use]
pub fn setting_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// What the user typed as a value of a setting's type. Empty text resets it to its default.
///
/// # Errors
///
/// When a number is wanted and the text is not one.
pub fn parse_setting(kind: ConfigKind, text: &str) -> Result<Value, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Value::Null);
    }
    match kind {
        ConfigKind::Integer => text
            .parse::<i64>()
            .map(Value::from)
            .map_err(|_err| format!("“{text}” is not a whole number")),
        ConfigKind::Number => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| format!("“{text}” is not a number")),
        _ => Ok(Value::String(text.to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{parse_setting, setting_text};
    use crate::host::ConfigKind;

    #[test]
    fn settings_go_to_text_and_back() {
        for (kind, value) in [
            (ConfigKind::Integer, json!(8)),
            (ConfigKind::Number, json!(1.5)),
            (ConfigKind::String, json!("a b")),
        ] {
            assert_eq!(parse_setting(kind, &setting_text(&value)), Ok(value));
        }
        assert_eq!(parse_setting(ConfigKind::Integer, "  "), Ok(Value::Null));
        assert!(parse_setting(ConfigKind::Integer, "1.5").is_err());
        assert!(parse_setting(ConfigKind::Number, "NaN").is_err());
    }
}
