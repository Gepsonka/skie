//! WASM extension host for Skie.
//!
//! WASM extensions are WebAssembly *components* implementing the `extension` world declared in
//! `wit/extension.wit`. The host API mirrors the JavaScript subset in `skie-extensions`
//! (commands, messages, status bar, tray items, engine calls, configuration, providers).
//!
//! The embedder implements [`HostApi`], a single `call(name, json)` entry point that is the same
//! bridge the JS host uses, so both kinds of extension share one dispatcher. Every call into guest
//! code runs with a fuel budget and a memory cap, so a runaway extension cannot hang the app.

use std::path::Path;

use serde_json::{Value, json};
use wasmtime::{
    Config, Engine, Store, StoreLimits, StoreLimitsBuilder,
    component::{Component, HasSelf, Linker, ResourceTable},
};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

mod bindings {
    wasmtime::component::bindgen!({
        world: "skie:extension/extension@0.2.0",
        path: "wit",
    });
}

mod service_bindings {
    wasmtime::component::bindgen!({
        world: "skie:extension-services/extension@0.3.0",
        path: "wit-services",
    });
}

use bindings::skie::extension::{
    engine as wit_engine, host as wit_host, types as wit_types,
    types::{Level, StatusItem, TrayItem},
};
use service_bindings::skie::extension_services::service_host as wit_services;

/// Fuel (roughly instructions) a guest may burn per call into it.
const FUEL_PER_CALL: u64 = 500_000_000;
/// Linear memory cap per extension.
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("wasm runtime: {0}")]
    Runtime(String),
    #[error("{0}: {1}")]
    Io(String, std::io::Error),
    /// The extension returned an error or trapped.
    #[error("{0}")]
    Guest(String),
}

fn runtime_err(e: impl std::fmt::Display) -> Error {
    Error::Runtime(format!("{e:#}"))
}

/// The host side of the bridge. `name` and the JSON shapes match the JS bridge in
/// `skie-extensions` (`log`, `message`, `registerCommand`, `statusBar`, `listContainers`, …).
pub trait HostApi: Send {
    /// Handles one guest call.
    ///
    /// # Errors
    ///
    /// The message to hand back to the guest when the call fails (unknown `name`, bad `args`,
    /// or the operation itself failing).
    fn call(&self, name: &str, args: Value) -> Result<Value, String>;
}

/// Shared compiler/runtime state; create one and load every extension through it.
#[derive(Clone)]
pub struct WasmRuntime {
    engine: Engine,
}

impl WasmRuntime {
    /// Creates the engine, with fuel metering on.
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if wasmtime rejects the configuration (e.g. an unsupported host).
    pub fn new() -> Result<Self, Error> {
        let mut config = Config::new();
        config.consume_fuel(true);
        let engine = Engine::new(&config).map_err(runtime_err)?;
        Ok(Self { engine })
    }

    /// Compiles the component at `path` and instantiates it (without activating).
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if the file cannot be read; otherwise as for [`Self::load_bytes`].
    pub fn load(&self, path: &Path, host: Box<dyn HostApi>) -> Result<WasmExtension, Error> {
        let bytes = std::fs::read(path).map_err(|e| Error::Io(path.display().to_string(), e))?;
        self.load_bytes(&bytes, host)
    }

    /// Compiles and instantiates a component from its bytes (without activating).
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if `bytes` is not a valid component, it imports something the host
    /// does not provide, or instantiation fails.
    pub fn load_bytes(&self, bytes: &[u8], host: Box<dyn HostApi>) -> Result<WasmExtension, Error> {
        let component = Component::new(&self.engine, bytes).map_err(runtime_err)?;
        let mut linker = Linker::<Ctx>::new(&self.engine);
        // Guests written in Rust with std (wasm32-wasip2) import a few WASI interfaces. They get an
        // empty context: no files, no sockets, no environment, no inherited stdio.
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(runtime_err)?;
        bindings::Extension::add_to_linker::<Ctx, HasSelf<Ctx>>(&mut linker, |ctx| ctx)
            .map_err(runtime_err)?;
        wit_services::add_to_linker::<Ctx, HasSelf<Ctx>>(&mut linker, |ctx| ctx)
            .map_err(runtime_err)?;
        let mut store = Store::new(
            &self.engine,
            Ctx {
                host,
                limits: StoreLimitsBuilder::new().memory_size(MEMORY_LIMIT).build(),
                wasi: WasiCtxBuilder::new().build(),
                table: ResourceTable::new(),
            },
        );
        store.limiter(|ctx| &mut ctx.limits);
        store.set_fuel(FUEL_PER_CALL).map_err(runtime_err)?;
        let instance = match service_bindings::Extension::instantiate(
            &mut store, &component, &linker,
        ) {
            Ok(instance) => Instance::Services(instance),
            Err(services_error) => {
                store.set_fuel(FUEL_PER_CALL).map_err(runtime_err)?;
                bindings::Extension::instantiate(&mut store, &component, &linker)
                    .map(Instance::Base)
                    .map_err(|base_error| {
                        runtime_err(format!(
                            "component implements neither services nor base world: {services_error:#}; {base_error:#}"
                        ))
                    })?
            }
        };
        Ok(WasmExtension { store, instance })
    }
}

/// One instantiated WASM extension.
pub struct WasmExtension {
    store: Store<Ctx>,
    instance: Instance,
}

enum Instance {
    Base(bindings::Extension),
    Services(service_bindings::Extension),
}

impl WasmExtension {
    fn refuel(&mut self) {
        let _ = self.store.set_fuel(FUEL_PER_CALL);
    }

    /// Calls the guest's `activate`.
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if the guest traps (including running out of fuel or memory), or [`Error::Guest`] with the message the extension returned.
    pub fn activate(&mut self) -> Result<(), Error> {
        self.refuel();
        match &self.instance {
            Instance::Base(instance) => instance.call_activate(&mut self.store),
            Instance::Services(instance) => instance.call_activate(&mut self.store),
        }
        .map_err(runtime_err)?
        .map_err(Error::Guest)
    }

    pub fn deactivate(&mut self) {
        self.refuel();
        let _ = match &self.instance {
            Instance::Base(instance) => instance.call_deactivate(&mut self.store),
            Instance::Services(instance) => instance.call_deactivate(&mut self.store),
        };
    }

    /// Runs a registered command. `args_json` is a JSON array of arguments.
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if the guest traps (including running out of fuel or memory), or [`Error::Guest`] with the message the extension returned.
    pub fn execute_command(&mut self, id: &str, args_json: &str) -> Result<(), Error> {
        self.refuel();
        match &self.instance {
            Instance::Base(instance) => {
                instance.call_execute_command(&mut self.store, id, args_json)
            }
            Instance::Services(instance) => {
                instance.call_execute_command(&mut self.store, id, args_json)
            }
        }
        .map_err(runtime_err)?
        .map_err(Error::Guest)
    }

    /// Starts or stops a provider (`action` is `start` or `stop`).
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if the guest traps (including running out of fuel or memory), or [`Error::Guest`] with the message the extension returned.
    pub fn provider_lifecycle(&mut self, provider_id: &str, action: &str) -> Result<(), Error> {
        self.refuel();
        match &self.instance {
            Instance::Base(instance) => {
                instance.call_provider_lifecycle(&mut self.store, provider_id, action)
            }
            Instance::Services(instance) => {
                instance.call_provider_lifecycle(&mut self.store, provider_id, action)
            }
        }
        .map_err(runtime_err)?
        .map_err(Error::Guest)
    }

    /// Tells the guest that configuration key `key` changed.
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if the guest traps (including running out of fuel or memory).
    pub fn configuration_changed(&mut self, key: &str) -> Result<(), Error> {
        self.refuel();
        match &self.instance {
            Instance::Base(instance) => instance.call_configuration_changed(&mut self.store, key),
            Instance::Services(instance) => {
                instance.call_configuration_changed(&mut self.store, key)
            }
        }
        .map_err(runtime_err)
    }

    /// Delivers a pending session response. Base-world guests have no completion export.
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if the guest traps (including running out of fuel or memory).
    pub fn complete_request(
        &mut self,
        id: u64,
        result_json: &str,
        error: Option<&str>,
    ) -> Result<(), Error> {
        self.refuel();
        let Instance::Services(instance) = &self.instance else {
            return Ok(());
        };
        instance
            .call_complete_request(&mut self.store, id, result_json, error)
            .map_err(runtime_err)
    }

    /// Asks a services-world authentication provider to create or find a session.
    ///
    /// # Errors
    ///
    /// [`Error::Guest`] if the provider rejects the request or the base world is loaded;
    /// [`Error::Runtime`] if the guest traps.
    pub fn authentication_request(
        &mut self,
        id: u64,
        provider_id: &str,
        options_json: &str,
        force_new_session: bool,
    ) -> Result<(), Error> {
        self.refuel();
        let Instance::Services(instance) = &self.instance else {
            return Err(Error::Guest(
                "base-world extension is not an authentication provider".into(),
            ));
        };
        instance
            .call_authentication_request(
                &mut self.store,
                id,
                provider_id,
                options_json,
                force_new_session,
            )
            .map_err(runtime_err)?
            .map_err(Error::Guest)
    }

    /// Delivers an authentication session-list change.
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if the guest traps (including running out of fuel or memory).
    pub fn authentication_changed(&mut self, provider_json: &str) -> Result<(), Error> {
        self.refuel();
        let Instance::Services(instance) = &self.instance else {
            return Ok(());
        };
        instance
            .call_authentication_changed(&mut self.store, provider_json)
            .map_err(runtime_err)
    }

    /// Asks a services-world registry provider to create a registry.
    ///
    /// # Errors
    ///
    /// [`Error::Guest`] if the provider rejects the request or the base world is loaded;
    /// [`Error::Runtime`] if the guest traps.
    pub fn registry_create(&mut self, id: u64, options_json: &str) -> Result<String, Error> {
        self.refuel();
        let Instance::Services(instance) = &self.instance else {
            return Err(Error::Guest(
                "base-world extension is not a registry provider".into(),
            ));
        };
        instance
            .call_registry_create(&mut self.store, id, options_json)
            .map_err(runtime_err)?
            .map_err(Error::Guest)
    }

    /// Delivers a registry register/update/unregister event.
    ///
    /// # Errors
    ///
    /// [`Error::Runtime`] if the guest traps (including running out of fuel or memory).
    pub fn registry_changed(&mut self, kind: &str, registry_json: &str) -> Result<(), Error> {
        self.refuel();
        let Instance::Services(instance) = &self.instance else {
            return Ok(());
        };
        instance
            .call_registry_changed(&mut self.store, kind, registry_json)
            .map_err(runtime_err)
    }
}

struct Ctx {
    host: Box<dyn HostApi>,
    limits: StoreLimits,
    wasi: WasiCtx,
    table: ResourceTable,
}

impl WasiView for Ctx {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl wit_types::Host for Ctx {}

impl Ctx {
    fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        self.host.call(name, args)
    }

    fn call_json(&self, name: &str, args: Value) -> Result<String, String> {
        self.call(name, args).map(|v| v.to_string())
    }

    fn call_unit(&self, name: &str, args: Value) -> Result<(), String> {
        self.call(name, args).map(|_| ())
    }
}

impl wit_services::Host for Ctx {
    fn request_session(
        &mut self,
        provider_id: String,
        options_json: String,
    ) -> Result<u64, String> {
        let options: Value = serde_json::from_str(&options_json)
            .map_err(|error| format!("invalid session options JSON: {error}"))?;
        let scopes = options.get("scopes").cloned().unwrap_or_else(|| json!([]));
        let result = self.call(
            "authentication.getSession",
            json!({ "providerId": provider_id, "scopes": scopes, "options": options }),
        )?;
        result
            .as_u64()
            .ok_or_else(|| "host returned an invalid request id".into())
    }

    fn complete_request(
        &mut self,
        id: u64,
        provider_id: String,
        result_json: String,
        error: Option<String>,
    ) -> Result<(), String> {
        let result: Value = serde_json::from_str(&result_json)
            .map_err(|parse_error| format!("invalid request result JSON: {parse_error}"))?;
        self.call_unit(
            "completeAuthenticationRequest",
            json!({ "id": id, "providerId": provider_id, "result": result, "error": error }),
        )
    }

    fn register_authentication_provider(
        &mut self,
        id: String,
        label: String,
    ) -> Result<(), String> {
        self.call_unit(
            "registerAuthenticationProvider",
            json!({ "id": id, "label": label }),
        )
    }

    fn unregister_authentication_provider(&mut self, id: String) -> Result<(), String> {
        self.call_unit("unregisterAuthenticationProvider", json!({ "id": id }))
    }

    fn authentication_changed(&mut self, id: String) -> Result<(), String> {
        self.call_unit("authenticationChanged", json!({ "id": id }))
    }

    fn register_registry_provider(&mut self, name: String) -> Result<(), String> {
        self.call_unit("registerRegistryProvider", json!({ "name": name }))
    }

    fn unregister_registry_provider(&mut self, name: String) -> Result<(), String> {
        self.call_unit("unregisterRegistryProvider", json!({ "name": name }))
    }

    fn register_registry(&mut self, registry_json: String) -> Result<bool, String> {
        let registry: Value = serde_json::from_str(&registry_json)
            .map_err(|error| format!("invalid registry JSON: {error}"))?;
        self.call("registry.registerRegistry", registry)?
            .as_bool()
            .ok_or_else(|| "host returned an invalid registry.registerRegistry response".into())
    }

    fn unregister_registry(&mut self, registry_json: String) -> Result<(), String> {
        let registry: Value = serde_json::from_str(&registry_json)
            .map_err(|error| format!("invalid registry JSON: {error}"))?;
        self.call_unit("registry.unregisterRegistry", registry)
    }
}

const fn level_name(level: Level) -> &'static str {
    match level {
        Level::Log => "log",
        Level::Info => "info",
        Level::Warning => "warning",
        Level::Error => "error",
    }
}

impl wit_host::Host for Ctx {
    fn log(&mut self, level: Level, text: String) {
        let _ = self.call("log", json!({ "level": level_name(level), "text": text }));
    }

    fn show_message(&mut self, level: Level, text: String) {
        let _ = self.call(
            "message",
            json!({ "level": level_name(level), "text": text }),
        );
    }

    fn register_command(&mut self, id: String) {
        let _ = self.call("registerCommand", json!({ "id": id }));
    }

    fn unregister_command(&mut self, id: String) {
        let _ = self.call("unregisterCommand", json!({ "id": id }));
    }

    fn set_status_item(&mut self, item: StatusItem) {
        let _ = self.call(
            "statusBar",
            json!({
                "id": item.id,
                "text": item.text,
                "tooltip": item.tooltip,
                "command": item.command,
                "visible": item.visible,
            }),
        );
    }

    fn set_tray_item(&mut self, item: TrayItem) {
        let command = if item.command.is_empty() {
            item.id.clone()
        } else {
            item.command
        };
        let _ = self.call(
            "trayItem",
            json!({
                "id": item.id,
                "label": item.label,
                "enabled": item.enabled,
                "checked": item.checked,
                "command": command,
                "visible": item.visible,
            }),
        );
    }

    fn open_external(&mut self, uri: String) {
        let _ = self.call("openExternal", json!({ "uri": uri }));
    }

    fn get_configuration(&mut self, key: String) -> Option<String> {
        match self.call("getConfiguration", json!({ "key": key })) {
            Ok(Value::Null) | Err(_) => None,
            Ok(v) => Some(v.to_string()),
        }
    }

    fn register_provider(&mut self, id: String, name: String, status: String) {
        let _ = self.call(
            "registerProvider",
            json!({ "id": id, "name": name, "status": status }),
        );
    }

    fn update_provider_status(&mut self, id: String, status: String) {
        let _ = self.call(
            "updateProviderStatus",
            json!({ "id": id, "status": status }),
        );
    }

    fn register_connection(
        &mut self,
        provider_id: String,
        name: String,
        endpoint: String,
        status: String,
    ) {
        let _ = self.call(
            "registerConnection",
            json!({ "provider": provider_id, "name": name, "endpoint": endpoint, "status": status }),
        );
    }

    fn register_lifecycle(&mut self, provider_id: String) {
        let _ = self.call("registerLifecycle", json!({ "provider": provider_id }));
    }

    fn suggest_registry(&mut self, name: String, url: String) {
        let _ = self.call("suggestRegistry", json!({ "name": name, "url": url }));
    }

    fn remove_registry_suggestion(&mut self, url: String) {
        let _ = self.call("removeRegistrySuggestion", json!({ "url": url }));
    }

    fn dispose_provider(&mut self, id: String) {
        let _ = self.call("disposeProvider", json!({ "id": id }));
    }
}

impl wit_engine::Host for Ctx {
    fn list_containers(&mut self) -> Result<String, String> {
        self.call_json("listContainers", Value::Null)
    }

    fn list_images(&mut self) -> Result<String, String> {
        self.call_json("listImages", Value::Null)
    }

    fn list_pods(&mut self) -> Result<String, String> {
        self.call_json("listPods", Value::Null)
    }

    fn list_volumes(&mut self) -> Result<String, String> {
        self.call_json("listVolumes", Value::Null)
    }

    fn list_networks(&mut self) -> Result<String, String> {
        self.call_json("listNetworks", Value::Null)
    }

    fn start_container(&mut self, id: String) -> Result<(), String> {
        self.call_unit("startContainer", json!({ "id": id }))
    }

    fn stop_container(&mut self, id: String) -> Result<(), String> {
        self.call_unit("stopContainer", json!({ "id": id }))
    }

    fn restart_container(&mut self, id: String) -> Result<(), String> {
        self.call_unit("restartContainer", json!({ "id": id }))
    }

    fn delete_container(&mut self, id: String) -> Result<(), String> {
        self.call_unit("deleteContainer", json!({ "id": id }))
    }

    fn pull_image(&mut self, reference: String) -> Result<(), String> {
        self.call_unit("pullImage", json!({ "reference": reference }))
    }
}
