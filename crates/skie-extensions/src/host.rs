use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

use rquickjs::{Context, Ctx, Function, Runtime};
use serde_json::{Value, json};
use skie_podman::Client;

use crate::manifest::Manifest;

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
    fn parse(s: &str) -> Self {
        match s {
            "info" => Level::Info,
            "warning" | "warn" => Level::Warning,
            "error" => Level::Error,
            _ => Level::Log,
        }
    }
}

/// Things extensions do that the UI should react to.
#[derive(Debug, Clone, PartialEq)]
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
        visible: bool,
    },
    OpenExternal {
        uri: String,
    },
    /// Extensions were (re)loaded or their commands changed; refresh any listing.
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtState {
    Active,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandInfo {
    pub id: String,
    pub title: String,
    /// False when the manifest declares the command but the extension never registered it.
    pub registered: bool,
}

#[derive(Debug, Clone)]
pub struct ExtensionInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub path: PathBuf,
    pub state: ExtState,
    pub commands: Vec<CommandInfo>,
}

enum Request {
    Reload(Sender<()>),
    List(Sender<Vec<ExtensionInfo>>),
    Execute {
        extension: String,
        command: String,
        reply: Sender<Result<(), String>>,
    },
}

/// Cheap, cloneable handle to the host thread.
#[derive(Clone)]
pub struct ExtensionHost {
    requests: Sender<Request>,
}

/// `$SKIE_EXTENSIONS_DIR`, else `~/.skie/extensions`.
pub fn default_extensions_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("SKIE_EXTENSIONS_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".skie/extensions"))
        .unwrap_or_else(|| PathBuf::from(".skie/extensions"))
}

impl ExtensionHost {
    /// Spawns the host thread and loads every extension found directly under `dir`.
    pub fn start(dir: PathBuf, engine: EngineProvider) -> (Self, Receiver<HostEvent>) {
        let (requests, inbox) = mpsc::channel::<Request>();
        let (events_tx, events_rx) = mpsc::channel::<HostEvent>();
        thread::Builder::new()
            .name("skie-extensions".into())
            .spawn(move || {
                let mut state = HostState::new(dir, engine, events_tx);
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
                            reply,
                        } => {
                            let _ = reply.send(state.execute(&extension, &command));
                        }
                    }
                }
            })
            .expect("failed to spawn the extension host thread");
        (Self { requests }, events_rx)
    }

    pub fn reload(&self) {
        let (tx, rx) = mpsc::channel();
        if self.requests.send(Request::Reload(tx)).is_ok() {
            let _ = rx.recv();
        }
    }

    pub fn list(&self) -> Vec<ExtensionInfo> {
        let (tx, rx) = mpsc::channel();
        if self.requests.send(Request::List(tx)).is_err() {
            return Vec::new();
        }
        rx.recv().unwrap_or_default()
    }

    pub fn execute(&self, extension: &str, command: &str) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.requests
            .send(Request::Execute {
                extension: extension.into(),
                command: command.into(),
                reply: tx,
            })
            .map_err(|_| "extension host stopped".to_string())?;
        rx.recv()
            .map_err(|_| "extension host stopped".to_string())?
    }
}

struct Loaded {
    manifest: Manifest,
    path: PathBuf,
    context: Context,
    registered: Rc<RefCell<BTreeSet<String>>>,
    failure: Rc<RefCell<Option<String>>>,
    state: ExtState,
}

struct HostState {
    dir: PathBuf,
    engine: EngineProvider,
    events: Sender<HostEvent>,
    runtime: Runtime,
    loaded: Vec<Loaded>,
}

impl HostState {
    fn new(dir: PathBuf, engine: EngineProvider, events: Sender<HostEvent>) -> Self {
        Self {
            dir,
            engine,
            events,
            runtime: Runtime::new().expect("QuickJS runtime"),
            loaded: Vec::new(),
        }
    }

    fn reload(&mut self) {
        for ext in std::mem::take(&mut self.loaded) {
            let _ = ext
                .context
                .with(|ctx| ctx.eval::<(), _>("try { __sdk.deactivate() } catch (e) {}"));
        }
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.join("package.json").is_file())
                    .collect()
            })
            .unwrap_or_default();
        dirs.sort();
        for dir in dirs {
            let loaded = self.load_one(&dir);
            self.loaded.push(loaded);
        }
        let _ = self.events.send(HostEvent::Changed);
    }

    fn load_one(&self, dir: &Path) -> Loaded {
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
                return self.failed(manifest, dir, e);
            }
        };
        let ext_id = manifest.id();
        let registered = Rc::new(RefCell::new(BTreeSet::new()));
        let failure = Rc::new(RefCell::new(None));

        let context = match Context::full(&self.runtime) {
            Ok(c) => c,
            Err(e) => return self.failed(manifest, dir, e.to_string()),
        };
        let source = match std::fs::read_to_string(manifest.main_path(dir)) {
            Ok(s) => s,
            Err(e) => {
                let path = manifest.main_path(dir);
                return self.failed(manifest, dir, format!("{}: {e}", path.display()));
            }
        };

        let bridge = Bridge {
            extension: ext_id,
            events: self.events.clone(),
            engine: self.engine.clone(),
            registered: registered.clone(),
            failure: failure.clone(),
        };
        let result: Result<(), String> = context.with(|ctx| {
            let host = Function::new(ctx.clone(), move |name: String, args: String| {
                bridge.call(&name, &args)
            })
            .map_err(|e| describe(&ctx, e))?;
            let platform = if cfg!(target_os = "macos") {
                "macos"
            } else if cfg!(windows) {
                "windows"
            } else {
                "linux"
            };
            let prelude: Function = ctx.eval(PRELUDE).map_err(|e| describe(&ctx, e))?;
            let sdk: rquickjs::Object = prelude
                .call((host, platform, dir.display().to_string()))
                .map_err(|e| describe(&ctx, e))?;
            ctx.globals()
                .set("__sdk", sdk)
                .map_err(|e| describe(&ctx, e))?;
            Ok(())
        });
        if let Err(e) = result {
            return self.failed(manifest, dir, e);
        }

        // Load + activate. The source is passed as a JS string value rather than spliced into code.
        let activated: Result<(), String> = context.with(|ctx| {
            let sdk: rquickjs::Object =
                ctx.globals().get("__sdk").map_err(|e| describe(&ctx, e))?;
            let load: Function = sdk.get("load").map_err(|e| describe(&ctx, e))?;
            load.call::<_, ()>((source,))
                .map_err(|e| describe(&ctx, e))?;
            let activate: Function = sdk.get("activate").map_err(|e| describe(&ctx, e))?;
            activate.call::<_, ()>(()).map_err(|e| describe(&ctx, e))?;
            Ok(())
        });
        self.pump();

        let state = match (activated, failure.borrow().clone()) {
            (Err(e), _) | (Ok(()), Some(e)) => ExtState::Failed(e),
            (Ok(()), None) => ExtState::Active,
        };
        Loaded {
            manifest,
            path: dir.to_path_buf(),
            context,
            registered,
            failure,
            state,
        }
    }

    fn failed(&self, manifest: Manifest, dir: &Path, message: String) -> Loaded {
        Loaded {
            manifest,
            path: dir.to_path_buf(),
            context: Context::full(&self.runtime).expect("QuickJS context"),
            registered: Rc::default(),
            failure: Rc::default(),
            state: ExtState::Failed(message),
        }
    }

    /// Runs queued promise jobs (async/await continuations) until the queue is empty.
    fn pump(&self) {
        while matches!(self.runtime.execute_pending_job(), Ok(true)) {}
    }

    fn list(&self) -> Vec<ExtensionInfo> {
        self.loaded
            .iter()
            .map(|l| {
                let registered = l.registered.borrow();
                let mut commands: Vec<CommandInfo> = l
                    .manifest
                    .contributes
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
                let state = match (&l.state, l.failure.borrow().clone()) {
                    (ExtState::Active, Some(e)) => ExtState::Failed(e),
                    (s, _) => s.clone(),
                };
                ExtensionInfo {
                    id: l.manifest.id(),
                    name: l.manifest.title().to_owned(),
                    version: l.manifest.version.clone(),
                    description: l.manifest.description.clone(),
                    path: l.path.clone(),
                    state,
                    commands,
                }
            })
            .collect()
    }

    fn execute(&self, extension: &str, command: &str) -> Result<(), String> {
        let ext = self
            .loaded
            .iter()
            .find(|l| l.manifest.id() == extension)
            .ok_or_else(|| format!("unknown extension {extension}"))?;
        if !ext.registered.borrow().contains(command) {
            return Err(format!(
                "command {command} is not registered by {extension}"
            ));
        }
        let result = ext.context.with(|ctx| {
            let sdk: rquickjs::Object =
                ctx.globals().get("__sdk").map_err(|e| describe(&ctx, e))?;
            let execute: Function = sdk.get("execute").map_err(|e| describe(&ctx, e))?;
            execute
                .call::<_, ()>((command,))
                .map_err(|e| describe(&ctx, e))
        });
        self.pump();
        if let Some(msg) = ext.failure.borrow_mut().take() {
            return Err(msg);
        }
        result
    }
}

fn describe(ctx: &Ctx<'_>, err: rquickjs::Error) -> String {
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

/// The native side of the `host(name, json)` bridge for one extension.
struct Bridge {
    extension: String,
    events: Sender<HostEvent>,
    engine: EngineProvider,
    registered: Rc<RefCell<BTreeSet<String>>>,
    failure: Rc<RefCell<Option<String>>>,
}

impl Bridge {
    fn call(&self, name: &str, args: &str) -> String {
        let args: Value = serde_json::from_str(args).unwrap_or(Value::Null);
        match self.dispatch(name, &args) {
            Ok(v) => json!({ "ok": v }).to_string(),
            Err(e) => json!({ "err": e }).to_string(),
        }
    }

    fn text(args: &Value, key: &str) -> String {
        args.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    }

    fn client(&self) -> Result<Client, String> {
        (self.engine)().ok_or_else(|| "Podman is not connected".to_string())
    }

    fn dispatch(&self, name: &str, args: &Value) -> Result<Value, String> {
        let ext = self.extension.clone();
        let err = |e: skie_podman::Error| e.to_string();
        let to_json = |v: &dyn erased::Ser| v.to_value();
        match name {
            "log" => {
                let _ = self.events.send(HostEvent::Log {
                    extension: ext,
                    level: Level::parse(&Self::text(args, "level")),
                    text: Self::text(args, "text"),
                });
                Ok(Value::Null)
            }
            "message" => {
                let _ = self.events.send(HostEvent::Message {
                    extension: ext,
                    level: Level::parse(&Self::text(args, "level")),
                    text: Self::text(args, "text"),
                });
                Ok(Value::Null)
            }
            "registerCommand" => {
                self.registered.borrow_mut().insert(Self::text(args, "id"));
                let _ = self.events.send(HostEvent::Changed);
                Ok(Value::Null)
            }
            "unregisterCommand" => {
                self.registered.borrow_mut().remove(&Self::text(args, "id"));
                let _ = self.events.send(HostEvent::Changed);
                Ok(Value::Null)
            }
            "statusBar" => {
                let _ = self.events.send(HostEvent::StatusBar {
                    extension: ext,
                    id: Self::text(args, "id"),
                    text: Self::text(args, "text"),
                    tooltip: Self::text(args, "tooltip"),
                    visible: args
                        .get("visible")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true),
                });
                Ok(Value::Null)
            }
            "openExternal" => {
                let _ = self.events.send(HostEvent::OpenExternal {
                    uri: Self::text(args, "uri"),
                });
                Ok(Value::Null)
            }
            "activationFailed" | "commandFailed" => {
                *self.failure.borrow_mut() = Some(Self::text(args, "message"));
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
                .start_container(&Self::text(args, "id"))
                .map(|_| Value::Null)
                .map_err(err),
            "stopContainer" => self
                .client()?
                .stop_container(&Self::text(args, "id"))
                .map(|_| Value::Null)
                .map_err(err),
            "restartContainer" => self
                .client()?
                .restart_container(&Self::text(args, "id"))
                .map(|_| Value::Null)
                .map_err(err),
            "deleteContainer" => self
                .client()?
                .remove_container(&Self::text(args, "id"), true)
                .map(|_| Value::Null)
                .map_err(err),
            "pullImage" => self
                .client()?
                .pull_image(&Self::text(args, "reference"))
                .map(|_| Value::Null)
                .map_err(err),
            other => Err(format!("unknown host call {other}")),
        }
    }
}

mod erased {
    use serde::Serialize;
    use serde_json::Value;

    pub trait Ser {
        fn to_value(&self) -> Value;
    }
    impl<T: Serialize> Ser for T {
        fn to_value(&self) -> Value {
            serde_json::to_value(self).unwrap_or(Value::Null)
        }
    }
}
