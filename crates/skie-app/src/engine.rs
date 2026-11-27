//! The `Engine` entity: owns the latest Podman snapshot and connection state.
//!
//! All blocking I/O (CLI + socket) happens on GPUI's background executor; views only ever read
//! the cached [`Snapshot`] and call `run_op` / `start_machine` / `stop_machine` to mutate things.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use crate::settings;
use gpui::{Context, Task};
use skie_podman::{
    Client,
    machine::{self, Machine},
    models::{Container, Image, Info, Network, Pod, Volume},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    NoPodman,
    /// Podman is installed, but this platform needs a VM and none exists yet.
    NoMachine,
    MachineStopped(String),
    MachineStarting(String),
    Unreachable(String),
    Running,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub info: Info,
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub pods: Vec<Pod>,
    pub volumes: Vec<Volume>,
    pub networks: Vec<Network>,
}

struct PollResult {
    connection: Connection,
    podman_version: Option<String>,
    machines: Option<Vec<Machine>>,
    snapshot: Option<Snapshot>,
    client: Option<Client>,
}

pub struct Engine {
    pub connection: Connection,
    pub snapshot: Snapshot,
    pub machines: Vec<Machine>,
    pub podman_version: Option<String>,
    /// Keys (e.g. `container:<id>`) of operations currently in flight.
    pub busy: HashSet<String>,
    pub last_error: Option<String>,
    client: Option<Client>,
    /// The current connection, shared with the extension host thread.
    shared_client: Arc<Mutex<Option<Client>>>,
    refreshing: bool,
    /// Bumped by [`Engine::reconnect`]; a poll started under an older generation is discarded.
    generation: u64,
    _poll: Task<()>,
}

impl Engine {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let poll = cx.spawn(async move |this, cx| {
            loop {
                // The interval is a user setting, so it is re-read on every tick.
                let Ok(interval) = this.update(cx, |this, cx| {
                    this.refresh(cx);
                    settings::get(cx).poll_interval()
                }) else {
                    break;
                };
                cx.background_executor().timer(interval).await;
            }
        });
        Self {
            connection: Connection::Connecting,
            snapshot: Snapshot::default(),
            machines: Vec::new(),
            podman_version: None,
            busy: HashSet::new(),
            last_error: None,
            client: None,
            shared_client: Arc::default(),
            refreshing: false,
            generation: 0,
            _poll: poll,
        }
    }

    pub fn client(&self) -> Option<Client> {
        self.client.clone()
    }

    /// A provider closure for the extension host.
    pub fn client_provider(&self) -> skie_extensions::EngineProvider {
        let shared = self.shared_client.clone();
        Arc::new(move || shared.lock().ok().and_then(|c| c.clone()))
    }

    pub fn is_running(&self) -> bool {
        self.connection == Connection::Running
    }

    pub fn is_busy(&self, key: &str) -> bool {
        self.busy.contains(key)
    }

    pub fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        self.last_error = None;
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing {
            return;
        }
        self.refreshing = true;
        let client = self.client.clone();
        let socket = settings::get(cx).socket_override();
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { poll(client, socket) })
                .await;
            this.update(cx, |this, cx| {
                this.refreshing = false;
                if this.generation != generation {
                    // Settings changed mid-poll; this result describes the old configuration.
                    this.refresh(cx);
                    return;
                }
                this.apply(result);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Drops the current connection and rediscovers the engine (after settings changed).
    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.client = None;
        self.connection = Connection::Connecting;
        self.refresh(cx);
        cx.notify();
    }

    fn apply(&mut self, r: PollResult) {
        self.connection = r.connection;
        self.client = r.client;
        if let Ok(mut shared) = self.shared_client.lock() {
            *shared = self.client.clone();
        }
        if r.podman_version.is_some() {
            self.podman_version = r.podman_version;
        }
        if let Some(m) = r.machines {
            self.machines = m;
        }
        if let Some(s) = r.snapshot {
            self.snapshot = s;
        } else if !self.is_running() {
            self.snapshot = Snapshot::default();
        }
    }

    /// Runs a blocking engine operation on a background thread, then refreshes.
    pub fn run_op(
        &mut self,
        key: impl Into<String>,
        cx: &mut Context<Self>,
        op: impl FnOnce(Client) -> skie_podman::Result<()> + Send + 'static,
    ) {
        let Some(client) = self.client.clone() else {
            self.last_error = Some("Podman is not connected".into());
            cx.notify();
            return;
        };
        let key = key.into();
        if !self.busy.insert(key.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { op(client) })
                .await;
            this.update(cx, |this, cx| {
                this.busy.remove(&key);
                if let Err(e) = result {
                    this.last_error = Some(e.to_string());
                }
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs a blocking `podman machine` operation (create, remove, set…) in the background,
    /// marking `key` busy meanwhile, then reconnects. Errors surface through `last_error`.
    pub fn machine_op(
        &mut self,
        key: impl Into<String>,
        cx: &mut Context<Self>,
        op: impl FnOnce() -> skie_podman::Result<()> + Send + 'static,
    ) {
        let key = key.into();
        if !self.busy.insert(key.clone()) {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { op() }).await;
            this.update(cx, |this, cx| {
                this.busy.remove(&key);
                if let Err(e) = result {
                    this.last_error = Some(e.to_string());
                }
                this.client = None;
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn set_machine_running(&mut self, name: String, start: bool, cx: &mut Context<Self>) {
        let key = format!("machine:{name}");
        if !self.busy.insert(key.clone()) {
            return;
        }
        if start {
            self.connection = Connection::MachineStarting(name.clone());
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if start {
                        machine::start_machine(&name)
                    } else {
                        machine::stop_machine(&name)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy.remove(&key);
                if let Err(e) = result {
                    this.last_error = Some(e.to_string());
                }
                this.client = None;
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Blocking: reuse the previous connection if it still answers, else rediscover the engine.
fn poll(previous: Option<Client>, socket_override: Option<PathBuf>) -> PollResult {
    if let Some(client) = previous
        && client.ping().is_ok()
        && let Ok(snapshot) = fetch(&client)
    {
        return PollResult {
            connection: Connection::Running,
            podman_version: None,
            machines: None,
            snapshot: Some(snapshot),
            client: Some(client),
        };
    }

    // An explicit socket doesn't need the `podman` binary at all (e.g. a remote engine).
    if socket_override.is_none() && machine::find_podman().is_none() {
        return PollResult {
            connection: Connection::NoPodman,
            podman_version: None,
            machines: Some(Vec::new()),
            snapshot: None,
            client: None,
        };
    }

    let podman_version = machine::podman_version().ok();
    // Fails on hosts without `podman machine` (native Linux); that's fine.
    let machines = machine::list_machines().unwrap_or_default();
    let candidates = match socket_override {
        Some(path) => vec![path],
        None => machine::socket_candidates(&machines),
    };
    let client = candidates
        .into_iter()
        .map(Client::new)
        .find(|c| c.ping().is_ok());

    let Some(client) = client else {
        let default = machines.iter().find(|m| m.default).or(machines.first());
        let connection = match default {
            None if machine::machines_supported() => Connection::NoMachine,
            Some(m) if m.starting => Connection::MachineStarting(m.name.clone()),
            Some(m) if !m.running => Connection::MachineStopped(m.name.clone()),
            _ => Connection::Unreachable("The Podman API socket could not be reached.".into()),
        };
        return PollResult {
            connection,
            podman_version,
            machines: Some(machines),
            snapshot: None,
            client: None,
        };
    };

    match fetch(&client) {
        Ok(snapshot) => PollResult {
            connection: Connection::Running,
            podman_version,
            machines: Some(machines),
            snapshot: Some(snapshot),
            client: Some(client),
        },
        Err(e) => PollResult {
            connection: Connection::Unreachable(e.to_string()),
            podman_version,
            machines: Some(machines),
            snapshot: None,
            client: None,
        },
    }
}

fn fetch(client: &Client) -> skie_podman::Result<Snapshot> {
    Ok(Snapshot {
        info: client.info()?,
        // Pod infra containers are an implementation detail; Podman Desktop hides them too.
        containers: client
            .containers()?
            .into_iter()
            .filter(|c| !c.is_infra)
            .collect(),
        images: client.images()?,
        pods: client.pods()?,
        volumes: client.volumes()?,
        networks: client.networks()?,
    })
}
