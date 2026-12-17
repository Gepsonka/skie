//! The native side of the `host(name, json)` bridge, shared by JavaScript and WASM extensions.

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard, mpsc::Sender},
};

use serde::Serialize;
use serde_json::{Value, json};
use skie_podman::Client;

use crate::{
    host::{EngineProvider, HostEvent, Level},
    state::Store,
};

/// A container connection registered by a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionInfo {
    pub name: String,
    pub endpoint: String,
    pub status: String,
}

/// A registry an extension suggests (`registry.suggestRegistry`): offered on the Registries page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrySuggestion {
    pub name: String,
    /// The registry host, e.g. `ghcr.io` or `registry.example.com:5000`.
    pub url: String,
}

/// A provider created with `provider.createProvider` (or `register-provider` in WASM).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    /// `not-installed`, `installed`, `configured`, `ready`, `starting`, `started`, `stopping`,
    /// `stopped`, `error` or `unknown`.
    pub status: String,
    /// The extension registered a lifecycle, so Skie can offer start/stop.
    pub can_control: bool,
    pub connections: Vec<ConnectionInfo>,
}

/// Locks a mutex; extensions run on one thread, so poisoning can only follow an earlier panic.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Per-extension state that both the bridge (written from guest calls) and the host (read for
/// listings) see. Everything runs on the host thread; the mutexes only exist because WASM stores
/// must be `Send`.
#[derive(Default)]
pub struct Shared {
    pub registered: Mutex<BTreeSet<String>>,
    pub failure: Mutex<Option<String>>,
    pub providers: Mutex<Vec<ProviderInfo>>,
    pub registries: Mutex<Vec<RegistrySuggestion>>,
    pub status_items: Mutex<BTreeSet<String>>,
}

pub struct Bridge {
    pub extension: String,
    pub events: Sender<HostEvent>,
    pub engine: EngineProvider,
    pub shared: Arc<Shared>,
    pub store: Arc<Mutex<Store>>,
    /// Configuration keys changed through `updateConfiguration`, to be announced by the host once
    /// the current guest call returns (re-entering another extension's context here is unsafe).
    pub pending_config: Arc<Mutex<Vec<String>>>,
}

fn text(args: &Value, key: &str) -> String {
    args.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_owned()
}

fn to_json(v: &impl Serialize) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

impl Bridge {
    /// JSON in, `{"ok": …}` / `{"err": …}` out (the JS prelude's wire format).
    pub fn call(&self, name: &str, args: &str) -> String {
        let args: Value = serde_json::from_str(args).unwrap_or(Value::Null);
        match self.dispatch(name, &args) {
            Ok(v) => json!({ "ok": v }).to_string(),
            Err(e) => json!({ "err": e }).to_string(),
        }
    }

    fn client(&self) -> Result<Client, String> {
        (self.engine)().ok_or_else(|| "Podman is not connected".to_owned())
    }

    fn changed(&self) {
        let _ = self.events.send(HostEvent::Changed);
    }

    fn with_provider<R>(
        &self,
        id: &str,
        f: impl FnOnce(&mut ProviderInfo) -> R,
    ) -> Result<R, String> {
        let mut providers = lock(&self.shared.providers);
        let p = providers
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| format!("unknown provider {id}"))?;
        let out = f(p);
        drop(providers);
        Ok(out)
    }

    pub fn dispatch(&self, name: &str, args: &Value) -> Result<Value, String> {
        let ext = self.extension.clone();
        let err = |e: skie_podman::Error| e.to_string();
        match name {
            "log" => {
                let _ = self.events.send(HostEvent::Log {
                    extension: ext,
                    level: Level::parse(&text(args, "level")),
                    text: text(args, "text"),
                });
                Ok(Value::Null)
            }
            "message" => {
                let _ = self.events.send(HostEvent::Message {
                    extension: ext,
                    level: Level::parse(&text(args, "level")),
                    text: text(args, "text"),
                });
                Ok(Value::Null)
            }
            "registerCommand" => {
                lock(&self.shared.registered).insert(text(args, "id"));
                self.changed();
                Ok(Value::Null)
            }
            "unregisterCommand" => {
                lock(&self.shared.registered).remove(&text(args, "id"));
                self.changed();
                Ok(Value::Null)
            }
            "statusBar" => {
                let id = text(args, "id");
                let visible = args.get("visible").and_then(Value::as_bool).unwrap_or(true);
                if visible {
                    lock(&self.shared.status_items).insert(id.clone());
                }
                let _ = self.events.send(HostEvent::StatusBar {
                    extension: ext,
                    id,
                    text: text(args, "text"),
                    tooltip: text(args, "tooltip"),
                    command: text(args, "command"),
                    visible,
                });
                Ok(Value::Null)
            }
            "trayItem" => {
                let checked = args.get("checked").and_then(Value::as_bool);
                let _ = self.events.send(HostEvent::TrayItem {
                    extension: ext,
                    id: text(args, "id"),
                    label: text(args, "label"),
                    enabled: args.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                    checked,
                    command: text(args, "command"),
                    visible: args.get("visible").and_then(Value::as_bool).unwrap_or(true),
                });
                Ok(Value::Null)
            }
            "openExternal" => {
                let _ = self.events.send(HostEvent::OpenExternal {
                    uri: text(args, "uri"),
                });
                Ok(Value::Null)
            }
            "activationFailed" | "commandFailed" => {
                *lock(&self.shared.failure) = Some(text(args, "message"));
                Ok(Value::Null)
            }
            "getConfiguration" => Ok(lock(&self.store).get(&text(args, "key"))),
            "updateConfiguration" => {
                let key = text(args, "key");
                let value = args.get("value").cloned().unwrap_or(Value::Null);
                lock(&self.store).set(&key, value)?;
                lock(&self.pending_config).push(key);
                Ok(Value::Null)
            }
            "registerProvider" => {
                let id = text(args, "id");
                if id.is_empty() {
                    return Err("a provider needs an id".into());
                }
                let status = match text(args, "status") {
                    s if s.is_empty() => "unknown".to_owned(),
                    s => s,
                };
                let mut providers = lock(&self.shared.providers);
                providers.retain(|p| p.id != id);
                providers.push(ProviderInfo {
                    id,
                    name: text(args, "name"),
                    status,
                    can_control: false,
                    connections: Vec::new(),
                });
                drop(providers);
                self.changed();
                Ok(Value::Null)
            }
            "updateProviderStatus" => {
                self.with_provider(&text(args, "id"), |p| p.status = text(args, "status"))?;
                self.changed();
                Ok(Value::Null)
            }
            "registerConnection" => {
                let conn = ConnectionInfo {
                    name: text(args, "name"),
                    endpoint: text(args, "endpoint"),
                    status: text(args, "status"),
                };
                self.with_provider(&text(args, "provider"), |p| {
                    p.connections.retain(|c| c.name != conn.name);
                    p.connections.push(conn);
                })?;
                self.changed();
                Ok(Value::Null)
            }
            "registerLifecycle" => {
                self.with_provider(&text(args, "provider"), |p| p.can_control = true)?;
                self.changed();
                Ok(Value::Null)
            }
            "suggestRegistry" => {
                let url = text(args, "url").trim().to_owned();
                // A host (with an optional port), not a URL: credentials are keyed by host.
                if url.is_empty() || url.contains(char::is_whitespace) || url.contains("://") {
                    return Err(format!("not a registry host: {url:?}"));
                }
                let name = match text(args, "name") {
                    n if n.trim().is_empty() => url.clone(),
                    n => n,
                };
                let mut registries = lock(&self.shared.registries);
                registries.retain(|r| r.url != url);
                registries.push(RegistrySuggestion { name, url });
                drop(registries);
                self.changed();
                Ok(Value::Null)
            }
            "removeRegistrySuggestion" => {
                let url = text(args, "url");
                lock(&self.shared.registries).retain(|r| r.url != url);
                self.changed();
                Ok(Value::Null)
            }
            "disposeProvider" => {
                let id = text(args, "id");
                lock(&self.shared.providers).retain(|p| p.id != id);
                self.changed();
                Ok(Value::Null)
            }
            "listContainers" => self
                .client()?
                .containers()
                .map(|v| to_json(&v))
                .map_err(err),
            "listImages" => self.client()?.images().map(|v| to_json(&v)).map_err(err),
            "listPods" => self.client()?.pods().map(|v| to_json(&v)).map_err(err),
            "listVolumes" => self.client()?.volumes().map(|v| to_json(&v)).map_err(err),
            "listNetworks" => self.client()?.networks().map(|v| to_json(&v)).map_err(err),
            "startContainer" => self
                .client()?
                .start_container(&text(args, "id"))
                .map(|()| Value::Null)
                .map_err(err),
            "stopContainer" => self
                .client()?
                .stop_container(&text(args, "id"))
                .map(|()| Value::Null)
                .map_err(err),
            "restartContainer" => self
                .client()?
                .restart_container(&text(args, "id"))
                .map(|()| Value::Null)
                .map_err(err),
            "deleteContainer" => self
                .client()?
                .remove_container(&text(args, "id"), true)
                .map(|()| Value::Null)
                .map_err(err),
            "pullImage" => self
                .client()?
                .pull_image(&text(args, "reference"))
                .map(|()| Value::Null)
                .map_err(err),
            other => Err(format!("unknown host call {other}")),
        }
    }
}

/// Lets WASM extensions use the same dispatcher.
pub struct WasmBridge(pub Bridge);

impl skie_wasm::HostApi for WasmBridge {
    fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        self.0.dispatch(name, &args)
    }
}
