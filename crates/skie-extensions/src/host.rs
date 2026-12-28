use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

use rquickjs::{Context, Ctx, Function, Runtime};
use serde_json::Value;
use skie_podman::{Client, models::Image, registry::RegistryAuth};
use skie_wasm::{WasmExtension, WasmRuntime};

use crate::{
    bridge::{Bridge, ProviderInfo, RegistrySuggestion, Shared, WasmBridge, lock},
    checks::{self, ImageReport},
    install,
    manifest::{Kind, Manifest},
    services::{
        ImageChecker, ProviderKind, ProviderRegistration, RegistryLogins, RequestCaller,
        RequestKind, ServiceRequest, Services, SignIn, Work,
    },
    state::Store,
    when::{Context as WhenContext, When},
};

const PRELUDE: &str = include_str!("prelude.js");

/// Gives the host access to the current Podman connection (if any).
pub type EngineProvider = Arc<dyn Fn() -> Option<Client> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Log,
    Info,
    Warning,
    Error,
}

impl Level {
    pub(crate) fn parse(s: &str) -> Self {
        match s {
            "info" => Self::Info,
            "warning" | "warn" => Self::Warning,
            "error" => Self::Error,
            _ => Self::Log,
        }
    }
}

/// Things extensions do that the UI should react to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    /// `window.showInformationMessage` and friends.
    Message {
        extension: String,
        level: Level,
        text: String,
    },
    /// `console.*` output from an extension.
    Log {
        extension: String,
        level: Level,
        text: String,
    },
    StatusBar {
        extension: String,
        id: String,
        text: String,
        tooltip: String,
        /// Command to run when the item is clicked (may be empty).
        command: String,
        visible: bool,
    },
    /// `tray.registerMenuItem`: an entry for the system tray menu. A later event with the same
    /// `id` replaces it; `visible: false` removes it.
    TrayItem {
        extension: String,
        id: String,
        label: String,
        enabled: bool,
        /// `Some` makes it a check item.
        checked: Option<bool>,
        /// Command to run when the item is clicked.
        command: String,
        visible: bool,
    },
    OpenExternal {
        uri: String,
    },
    /// The extension was deactivated (disabled, uninstalled, reloaded); drop its status and tray items.
    Stopped {
        extension: String,
    },
    /// Extensions were (re)loaded or their commands, providers or settings changed; refresh listings.
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtState {
    Active,
    /// Installed but switched off by the user.
    Disabled,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandInfo {
    pub id: String,
    pub title: String,
    /// False when the manifest declares the command but the extension never registered it.
    pub registered: bool,
}

/// One `contributes.menus` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuInfo {
    /// Menu id, e.g. `dashboard/container` or `dashboard/image`.
    pub menu: String,
    pub command: String,
    pub title: String,
    pub registered: bool,
    /// The parsed `when` clause, if the entry has a valid one.
    pub when: Option<When>,
    /// Why the entry's `when` clause was rejected; such an entry is never shown.
    pub when_error: Option<String>,
}

impl MenuInfo {
    /// Whether the entry should be offered for a row described by `context`.
    #[must_use]
    pub fn is_visible(&self, context: &WhenContext) -> bool {
        self.registered
            && self.when_error.is_none()
            && self.when.as_ref().is_none_or(|w| w.eval(context))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKind {
    Boolean,
    String,
    Number,
    Integer,
    /// A type Skie cannot edit; shown read-only.
    Other,
}

/// A `contributes.configuration` property with its current value.
#[derive(Debug, Clone, PartialEq)]
pub struct ConfigField {
    pub key: String,
    /// The title of the section the property was declared in.
    pub section: String,
    pub kind: ConfigKind,
    pub description: String,
    pub default: Value,
    /// Effective value: what the user set, else the default.
    pub value: Value,
    /// True when the user has set a value (so "Reset" makes sense).
    pub modified: bool,
    pub choices: Vec<Value>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    pub hidden: bool,
}

#[derive(Debug, Clone)]
pub struct ExtensionInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub path: PathBuf,
    pub kind: Kind,
    pub state: ExtState,
    pub commands: Vec<CommandInfo>,
    pub menus: Vec<MenuInfo>,
    pub providers: Vec<ProviderInfo>,
    /// Registries the extension suggests for the Registries page.
    pub registries: Vec<RegistrySuggestion>,
    /// The registry logins the extension provides, as `(registry, user)`.
    pub registry_logins: Vec<(String, String)>,
    /// What the extension can log in to a registry with (see
    /// [`log_in`](ExtensionHost::log_in)).
    pub registry_providers: Vec<String>,
    /// What the extension signs in to, and who is signed in.
    pub sign_ins: Vec<SignIn>,
    /// What the extension checks images with.
    pub image_checkers: Vec<ImageChecker>,
    pub configuration: Vec<ConfigField>,
}

impl ExtensionInfo {
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.state == ExtState::Active
    }
}

enum Request {
    Reload(Sender<()>),
    List(Sender<Vec<ExtensionInfo>>),
    Execute {
        extension: String,
        command: String,
        args: Value,
        reply: Sender<Result<(), String>>,
    },
    SetEnabled {
        id: String,
        enabled: bool,
        reply: Sender<Result<(), String>>,
    },
    InstallFolder {
        src: PathBuf,
        reply: Sender<Result<String, String>>,
    },
    Uninstall {
        id: String,
        reply: Sender<Result<(), String>>,
    },
    SetConfig {
        key: String,
        value: Value,
        reply: Sender<Result<(), String>>,
    },
    Lifecycle {
        extension: String,
        provider: String,
        action: String,
        reply: Sender<Result<(), String>>,
    },
    CreateRegistry {
        provider: String,
        options: Value,
        reply: Sender<Result<Value, String>>,
    },
    SignIn {
        provider: String,
        scopes: Vec<String>,
        reply: Sender<Result<bool, String>>,
    },
    SignOut {
        provider: String,
        session: String,
        reply: Sender<Result<bool, String>>,
    },
    CheckImage {
        checker: String,
        image: Value,
        reply: Sender<Result<Value, String>>,
    },
}

/// Cheap, cloneable handle to the host thread.
#[derive(Clone)]
pub struct ExtensionHost {
    requests: Sender<Request>,
    engine: EngineProvider,
    dir: PathBuf,
    logins: RegistryLogins,
}

/// `$SKIE_EXTENSIONS_DIR`, else `~/.skie/extensions`.
#[must_use]
pub fn default_extensions_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SKIE_EXTENSIONS_DIR") {
        return PathBuf::from(dir);
    }
    skie_podman::home_dir().map_or_else(
        || PathBuf::from(".skie/extensions"),
        |h| h.join(".skie").join("extensions"),
    )
}

const STOPPED: &str = "extension host stopped";

impl ExtensionHost {
    /// Spawns the host thread and loads every extension found directly under `dir`.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot spawn the host thread.
    #[allow(
        clippy::expect_used,
        reason = "the host cannot work without its thread"
    )]
    pub fn start(dir: PathBuf, engine: EngineProvider) -> (Self, Receiver<HostEvent>) {
        let (requests, inbox) = mpsc::channel::<Request>();
        let (events_tx, events_rx) = mpsc::channel::<HostEvent>();
        let thread_dir = dir.clone();
        let thread_engine = Arc::clone(&engine);
        let logins = RegistryLogins::default();
        let services = Arc::clone(&logins.0);
        thread::Builder::new()
            .name("skie-extensions".into())
            .spawn(move || {
                let mut state = HostState::new(thread_dir, thread_engine, events_tx, services);
                state.reload();
                while let Ok(req) = inbox.recv() {
                    match req {
                        Request::Reload(reply) => {
                            state.reload();
                            let _ = reply.send(());
                        }
                        Request::List(reply) => {
                            let _ = reply.send(state.list());
                        }
                        Request::Execute {
                            extension,
                            command,
                            args,
                            reply,
                        } => {
                            let _ = reply.send(state.execute(&extension, &command, &args));
                        }
                        Request::SetEnabled { id, enabled, reply } => {
                            let _ = reply.send(state.set_enabled(&id, enabled));
                        }
                        Request::InstallFolder { src, reply } => {
                            let _ = reply.send(state.install_folder(&src));
                        }
                        Request::Uninstall { id, reply } => {
                            let _ = reply.send(state.uninstall(&id));
                        }
                        Request::SetConfig { key, value, reply } => {
                            let _ = reply.send(state.set_config(&key, value));
                        }
                        Request::Lifecycle {
                            extension,
                            provider,
                            action,
                            reply,
                        } => {
                            let _ = reply.send(state.lifecycle(&extension, &provider, &action));
                        }
                        Request::CreateRegistry {
                            provider,
                            options,
                            reply,
                        } => {
                            let _ = reply.send(state.create_registry(&provider, options));
                        }
                        Request::SignIn {
                            provider,
                            scopes,
                            reply,
                        } => {
                            let kind = RequestKind::SignIn { scopes };
                            let _ = reply.send(state.account_request(&provider, kind));
                        }
                        Request::SignOut {
                            provider,
                            session,
                            reply,
                        } => {
                            let kind = RequestKind::SignOut { session };
                            let _ = reply.send(state.account_request(&provider, kind));
                        }
                        Request::CheckImage {
                            checker,
                            image,
                            reply,
                        } => {
                            let _ = reply.send(state.check_image(&checker, image));
                        }
                    }
                }
            })
            .expect("failed to spawn the extension host thread");
        (
            Self {
                requests,
                engine,
                dir,
                logins,
            },
            events_rx,
        )
    }

    fn ask<T>(&self, make: impl FnOnce(Sender<T>) -> Request) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.requests.send(make(tx)).ok()?;
        rx.recv().ok()
    }

    fn ask_result<T>(
        &self,
        make: impl FnOnce(Sender<Result<T, String>>) -> Request,
    ) -> Result<T, String> {
        self.ask(make).unwrap_or_else(|| Err(STOPPED.to_owned()))
    }

    /// The extensions directory this host manages.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn reload(&self) {
        self.ask(Request::Reload);
    }

    pub fn list(&self) -> Vec<ExtensionInfo> {
        self.ask(Request::List).unwrap_or_default()
    }

    /// Runs a command with no arguments; see [`Self::execute_with`].
    ///
    /// # Errors
    ///
    /// As for [`Self::execute_with`].
    pub fn execute(&self, extension: &str, command: &str) -> Result<(), String> {
        self.execute_with(extension, command, Vec::new())
    }

    /// Runs a command with arguments (e.g. the container a menu item was invoked on).
    ///
    /// # Errors
    ///
    /// Fails if the extension is unknown, disabled or not running, has not registered
    /// `command`, or the command throws or reports a failure; or if the host thread has stopped.
    pub fn execute_with(
        &self,
        extension: &str,
        command: &str,
        args: Vec<Value>,
    ) -> Result<(), String> {
        self.ask_result(|reply| Request::Execute {
            extension: extension.into(),
            command: command.into(),
            args: Value::Array(args),
            reply,
        })
    }

    /// Enables or disables an extension, persisting the choice.
    ///
    /// # Errors
    ///
    /// Fails if the extension is unknown, the choice cannot be saved, or the host thread has stopped.
    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<(), String> {
        self.ask_result(|reply| Request::SetEnabled {
            id: id.into(),
            enabled,
            reply,
        })
    }

    /// Copies the extension in `src` into the extensions directory and activates it.
    /// Returns the extension id.
    ///
    /// # Errors
    ///
    /// Fails if `src` is not a valid extension, the same extension is installed in another
    /// folder, copying fails, or the host thread has stopped.
    pub fn install_folder(&self, src: &Path) -> Result<String, String> {
        self.ask_result(|reply| Request::InstallFolder {
            src: src.to_path_buf(),
            reply,
        })
    }

    /// Pulls `reference` through the container engine (unless it was built on this computer, as
    /// `localhost/…`), unpacks the `/extension` tree of the image
    /// and installs it. Blocks while pulling (call from a background thread).
    ///
    /// # Errors
    ///
    /// Fails if Podman is not connected, the pull or save fails, the image has no valid
    /// `/extension` tree, or installing it fails (see [`Self::install_folder`]).
    pub fn install_oci(&self, reference: &str) -> Result<String, String> {
        let client = (self.engine)().ok_or("Podman is not connected")?;
        // Podman names what was built on this computer like this; there is no registry to ask.
        if !reference.starts_with("localhost/") {
            client.pull_image(reference).map_err(|e| e.to_string())?;
        }
        let archive = client.save_image(reference).map_err(|e| e.to_string())?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let staging = self
            .dir
            .join(format!(".staging-{}-{nanos}", std::process::id()));
        let result = install::extract_image_archive(&archive, &staging)
            .and_then(|()| self.install_folder(&staging));
        let _ = std::fs::remove_dir_all(&staging);
        result
    }

    /// Deactivates the extension and deletes its folder.
    ///
    /// # Errors
    ///
    /// Fails if the extension is unknown, its folder cannot be deleted (it is then reloaded),
    /// the store cannot be saved, or the host thread has stopped.
    pub fn uninstall(&self, id: &str) -> Result<(), String> {
        self.ask_result(|reply| Request::Uninstall {
            id: id.into(),
            reply,
        })
    }

    /// Sets a configuration value (validated against the schema, persisted). `null` resets it.
    ///
    /// # Errors
    ///
    /// Fails if the value does not match the key's schema, cannot be saved, or the host thread has stopped.
    pub fn set_config(&self, key: &str, value: Value) -> Result<(), String> {
        self.ask_result(|reply| Request::SetConfig {
            key: key.into(),
            value,
            reply,
        })
    }

    /// Creates a registry through a registered extension registry-provider.
    ///
    /// # Errors
    ///
    /// Fails if the provider is not registered, its extension rejects or returns an invalid
    /// registry, or the host thread has stopped.
    pub fn create_registry(&self, provider: &str, options: Value) -> Result<Value, String> {
        self.ask_result(|reply| Request::CreateRegistry {
            provider: provider.to_owned(),
            options,
            reply,
        })
    }

    /// Logs in to a registry through an extension's registry provider, which keeps the login.
    /// From then on it is one of the [`registry_logins`](Self::registry_logins).
    ///
    /// # Errors
    ///
    /// The same as [`create_registry`](Self::create_registry).
    pub fn log_in(&self, provider: &str, login: &RegistryAuth) -> Result<(), String> {
        let options = serde_json::json!({
            "serverUrl": login.registry,
            "username": login.username,
            "secret": login.password,
        });
        self.create_registry(provider, options).map(drop)
    }

    /// Signs in through an extension's authentication provider, for `scopes`. Returns whether
    /// that is done: an extension may take its time, for example until the user has answered it.
    /// A later failure arrives as a [`HostEvent::Message`].
    ///
    /// # Errors
    ///
    /// Fails if the provider is not registered or refuses, or the host thread has stopped.
    pub fn sign_in(&self, provider: &str, scopes: &[String]) -> Result<bool, String> {
        self.ask_result(|reply| Request::SignIn {
            provider: provider.to_owned(),
            scopes: scopes.to_vec(),
            reply,
        })
    }

    /// Ends a session of an extension's authentication provider. Returns whether that is done,
    /// as [`sign_in`](Self::sign_in) does.
    ///
    /// # Errors
    ///
    /// Fails if the provider is not registered, cannot end sessions or refuses to, or the host
    /// thread has stopped.
    pub fn sign_out(&self, provider: &str, session: &str) -> Result<bool, String> {
        self.ask_result(|reply| Request::SignOut {
            provider: provider.to_owned(),
            session: session.to_owned(),
            reply,
        })
    }

    /// Has every image checker look at `image`, one after the other, and returns what each found.
    /// Empty if no running extension checks images.
    #[must_use]
    pub fn check_image(&self, image: &Image) -> Vec<ImageReport> {
        let info = checks::image_info(image);
        crate::image_checkers(&self.list())
            .into_iter()
            .map(|checker| ImageReport {
                result: self
                    .ask_result(|reply| Request::CheckImage {
                        checker: checker.id,
                        image: info.clone(),
                        reply,
                    })
                    .and_then(|found| checks::parse(&found)),
                checker: checker.label,
            })
            .collect()
    }

    /// The registry logins that extensions provide, for pulling and pushing.
    #[must_use]
    pub fn registry_logins(&self) -> RegistryLogins {
        self.logins.clone()
    }

    /// Starts or stops a provider (`action`: `start` or `stop`).
    ///
    /// # Errors
    ///
    /// Fails if the extension is unknown or not running, the provider has no lifecycle,
    /// `action` is neither `start` nor `stop`, the extension's handler fails, or the host thread has stopped.
    pub fn provider_lifecycle(
        &self,
        extension: &str,
        provider: &str,
        action: &str,
    ) -> Result<(), String> {
        self.ask_result(|reply| Request::Lifecycle {
            extension: extension.into(),
            provider: provider.into(),
            action: action.into(),
            reply,
        })
    }
}

enum Code {
    None,
    Js(Context),
    Wasm(Box<RefCell<WasmExtension>>),
}

struct Loaded {
    manifest: Manifest,
    path: PathBuf,
    code: Code,
    shared: Arc<Shared>,
    state: ExtState,
}

impl Loaded {
    fn id(&self) -> String {
        self.manifest.id()
    }
}

struct HostState {
    dir: PathBuf,
    engine: EngineProvider,
    events: Sender<HostEvent>,
    runtime: Runtime,
    wasm: Option<WasmRuntime>,
    store: Arc<Mutex<Store>>,
    pending_config: Arc<Mutex<Vec<String>>>,
    services: Arc<Mutex<Services>>,
    pending_requests: HashMap<u64, ServiceRequest>,
    native_results: HashMap<u64, Result<Value, String>>,
    /// Requests of the user that an extension has not answered yet; nobody waits for them.
    unanswered: HashSet<u64>,
    loaded: Vec<Loaded>,
}

impl HostState {
    #[allow(
        clippy::expect_used,
        reason = "the QuickJS runtime is required for the host to work at all"
    )]
    fn new(
        dir: PathBuf,
        engine: EngineProvider,
        events: Sender<HostEvent>,
        services: Arc<Mutex<Services>>,
    ) -> Self {
        let store = Arc::new(Mutex::new(Store::load(&dir)));
        Self {
            dir,
            engine,
            events,
            runtime: Runtime::new().expect("QuickJS runtime"),
            wasm: None,
            store,
            pending_config: Arc::default(),
            services,
            pending_requests: HashMap::new(),
            native_results: HashMap::new(),
            unanswered: HashSet::new(),
            loaded: Vec::new(),
        }
    }

    fn changed(&self) {
        let _ = self.events.send(HostEvent::Changed);
    }

    fn reload(&mut self) {
        for mut ext in std::mem::take(&mut self.loaded) {
            self.stop(&mut ext);
        }
        self.store = Arc::new(Mutex::new(Store::load(&self.dir)));
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| {
                        let hidden = p
                            .file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
                        !hidden && p.join("package.json").is_file()
                    })
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        for dir in dirs {
            let loaded = self.load_one(&dir);
            self.loaded.push(loaded);
        }
        self.pump();
        self.refresh_failure_states();
        self.changed();
    }

    /// Calls the extension's `deactivate` and tells the UI to forget its status items.
    fn stop(&mut self, ext: &mut Loaded) {
        let extension = ext.id();
        match &ext.code {
            Code::None => {}
            Code::Js(ctx) => {
                let _ =
                    ctx.with(|ctx| ctx.eval::<(), _>("try { __sdk.deactivate() } catch (e) {}"));
            }
            Code::Wasm(w) => w.borrow_mut().deactivate(),
        }
        ext.code = Code::None;
        lock(&self.services).remove_owner(&extension);
        lock(&self.services).cancel_caller(&extension);
        self.cancel_requests(
            |request| {
                request.provider.owner == extension
                    || matches!(&request.caller, RequestCaller::Extension(caller) if caller == &extension)
            },
            "extension stopped",
        );
        lock(&ext.shared.providers).clear();
        lock(&ext.shared.registries).clear();
        lock(&ext.shared.registered).clear();
        lock(&ext.shared.status_items).clear();
        let _ = self.events.send(HostEvent::Stopped {
            extension: ext.id(),
        });
    }

    /// (Re)loads the extension in `dir`, replacing a previously loaded one from the same folder.
    fn load_dir(&mut self, dir: &Path) {
        self.drop_dir(dir, false);
        let loaded = self.load_one(dir);
        self.loaded.push(loaded);
        self.loaded.sort_by(|a, b| a.path.cmp(&b.path));
        self.pump();
        self.refresh_failure_states();
        self.changed();
    }

    /// Deactivates and forgets the extension loaded from `dir`.
    fn drop_dir(&mut self, dir: &Path, forget_schema: bool) {
        if let Some(i) = self.loaded.iter().position(|l| l.path == dir) {
            let mut old = self.loaded.remove(i);
            self.stop(&mut old);
            if forget_schema {
                lock(&self.store).unregister_schema(&old.id());
            }
            self.pump();
        }
    }

    fn load_one(&mut self, dir: &Path) -> Loaded {
        let manifest = match Manifest::read(dir) {
            Ok(m) => m,
            Err(e) => {
                // Still surface the broken extension in the UI, named after its folder.
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let manifest = Manifest {
                    name,
                    ..Default::default()
                };
                return Self::failed(manifest, dir, e);
            }
        };
        let ext_id = manifest.id();
        {
            let mut store = lock(&self.store);
            store.unregister_schema(&ext_id);
            for section in &manifest.contributes.configuration {
                for (key, prop) in &section.properties {
                    store.register_schema(&ext_id, key, prop);
                }
            }
        }
        if lock(&self.store).is_disabled(&ext_id) {
            return Loaded {
                manifest,
                path: dir.to_path_buf(),
                code: Code::None,
                shared: Arc::default(),
                state: ExtState::Disabled,
            };
        }
        let shared = Arc::new(Shared::default());
        let bridge = Bridge {
            extension: ext_id,
            events: self.events.clone(),
            engine: Arc::clone(&self.engine),
            shared: Arc::clone(&shared),
            store: Arc::clone(&self.store),
            pending_config: Arc::clone(&self.pending_config),
            services: Arc::clone(&self.services),
        };
        let activated = match manifest.kind() {
            Kind::JavaScript => self.activate_js(&manifest, dir, bridge),
            Kind::Wasm => self.activate_wasm(&manifest, dir, bridge),
        };
        let (code, state) = match activated {
            Ok(code) => {
                let failure = lock(&shared.failure).clone();
                (code, failure.map_or(ExtState::Active, ExtState::Failed))
            }
            Err(e) => (Code::None, ExtState::Failed(e)),
        };
        Loaded {
            manifest,
            path: dir.to_path_buf(),
            code,
            shared,
            state,
        }
    }

    fn failed(manifest: Manifest, dir: &Path, message: String) -> Loaded {
        Loaded {
            manifest,
            path: dir.to_path_buf(),
            code: Code::None,
            shared: Arc::default(),
            state: ExtState::Failed(message),
        }
    }

    fn activate_js(&self, manifest: &Manifest, dir: &Path, bridge: Bridge) -> Result<Code, String> {
        let entry = manifest.entry_path(dir);
        let source =
            std::fs::read_to_string(&entry).map_err(|e| format!("{}: {e}", entry.display()))?;
        let context = Context::full(&self.runtime).map_err(|e| e.to_string())?;
        context.with(|ctx| -> Result<(), String> {
            let host = Function::new(ctx.clone(), move |name: String, args: String| {
                bridge.call(&name, &args)
            })
            .map_err(|e| describe(&ctx, &e))?;
            let platform = if cfg!(target_os = "macos") {
                "macos"
            } else if cfg!(windows) {
                "windows"
            } else {
                "linux"
            };
            let prelude: Function<'_> = ctx.eval(PRELUDE).map_err(|e| describe(&ctx, &e))?;
            let sdk: rquickjs::Object<'_> = prelude
                .call((host, platform, dir.display().to_string()))
                .map_err(|e| describe(&ctx, &e))?;
            ctx.globals()
                .set("__sdk", sdk)
                .map_err(|e| describe(&ctx, &e))?;
            Ok(())
        })?;
        // Load + activate. The source is passed as a JS string value rather than spliced into code.
        context.with(|ctx| -> Result<(), String> {
            let sdk: rquickjs::Object<'_> =
                ctx.globals().get("__sdk").map_err(|e| describe(&ctx, &e))?;
            let load: Function<'_> = sdk.get("load").map_err(|e| describe(&ctx, &e))?;
            load.call::<_, ()>((source,))
                .map_err(|e| describe(&ctx, &e))?;
            let activate: Function<'_> = sdk.get("activate").map_err(|e| describe(&ctx, &e))?;
            activate.call::<_, ()>(()).map_err(|e| describe(&ctx, &e))
        })?;
        Ok(Code::Js(context))
    }

    #[allow(
        clippy::expect_used,
        reason = "`self.wasm` is assigned a few lines above"
    )]
    fn activate_wasm(
        &mut self,
        manifest: &Manifest,
        dir: &Path,
        bridge: Bridge,
    ) -> Result<Code, String> {
        if self.wasm.is_none() {
            self.wasm = Some(WasmRuntime::new().map_err(|e| e.to_string())?);
        }
        let runtime = self.wasm.as_ref().expect("just created");
        let mut ext = runtime
            .load(&manifest.entry_path(dir), Box::new(WasmBridge(bridge)))
            .map_err(|e| e.to_string())?;
        ext.activate().map_err(|e| e.to_string())?;
        Ok(Code::Wasm(Box::new(RefCell::new(ext))))
    }

    fn refresh_failure_states(&mut self) {
        for ext in &mut self.loaded {
            if matches!(ext.state, ExtState::Active)
                && let Some(failure) = lock(&ext.shared.failure).clone()
            {
                ext.state = ExtState::Failed(failure);
            }
        }
    }

    /// Drives guest jobs and deferred service calls to a fixed point without re-entering a guest
    /// from its own bridge call. The bound prevents a faulty extension from starving the host.
    fn pump(&mut self) {
        const MAX_ROUNDS: usize = 64;
        for _ in 0..MAX_ROUNDS {
            self.drain_jobs();
            self.flush_config();
            self.settle_unavailable_requests();
            let work = lock(&self.services).pop_work();
            let Some(work) = work else {
                self.drain_jobs();
                return;
            };
            self.process_work(work);
        }
        self.drain_jobs();
        self.flush_config();
        let _ = self.events.send(HostEvent::Log {
            extension: "skie-extension-host".to_owned(),
            level: Level::Error,
            text: "extension service work did not settle after 64 rounds".to_owned(),
        });
    }

    fn flush_config(&self) {
        let keys: Vec<String> = lock(&self.pending_config).drain(..).collect();
        for key in keys {
            self.notify_config(&key);
        }
    }

    fn process_work(&mut self, work: Work) {
        match work {
            Work::Call(request) => self.begin_request(request),
            Work::ProviderReply {
                id,
                provider,
                result,
            } => {
                let Some(request) = self.pending_requests.get(&id) else {
                    return;
                };
                let same_target = request.provider.owner == provider.owner
                    && request.provider.id == provider.id
                    && request.provider.kind == provider.kind;
                if !same_target {
                    return;
                }
                let Some(request) = self.pending_requests.remove(&id) else {
                    return;
                };
                if request.provider.generation != provider.generation {
                    self.finish_request(request, Err("stale provider response".to_owned()));
                    return;
                }
                let result = if lock(&self.services).provider_is_current(&provider) {
                    result
                } else {
                    Err(format!("provider {} is no longer registered", provider.id))
                };
                self.finish_provider_request(request, result);
            }
            Work::AuthenticationChanged { provider } => {
                if !lock(&self.services).provider_is_current(&provider) {
                    return;
                }
                let payload = serde_json::json!({
                    "provider": { "id": provider.id, "label": provider.label }
                });
                for ext in &self.loaded {
                    if matches!(ext.state, ExtState::Active) {
                        Self::notify(ext, "authenticationChanged", &payload.to_string());
                    }
                }
                self.read_accounts(provider);
            }
            Work::ReadAccounts { provider } => self.read_accounts(provider),
            Work::RegistryChanged { kind, registry } => {
                let kind = match kind {
                    crate::services::RegistryChangeKind::Register => "register",
                    crate::services::RegistryChangeKind::Update => "update",
                    crate::services::RegistryChangeKind::Unregister => "unregister",
                };
                let payload = serde_json::json!([kind, registry.to_string()]);
                for ext in &self.loaded {
                    if matches!(ext.state, ExtState::Active) {
                        Self::notify(ext, "registryChanged", &payload.to_string());
                    }
                }
                self.changed();
            }
        }
    }

    /// Asks a provider who is signed in, unless that is being asked already: a provider that
    /// reports a change whenever it is asked would keep the host busy for ever.
    fn read_accounts(&mut self, provider: ProviderRegistration) {
        let asking = self.pending_requests.values().any(|request| {
            matches!(request.kind, RequestKind::ReadAccounts)
                && request.provider.id == provider.id
                && request.provider.generation == provider.generation
        });
        if asking {
            return;
        }
        let id = lock(&self.services).id();
        self.begin_request(ServiceRequest {
            id,
            caller: RequestCaller::Native,
            provider,
            kind: RequestKind::ReadAccounts,
        });
    }

    fn begin_request(&mut self, request: ServiceRequest) {
        let id = request.id;
        if !lock(&self.services).provider_is_current(&request.provider) {
            self.finish_request(request, Err("provider is no longer registered".to_owned()));
            return;
        }
        self.pending_requests.insert(id, request);
        let result = {
            let Some(request) = self.pending_requests.get(&id) else {
                return;
            };
            self.active(&request.provider.owner)
                .and_then(|ext| self.invoke_provider(ext, request))
        };
        if let Err(error) = result
            && let Some(request) = self.pending_requests.remove(&id)
        {
            self.finish_request(request, Err(error));
        }
    }

    fn invoke_provider(&self, ext: &Loaded, request: &ServiceRequest) -> Result<(), String> {
        let (method, payload) = match &request.kind {
            RequestKind::GetSession { scopes, .. } => {
                let method = match &request.kind {
                    RequestKind::GetSession { options, .. } if options.force_new_session => {
                        "authenticationCreateSession"
                    }
                    _ => "authenticationRequest",
                };
                (
                    method,
                    serde_json::to_string(scopes).map_err(|e| e.to_string())?,
                )
            }
            RequestKind::CreateRegistry { options } => ("registryCreate", options.to_string()),
            RequestKind::ReadAccounts => ("authenticationAccounts", "[]".to_owned()),
            RequestKind::SignIn { scopes } => (
                "authenticationCreateSession",
                serde_json::to_string(scopes).map_err(|e| e.to_string())?,
            ),
            RequestKind::SignOut { session } => ("authenticationRemoveSession", session.clone()),
            RequestKind::CheckImage { image } => ("imageCheck", image.to_string()),
        };
        match &ext.code {
            Code::Js(context) => context.with(|ctx| {
                let sdk: rquickjs::Object<'_> =
                    ctx.globals().get("__sdk").map_err(|e| describe(&ctx, &e))?;
                let function: Function<'_> = sdk.get(method).map_err(|e| describe(&ctx, &e))?;
                function
                    .call::<_, ()>((request.id, request.provider.id.clone(), payload))
                    .map_err(|e| describe(&ctx, &e))
            }),
            Code::Wasm(wasm) => match &request.kind {
                RequestKind::GetSession { .. }
                | RequestKind::ReadAccounts
                | RequestKind::SignIn { .. } => wasm
                    .borrow_mut()
                    .authentication_request(
                        request.id,
                        &request.provider.id,
                        &payload,
                        method == "authenticationCreateSession",
                    )
                    .map_err(|error| error.to_string()),
                RequestKind::SignOut { .. } => {
                    Err(format!("{} cannot sign out", request.provider.label))
                }
                RequestKind::CheckImage { .. } => {
                    Err(format!("{} cannot check images", request.provider.owner))
                }
                RequestKind::CreateRegistry { .. } => {
                    let result = wasm
                        .borrow_mut()
                        .registry_create(request.id, &payload)
                        .map_err(|error| error.to_string())
                        .and_then(|json| {
                            serde_json::from_str(&json).map_err(|error| {
                                format!("registry provider returned invalid JSON: {error}")
                            })
                        });
                    lock(&self.services).complete_provider(
                        request.id,
                        &request.provider.owner,
                        &request.provider.id,
                        ProviderKind::Registry,
                        result,
                    );
                    Ok(())
                }
            },
            Code::None => Err(format!("{} is not running", request.provider.owner)),
        }
    }

    fn finish_provider_request(&mut self, request: ServiceRequest, result: Result<Value, String>) {
        let RequestKind::GetSession { scopes, options } = &request.kind else {
            self.finish_request(request, result);
            return;
        };
        if options.force_new_session {
            self.finish_request(request, result);
            return;
        }
        let session = match result {
            Ok(Value::Array(sessions)) => Ok(sessions.into_iter().next()),
            Ok(_) => Err("authentication provider getSessions must return an array".to_owned()),
            Err(error) => Err(error),
        };
        match session {
            Ok(Some(session)) => self.finish_request(request, Ok(session)),
            Ok(None) if options.create_if_none => {
                let retry = ServiceRequest {
                    id: request.id,
                    caller: request.caller.clone(),
                    provider: request.provider.clone(),
                    kind: RequestKind::GetSession {
                        scopes: scopes.clone(),
                        options: crate::services::GetSessionOptions {
                            force_new_session: true,
                            ..options.clone()
                        },
                    },
                };
                self.begin_request(retry);
            }
            Ok(None) => {
                if let RequestCaller::Extension(caller) = &request.caller
                    && !options.silent
                    && lock(&self.services).want(caller, &request.provider.id, scopes)
                {
                    self.changed();
                }
                self.finish_request(request, Ok(Value::Null));
            }
            Err(error) => self.finish_request(request, Err(error)),
        }
    }

    fn finish_request(&mut self, request: ServiceRequest, result: Result<Value, String>) {
        if let (
            RequestKind::GetSession { scopes, .. } | RequestKind::SignIn { scopes },
            Ok(Value::Object(_)),
        ) = (&request.kind, &result)
            && lock(&self.services).got(&request.provider.id, scopes)
        {
            self.changed();
        }
        match request.caller {
            RequestCaller::Extension(caller) => {
                let Ok(ext) = self.active(&caller) else {
                    return;
                };
                let payload = match &result {
                    Ok(value) => serde_json::json!([request.id, value.to_string(), ""]),
                    Err(error) => serde_json::json!([request.id, "null", error]),
                };
                Self::notify(ext, "completeRequest", &payload.to_string());
            }
            RequestCaller::Native => match request.kind {
                RequestKind::CreateRegistry { .. } => {
                    let result = result.and_then(|registry| {
                        lock(&self.services)
                            .register_registry(&request.provider.owner, registry.clone())
                            .map(|_| registry)
                    });
                    self.native_results.insert(request.id, result);
                }
                RequestKind::CheckImage { .. } => {
                    self.native_results.insert(request.id, result);
                }
                RequestKind::ReadAccounts => {
                    if lock(&self.services).set_accounts(&request.provider, result) {
                        self.changed();
                    }
                }
                RequestKind::GetSession { .. }
                | RequestKind::SignIn { .. }
                | RequestKind::SignOut { .. } => self.finish_account_request(request, result),
            },
        }
    }

    /// The user signed in or out, or could not. What the provider returned holds a token, so it
    /// goes no further.
    fn finish_account_request(&mut self, request: ServiceRequest, result: Result<Value, String>) {
        let result = result.map(|_| Value::Null);
        if !self.unanswered.remove(&request.id) {
            self.native_results.insert(request.id, result.clone());
        } else if let Err(text) = &result {
            let _ = self.events.send(HostEvent::Message {
                extension: request.provider.owner.clone(),
                level: Level::Error,
                text: text.clone(),
            });
        }
        if result.is_ok() {
            lock(&self.services).read_accounts(request.provider);
        }
    }

    /// Calls an internal SDK method with one JSON array containing its arguments.
    fn notify(ext: &Loaded, method: &str, payload: &str) {
        match &ext.code {
            Code::Js(context) => {
                let _ = context.with(|ctx| -> Result<(), String> {
                    let sdk: rquickjs::Object<'_> =
                        ctx.globals().get("__sdk").map_err(|e| describe(&ctx, &e))?;
                    let function: Function<'_> = sdk.get(method).map_err(|e| describe(&ctx, &e))?;
                    function
                        .call::<_, ()>((payload,))
                        .map_err(|e| describe(&ctx, &e))
                });
            }
            Code::Wasm(wasm) => {
                let Ok(payload) = serde_json::from_str::<Value>(payload) else {
                    return;
                };
                match method {
                    "completeRequest" => {
                        let Some(parts) = payload.as_array().map(Vec::as_slice) else {
                            return;
                        };
                        let [id, result, error] = parts else {
                            return;
                        };
                        let (Some(id), Some(result)) = (id.as_u64(), result.as_str()) else {
                            return;
                        };
                        let error = error.as_str().filter(|error| !error.is_empty());
                        let _ = wasm.borrow_mut().complete_request(id, result, error);
                    }
                    "authenticationChanged" => {
                        let Some(provider) = payload.get("provider") else {
                            return;
                        };
                        let _ = wasm
                            .borrow_mut()
                            .authentication_changed(&provider.to_string());
                    }
                    "registryChanged" => {
                        let Some(parts) = payload.as_array().map(Vec::as_slice) else {
                            return;
                        };
                        let [kind, registry] = parts else {
                            return;
                        };
                        let (Some(kind), Some(registry)) = (kind.as_str(), registry.as_str())
                        else {
                            return;
                        };
                        let _ = wasm.borrow_mut().registry_changed(kind, registry);
                    }
                    _ => {}
                }
            }
            Code::None => {}
        }
    }

    fn create_registry(&mut self, provider: &str, options: Value) -> Result<Value, String> {
        let id = lock(&self.services).create_registry(provider, options)?;
        self.answer(id, "the registry provider")
    }

    fn check_image(&mut self, checker: &str, image: Value) -> Result<Value, String> {
        let id = lock(&self.services).request_image_check(checker, image)?;
        self.answer(id, "the image checker")
    }

    /// What `who` answers to a request of the user. One that still waits for something once
    /// nothing is left to do here is given up.
    fn answer(&mut self, id: u64, who: &str) -> Result<Value, String> {
        self.pump();
        if let Some(result) = self.native_results.remove(&id) {
            return result;
        }
        let error = format!("{who} did not finish");
        lock(&self.services).cancel_request(id);
        if let Some(request) = self.pending_requests.remove(&id) {
            self.finish_request(request, Err(error.clone()));
        }
        self.native_results.remove(&id).unwrap_or(Err(error))
    }

    /// Signs the user in or out. Returns whether that is done, or still up to the extension.
    fn account_request(&mut self, provider: &str, kind: RequestKind) -> Result<bool, String> {
        let id = lock(&self.services).request_account(provider, kind)?;
        self.pump();
        if let Some(result) = self.native_results.remove(&id) {
            return result.map(|_| true);
        }
        self.unanswered.insert(id);
        Ok(false)
    }

    fn settle_unavailable_requests(&mut self) {
        let services = lock(&self.services);
        let ids: Vec<u64> = self
            .pending_requests
            .iter()
            .filter(|(_, request)| !services.provider_is_current(&request.provider))
            .map(|(id, _)| *id)
            .collect();
        drop(services);
        for id in ids {
            if let Some(request) = self.pending_requests.remove(&id) {
                let error = format!("provider {} is no longer registered", request.provider.id);
                self.finish_request(request, Err(error));
            }
        }
    }

    fn cancel_requests(&mut self, matches: impl Fn(&ServiceRequest) -> bool, reason: &str) {
        let ids: Vec<u64> = self
            .pending_requests
            .iter()
            .filter(|(_, request)| matches(request))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            if let Some(request) = self.pending_requests.remove(&id) {
                self.finish_request(request, Err(reason.to_owned()));
            }
        }
    }

    /// Runs the runtime's queued jobs until the queue is empty or a job throws (the rest then
    /// run on the next pump). Jobs only come from JavaScript extensions, and the queue belongs
    /// to the whole runtime, so draining it through any one of their contexts runs all of them.
    fn drain_jobs(&self) {
        if let Some(context) = self.loaded.iter().find_map(|l| match &l.code {
            Code::Js(context) => Some(context),
            Code::Wasm(_) | Code::None => None,
        }) {
            context.with(|ctx| {
                let _ = ctx.drain_jobs();
            });
        }
    }

    /// Tells running JavaScript extensions that a configuration key changed.
    fn notify_config(&self, key: &str) {
        for l in &self.loaded {
            match &l.code {
                Code::Js(ctx) => {
                    let _ = ctx.with(|ctx| -> Result<(), String> {
                        let sdk: rquickjs::Object<'_> =
                            ctx.globals().get("__sdk").map_err(|e| describe(&ctx, &e))?;
                        let f: Function<'_> =
                            sdk.get("configChanged").map_err(|e| describe(&ctx, &e))?;
                        f.call::<_, ()>((key,)).map_err(|e| describe(&ctx, &e))
                    });
                }
                Code::Wasm(w) => {
                    let _ = w.borrow_mut().configuration_changed(key);
                }
                Code::None => {}
            }
        }
        self.changed();
    }

    fn find(&self, id: &str) -> Result<&Loaded, String> {
        self.loaded
            .iter()
            .find(|l| l.id() == id)
            .ok_or_else(|| format!("unknown extension {id}"))
    }

    fn list(&self) -> Vec<ExtensionInfo> {
        let store = lock(&self.store);
        self.loaded
            .iter()
            .map(|l| {
                let registered = lock(&l.shared.registered);
                let contributes = &l.manifest.contributes;
                let mut commands: Vec<CommandInfo> = contributes
                    .commands
                    .iter()
                    .map(|c| CommandInfo {
                        id: c.command.clone(),
                        title: if c.title.is_empty() {
                            c.command.clone()
                        } else {
                            c.title.clone()
                        },
                        registered: registered.contains(&c.command),
                    })
                    .collect();
                for id in registered.iter() {
                    if !commands.iter().any(|c| &c.id == id) {
                        commands.push(CommandInfo {
                            id: id.clone(),
                            title: id.clone(),
                            registered: true,
                        });
                    }
                }
                let menus = contributes
                    .menus
                    .iter()
                    .flat_map(|(menu, items)| {
                        items.iter().map(|m| {
                            let title = if m.title.is_empty() {
                                commands
                                    .iter()
                                    .find(|c| c.id == m.command)
                                    .map_or_else(|| m.command.clone(), |c| c.title.clone())
                            } else {
                                m.title.clone()
                            };
                            let (when, when_error) = if m.when.trim().is_empty() {
                                (None, None)
                            } else {
                                match When::parse(&m.when) {
                                    Ok(w) => (Some(w), None),
                                    Err(e) => (None, Some(e.to_string())),
                                }
                            };
                            MenuInfo {
                                menu: menu.clone(),
                                command: m.command.clone(),
                                title,
                                registered: registered.contains(&m.command),
                                when,
                                when_error,
                            }
                        })
                    })
                    .collect();
                drop(registered);
                let configuration = contributes
                    .configuration
                    .iter()
                    .flat_map(|section| {
                        section.properties.iter().map(|(key, p)| {
                            let explicit = store.explicit(key);
                            ConfigField {
                                key: key.clone(),
                                section: section.title.clone(),
                                kind: match p.kind_name() {
                                    "boolean" => ConfigKind::Boolean,
                                    "string" => ConfigKind::String,
                                    "number" => ConfigKind::Number,
                                    "integer" => ConfigKind::Integer,
                                    _ => ConfigKind::Other,
                                },
                                description: p.text().to_owned(),
                                default: p.default.clone(),
                                value: store.get(key),
                                modified: explicit.is_some(),
                                choices: p.choices.clone(),
                                minimum: p.minimum,
                                maximum: p.maximum,
                                hidden: p.hidden,
                            }
                        })
                    })
                    .collect();
                let failure = lock(&l.shared.failure).clone();
                let state = match (&l.state, failure) {
                    (ExtState::Active, Some(e)) => ExtState::Failed(e),
                    (s, _) => s.clone(),
                };
                let services = lock(&self.services);
                let registry_logins = services.logins_of(&l.id());
                let registry_providers = services.registry_providers_of(&l.id());
                let mut sign_ins = services.sign_ins_of(&l.id());
                let mut image_checkers = services.image_checkers_of(&l.id());
                drop(services);
                for checker in &mut image_checkers {
                    if checker.label.is_empty() {
                        l.manifest.title().clone_into(&mut checker.label);
                    }
                }
                for wanted in sign_ins.iter_mut().flat_map(|sign_in| &mut sign_in.wanted) {
                    if let Ok(caller) = self.find(&wanted.extension) {
                        caller.manifest.title().clone_into(&mut wanted.extension);
                    }
                }
                ExtensionInfo {
                    id: l.id(),
                    name: l.manifest.title().to_owned(),
                    version: l.manifest.version.clone(),
                    description: l.manifest.description.clone(),
                    path: l.path.clone(),
                    kind: l.manifest.kind(),
                    state,
                    commands,
                    menus,
                    providers: lock(&l.shared.providers).clone(),
                    registries: lock(&l.shared.registries).clone(),
                    registry_logins,
                    registry_providers,
                    sign_ins,
                    image_checkers,
                    configuration,
                }
            })
            .collect()
    }

    fn active<'a>(&'a self, extension: &str) -> Result<&'a Loaded, String> {
        let ext = self.find(extension)?;
        match &ext.state {
            ExtState::Disabled => Err(format!("{extension} is disabled")),
            _ if matches!(ext.code, Code::None) => Err(format!("{extension} is not running")),
            _ => Ok(ext),
        }
    }

    fn execute(&mut self, extension: &str, command: &str, args: &Value) -> Result<(), String> {
        let ext = self.active(extension)?;
        let shared = Arc::clone(&ext.shared);
        if !lock(&ext.shared.registered).contains(command) {
            return Err(format!(
                "command {command} is not registered by {extension}"
            ));
        }
        let result = match &ext.code {
            Code::Js(context) => context.with(|ctx| {
                let sdk: rquickjs::Object<'_> =
                    ctx.globals().get("__sdk").map_err(|e| describe(&ctx, &e))?;
                let execute: Function<'_> = sdk.get("execute").map_err(|e| describe(&ctx, &e))?;
                execute
                    .call::<_, ()>((command, args.to_string()))
                    .map_err(|e| describe(&ctx, &e))
            }),
            Code::Wasm(w) => w
                .borrow_mut()
                .execute_command(command, &args.to_string())
                .map_err(|e| e.to_string()),
            Code::None => unreachable!("checked by active()"),
        };
        self.pump();
        let failure = lock(&shared.failure).take();
        if let Some(msg) = failure {
            return Err(msg);
        }
        result
    }

    fn lifecycle(&mut self, extension: &str, provider: &str, action: &str) -> Result<(), String> {
        let ext = self.active(extension)?;
        let shared = Arc::clone(&ext.shared);
        let controllable = lock(&ext.shared.providers)
            .iter()
            .any(|p| p.id == provider && p.can_control);
        if !controllable {
            return Err(format!("provider {provider} has no lifecycle"));
        }
        if !matches!(action, "start" | "stop") {
            return Err(format!("unknown lifecycle action {action}"));
        }
        let result = match &ext.code {
            Code::Js(context) => context.with(|ctx| {
                let sdk: rquickjs::Object<'_> =
                    ctx.globals().get("__sdk").map_err(|e| describe(&ctx, &e))?;
                let f: Function<'_> = sdk.get("lifecycle").map_err(|e| describe(&ctx, &e))?;
                f.call::<_, ()>((provider, action))
                    .map_err(|e| describe(&ctx, &e))
            }),
            Code::Wasm(w) => w
                .borrow_mut()
                .provider_lifecycle(provider, action)
                .map_err(|e| e.to_string()),
            Code::None => unreachable!("checked by active()"),
        };
        self.pump();
        let failure = lock(&shared.failure).take();
        if let Some(msg) = failure {
            return Err(msg);
        }
        result
    }

    fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        let path = self.find(id)?.path.clone();
        lock(&self.store).set_disabled(id, !enabled)?;
        self.load_dir(&path);
        Ok(())
    }

    fn install_folder(&mut self, src: &Path) -> Result<String, String> {
        let manifest = install::validate(src)?;
        let id = manifest.id();
        let target = self.dir.join(install::dir_name(&manifest));
        if let Some(existing) = self.loaded.iter().find(|l| l.id() == id)
            && existing.path != target
        {
            return Err(format!(
                "{id} is already installed at {}; uninstall it first",
                existing.path.display()
            ));
        }
        // Stop the old version first so its files are not in use while being replaced.
        self.drop_dir(&target, false);
        let installed = install::install_folder(&self.dir, src);
        match installed {
            Ok((_, dest)) => {
                // A fresh install starts enabled, even if an earlier copy had been disabled.
                lock(&self.store).set_disabled(&id, false)?;
                self.load_dir(&dest);
                Ok(id)
            }
            Err(e) => {
                if target.join("package.json").is_file() {
                    self.load_dir(&target);
                }
                Err(e)
            }
        }
    }

    fn uninstall(&mut self, id: &str) -> Result<(), String> {
        let path = self.find(id)?.path.clone();
        self.drop_dir(&path, true);
        if let Err(e) = install::uninstall(&self.dir, &path) {
            self.load_dir(&path);
            return Err(e);
        }
        lock(&self.store).set_disabled(id, false)?;
        self.changed();
        Ok(())
    }

    fn set_config(&mut self, key: &str, value: Value) -> Result<(), String> {
        lock(&self.store).set(key, value)?;
        self.notify_config(key);
        self.pump();
        Ok(())
    }
}

pub fn describe(ctx: &Ctx<'_>, err: &rquickjs::Error) -> String {
    if matches!(err, rquickjs::Error::Exception) {
        let caught = ctx.catch();
        if let Some(ex) = caught.as_exception() {
            let msg = ex.message().unwrap_or_default();
            return match ex.stack() {
                Some(stack) if !stack.is_empty() => format!("{msg}\n{stack}"),
                _ => msg,
            };
        }
        if let Some(s) = caught.as_string().and_then(|s| s.to_string().ok()) {
            return s;
        }
    }
    err.to_string()
}
