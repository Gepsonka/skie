//! Shared extension-service registrations and deferred work.
//!
//! Credential-bearing values live here, outside `Shared` and the UI snapshot. Nothing in this
//! module derives `Debug`: access tokens and registry secrets must not be logged accidentally.

use std::collections::{HashMap, VecDeque};

use std::sync::{Arc, Mutex};

use serde_json::Value;
use skie_podman::registry::{RegistryAuth, normalize_registry, registry_of};

use crate::bridge::lock;

/// The registry logins that running extensions provide, with their secrets. It stays up to date,
/// and reading it never waits for an extension.
#[derive(Clone, Default)]
pub struct RegistryLogins(pub(crate) Arc<Mutex<Services>>);

impl RegistryLogins {
    /// The login for `registry`, if an extension provides one.
    #[must_use]
    pub fn auth_for(&self, registry: &str) -> Option<RegistryAuth> {
        lock(&self.0).auth_for(&normalize_registry(registry))
    }

    /// The login for the registry an image reference points at.
    #[must_use]
    pub fn auth_for_reference(&self, reference: &str) -> Option<RegistryAuth> {
        self.auth_for(&registry_of(reference))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    Authentication,
    Registry,
}

#[derive(Clone)]
pub struct ProviderRegistration {
    pub(crate) owner: String,
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: ProviderKind,
    pub(crate) generation: u64,
}

#[derive(Clone, Default)]
pub struct GetSessionOptions {
    pub(crate) create_if_none: bool,
    pub(crate) force_new_session: bool,
    pub(crate) silent: bool,
}

impl GetSessionOptions {
    pub(crate) fn parse(value: &Value) -> Result<Self, String> {
        let object = match value {
            Value::Null => return Ok(Self::default()),
            Value::Object(object) => object,
            _ => return Err("authentication options must be an object".to_owned()),
        };
        let flag = |name: &str| -> Result<bool, String> {
            match object.get(name) {
                None | Some(Value::Null) => Ok(false),
                Some(Value::Bool(value)) => Ok(*value),
                _ => Err(format!("authentication option {name} must be a boolean")),
            }
        };
        let force_new_session = match object.get("forceNewSession") {
            None | Some(Value::Null | Value::Bool(false)) => false,
            Some(Value::Bool(true) | Value::Object(_)) => true,
            _ => {
                return Err(
                    "authentication option forceNewSession must be a boolean or object".to_owned(),
                );
            }
        };
        let options = Self {
            create_if_none: flag("createIfNone")?,
            force_new_session,
            silent: flag("silent")?,
        };
        // Skie has no account picker or persisted account preference to clear.
        let _clear_session_preference = flag("clearSessionPreference")?;
        if options.silent && (options.create_if_none || options.force_new_session) {
            return Err(
                "silent cannot be combined with createIfNone or forceNewSession".to_owned(),
            );
        }
        Ok(options)
    }
}

#[derive(Clone)]
pub enum RequestCaller {
    Extension(String),
    Native,
}

pub enum RequestKind {
    GetSession {
        scopes: Vec<String>,
        options: GetSessionOptions,
    },
    CreateRegistry {
        options: Value,
    },
}

pub struct ServiceRequest {
    pub(crate) id: u64,
    pub(crate) caller: RequestCaller,
    pub(crate) provider: ProviderRegistration,
    pub(crate) kind: RequestKind,
}

pub enum RegistryChangeKind {
    Register,
    Update,
    Unregister,
}

pub enum Work {
    Call(ServiceRequest),
    ProviderReply {
        id: u64,
        provider: ProviderRegistration,
        result: Result<Value, String>,
    },
    AuthenticationChanged {
        provider: ProviderRegistration,
    },
    RegistryChanged {
        kind: RegistryChangeKind,
        registry: Value,
    },
}

struct RegistryRecord {
    owner: String,
    value: Value,
}

#[derive(Default)]
pub struct Services {
    auth_providers: HashMap<String, ProviderRegistration>,
    registry_providers: HashMap<String, ProviderRegistration>,
    registries: Vec<RegistryRecord>,
    next_id: u64,
    work: VecDeque<Work>,
}

impl Services {
    /// The first login that was registered for `registry` (a normalized one).
    fn auth_for(&self, registry: &str) -> Option<RegistryAuth> {
        self.registries.iter().find_map(|record| {
            let server = normalize_registry(string(&record.value, "serverUrl")?);
            let username = string(&record.value, "username")?;
            let secret = string(&record.value, "secret")?;
            (server == registry && !username.is_empty() && !secret.is_empty()).then(|| {
                RegistryAuth {
                    registry: server,
                    username: username.to_owned(),
                    password: secret.to_owned(),
                }
            })
        })
    }

    /// The registry and user of each login `owner` provides.
    pub(crate) fn logins_of(&self, owner: &str) -> Vec<(String, String)> {
        self.registries
            .iter()
            .filter(|record| record.owner == owner)
            .filter_map(|record| {
                Some((
                    normalize_registry(string(&record.value, "serverUrl")?),
                    string(&record.value, "username")?.to_owned(),
                ))
            })
            .collect()
    }

    /// The names of `owner`'s registry providers, sorted.
    pub(crate) fn registry_providers_of(&self, owner: &str) -> Vec<String> {
        let mut names: Vec<String> = self
            .registry_providers
            .values()
            .filter(|provider| provider.owner == owner)
            .map(|provider| provider.id.clone())
            .collect();
        names.sort();
        names
    }

    fn id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    pub(crate) fn register_auth(
        &mut self,
        owner: &str,
        id: String,
        label: String,
    ) -> Result<(), String> {
        if self.auth_providers.contains_key(&id) {
            return Err(format!(
                "authentication provider {id} is already registered"
            ));
        }
        let generation = self.id();
        self.auth_providers.insert(
            id.clone(),
            ProviderRegistration {
                owner: owner.to_owned(),
                id,
                label,
                kind: ProviderKind::Authentication,
                generation,
            },
        );
        Ok(())
    }

    pub(crate) fn unregister_auth(&mut self, owner: &str, id: &str) {
        if self
            .auth_providers
            .get(id)
            .is_some_and(|provider| provider.owner == owner)
        {
            self.auth_providers.remove(id);
        }
    }

    pub(crate) fn register_registry_provider(
        &mut self,
        owner: &str,
        name: String,
    ) -> Result<(), String> {
        if self.registry_providers.contains_key(&name) {
            return Err(format!("registry provider {name} is already registered"));
        }
        let generation = self.id();
        self.registry_providers.insert(
            name.clone(),
            ProviderRegistration {
                owner: owner.to_owned(),
                id: name.clone(),
                label: name,
                kind: ProviderKind::Registry,
                generation,
            },
        );
        Ok(())
    }

    pub(crate) fn unregister_registry_provider(&mut self, owner: &str, name: &str) {
        if self
            .registry_providers
            .get(name)
            .is_some_and(|provider| provider.owner == owner)
        {
            self.registry_providers.remove(name);
        }
    }

    pub(crate) fn request_session(
        &mut self,
        caller: String,
        provider_id: &str,
        scopes: Vec<String>,
        options: GetSessionOptions,
    ) -> Result<u64, String> {
        let provider = self
            .auth_providers
            .get(provider_id)
            .cloned()
            .ok_or_else(|| format!("authentication provider {provider_id} is not registered"))?;
        let id = self.id();
        self.work.push_back(Work::Call(ServiceRequest {
            id,
            caller: RequestCaller::Extension(caller),
            provider,
            kind: RequestKind::GetSession { scopes, options },
        }));
        Ok(id)
    }

    pub(crate) fn create_registry(
        &mut self,
        provider_name: &str,
        options: Value,
    ) -> Result<u64, String> {
        validate_registry_options(&options)?;
        let provider = self
            .registry_providers
            .get(provider_name)
            .cloned()
            .ok_or_else(|| format!("registry provider {provider_name} is not registered"))?;
        let id = self.id();
        self.work.push_back(Work::Call(ServiceRequest {
            id,
            caller: RequestCaller::Native,
            provider,
            kind: RequestKind::CreateRegistry { options },
        }));
        Ok(id)
    }

    pub(crate) fn complete_provider(
        &mut self,
        id: u64,
        owner: &str,
        provider_id: &str,
        kind: ProviderKind,
        result: Result<Value, String>,
    ) {
        let providers = match kind {
            ProviderKind::Authentication => &self.auth_providers,
            ProviderKind::Registry => &self.registry_providers,
        };
        let Some(provider) = providers.get(provider_id).cloned() else {
            return;
        };
        if provider.owner == owner {
            self.work.push_back(Work::ProviderReply {
                id,
                provider,
                result,
            });
        }
    }

    pub(crate) fn authentication_changed(&mut self, owner: &str, provider_id: &str) {
        if let Some(provider) = self.auth_providers.get(provider_id).cloned()
            && provider.owner == owner
        {
            self.work
                .push_back(Work::AuthenticationChanged { provider });
        }
    }

    pub(crate) fn register_registry(&mut self, owner: &str, value: Value) -> Result<bool, String> {
        validate_registry(&value)?;
        if let Some(index) = self.registries.iter().position(|record| {
            same_string(&record.value, &value, "source")
                && same_string(&record.value, &value, "serverUrl")
                && same_string(&record.value, &value, "username")
        }) {
            if let Some(record) = self.registries.get_mut(index)
                && record.owner == owner
                && record.value != value
            {
                record.value = value.clone();
                self.work.push_back(Work::RegistryChanged {
                    kind: RegistryChangeKind::Update,
                    registry: value,
                });
                return Ok(true);
            }
            return Ok(false);
        }
        self.registries.push(RegistryRecord {
            owner: owner.to_owned(),
            value: value.clone(),
        });
        self.work.push_back(Work::RegistryChanged {
            kind: RegistryChangeKind::Register,
            registry: value,
        });
        Ok(true)
    }

    pub(crate) fn unregister_registry(
        &mut self,
        owner: &str,
        source: &str,
        server_url: &str,
        username: &str,
    ) -> bool {
        let Some(index) = self.registries.iter().position(|record| {
            record.owner == owner
                && string(&record.value, "source") == Some(source)
                && string(&record.value, "serverUrl") == Some(server_url)
                && string(&record.value, "username") == Some(username)
        }) else {
            return false;
        };
        let record = self.registries.remove(index);
        self.work.push_back(Work::RegistryChanged {
            kind: RegistryChangeKind::Unregister,
            registry: record.value,
        });
        true
    }

    pub(crate) fn remove_owner(&mut self, owner: &str) {
        self.auth_providers
            .retain(|_, provider| provider.owner != owner);
        self.registry_providers
            .retain(|_, provider| provider.owner != owner);
        let mut index = 0;
        while index < self.registries.len() {
            if self
                .registries
                .get(index)
                .is_some_and(|record| record.owner == owner)
            {
                let record = self.registries.remove(index);
                self.work.push_back(Work::RegistryChanged {
                    kind: RegistryChangeKind::Unregister,
                    registry: record.value,
                });
            } else {
                index += 1;
            }
        }
    }

    pub(crate) fn cancel_caller(&mut self, owner: &str) {
        self.work.retain(|work| {
            !matches!(
                work,
                Work::Call(ServiceRequest {
                    caller: RequestCaller::Extension(caller),
                    ..
                }) if caller == owner
            )
        });
    }

    pub(crate) fn cancel_request(&mut self, id: u64) {
        self.work.retain(|work| {
            !matches!(work, Work::Call(request) if request.id == id)
                && !matches!(work, Work::ProviderReply { id: reply_id, .. } if *reply_id == id)
        });
    }

    pub(crate) fn pop_work(&mut self) -> Option<Work> {
        self.work.pop_front()
    }

    pub(crate) fn provider_is_current(&self, provider: &ProviderRegistration) -> bool {
        let providers = match provider.kind {
            ProviderKind::Authentication => &self.auth_providers,
            ProviderKind::Registry => &self.registry_providers,
        };
        providers.get(&provider.id).is_some_and(|current| {
            current.owner == provider.owner && current.generation == provider.generation
        })
    }
}

fn string<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn same_string(left: &Value, right: &Value, key: &str) -> bool {
    string(left, key).is_some_and(|value| Some(value) == string(right, key))
}

fn validate_registry_options(value: &Value) -> Result<(), String> {
    for key in ["serverUrl", "username", "secret"] {
        if string(value, key).is_none() {
            return Err(format!("registry option {key} must be a string"));
        }
    }
    Ok(())
}

pub fn validate_registry(value: &Value) -> Result<(), String> {
    validate_registry_options(value)?;
    if string(value, "source").is_none() {
        return Err("registry source must be a string".to_owned());
    }
    Ok(())
}
