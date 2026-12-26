//! The `Engine` entity: owns the latest Podman snapshot and connection state.
//!
//! All blocking I/O (CLI + socket) happens on GPUI's background executor; views only ever read
//! the cached [`Snapshot`] and call `run_op` / `start_machine` / `stop_machine` to mutate things.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{Context, Task};
use skie_podman::{
    Client, Secret,
    events::{self, Update},
    machine::{self, Machine},
    models::{Container, Image, Info, Network, Pod, Volume},
};

use crate::{settings, tasks::TaskLog};

/// While `/libpod/events` is live, polling is only a safety net for anything events miss.
const FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// A burst of events (a container start emits several) triggers one refresh.
const EVENT_DEBOUNCE: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub secrets: Vec<Secret>,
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
    /// Long-running operations, shown on the Tasks page.
    pub tasks: TaskLog,
    /// Errors that are not tied to a task (form validation, no connection).
    pub last_error: Option<String>,
    /// True while the `/libpod/events` stream is connected.
    pub events_live: bool,
    client: Option<Client>,
    /// The current connection, shared with the extension host and event threads.
    shared_client: Arc<Mutex<Option<Client>>>,
    refreshing: bool,
    /// Bumped by [`Engine::reconnect`]; a poll started under an older generation is discarded.
    generation: u64,
    /// An event or action arrived while a refresh was in flight: refresh again when it ends.
    stale: bool,
    refresh_scheduled: bool,
    stop_events: Arc<AtomicBool>,
    _poll: Task<()>,
    _events: Task<()>,
}

impl Engine {
    pub fn new(cx: &mut Context<'_, Self>) -> Self {
        let poll = cx.spawn(async move |this, cx| {
            loop {
                // The interval is a user setting, so it is re-read on every tick.
                let Ok((interval, live)) = this.update(cx, |this, cx| {
                    this.refresh(cx);
                    (settings::get(cx).poll_interval(), this.events_live)
                }) else {
                    break;
                };
                // With the event stream live, polling is only a safety net.
                let wait = if live {
                    interval.max(FALLBACK_POLL_INTERVAL)
                } else {
                    interval
                };
                cx.background_executor().timer(wait).await;
            }
        });

        // The event stream blocks, so it lives on its own thread and reports through a channel.
        let shared_client: Arc<Mutex<Option<Client>>> = Arc::default();
        let stop_events = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::unbounded::<Update>();
        {
            let (shared, stop) = (Arc::clone(&shared_client), Arc::clone(&stop_events));
            let spawned = std::thread::Builder::new()
                .name("skie-events".into())
                .spawn(move || {
                    events::watch(
                        || shared.lock().ok().and_then(|c| c.clone()),
                        &stop,
                        |update| {
                            if tx.unbounded_send(update).is_err() {
                                stop.store(true, Ordering::Relaxed);
                            }
                        },
                    );
                });
            if let Err(e) = spawned {
                eprintln!("skie: could not start the event thread: {e}; falling back to polling");
            }
        }
        let events = cx.spawn(async move |this, cx| {
            while let Some(update) = rx.next().await {
                if this
                    .update(cx, |this, cx| this.on_stream_update(update, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        Self {
            connection: Connection::Connecting,
            snapshot: Snapshot::default(),
            machines: Vec::new(),
            podman_version: None,
            busy: HashSet::new(),
            tasks: TaskLog::default(),
            last_error: None,
            events_live: false,
            client: None,
            shared_client,
            refreshing: false,
            generation: 0,
            stale: false,
            refresh_scheduled: false,
            stop_events,
            _poll: poll,
            _events: events,
        }
    }

    fn on_stream_update(&mut self, update: Update, cx: &mut Context<'_, Self>) {
        match update {
            Update::Connected => {
                self.events_live = true;
                // Whatever happened while the stream was down is missed: resync from scratch.
                self.refresh(cx);
            }
            Update::Event(ev) => {
                if ev.affects_lists() {
                    self.schedule_refresh(cx);
                }
            }
            Update::Disconnected(_) => {
                self.events_live = false;
                // Probably the VM went away: find out now instead of at the next poll tick.
                self.refresh(cx);
            }
        }
        cx.notify();
    }

    /// Debounced refresh: collapses an event burst into a single snapshot fetch.
    fn schedule_refresh(&mut self, cx: &Context<'_, Self>) {
        if self.refresh_scheduled {
            return;
        }
        self.refresh_scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(EVENT_DEBOUNCE).await;
            this.update(cx, |this, cx| {
                this.refresh_scheduled = false;
                this.refresh(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn client(&self) -> Option<Client> {
        self.client.clone()
    }

    /// A provider closure for the extension host.
    pub fn client_provider(&self) -> skie_extensions::EngineProvider {
        let shared = Arc::clone(&self.shared_client);
        Arc::new(move || shared.lock().ok().and_then(|c| c.clone()))
    }

    pub fn is_running(&self) -> bool {
        self.connection == Connection::Running
    }

    pub fn is_busy(&self, key: &str) -> bool {
        self.busy.contains(key)
    }

    pub fn dismiss_error(&mut self, cx: &mut Context<'_, Self>) {
        self.last_error = None;
        cx.notify();
    }

    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if self.refreshing {
            self.stale = true;
            return;
        }
        self.refreshing = true;
        self.stale = false;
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
                if std::mem::take(&mut this.stale) {
                    this.refresh(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Drops the current connection and rediscovers the engine (after settings changed).
    pub fn reconnect(&mut self, cx: &mut Context<'_, Self>) {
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
            (*shared).clone_from(&self.client);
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
    /// The operation is recorded as a task, titled from its busy key. Prefer `run_task` with a
    /// readable title; this stays for callers that only have a key.
    #[allow(dead_code, reason = "kept for callers that only have a busy key")]
    pub fn run_op(
        &mut self,
        key: impl Into<String>,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(Client) -> skie_podman::Result<()> + Send + 'static,
    ) {
        let key = key.into();
        self.run_task(key.replace(':', " "), vec![key], cx, op);
    }

    /// Runs `op` as a tracked task. `keys` mark the objects it touches as busy (so their buttons
    /// disable) until it finishes; the task is listed on the Tasks page and a failure toasts.
    pub fn run_task<E: ToString + Send + 'static>(
        &mut self,
        title: impl Into<String>,
        keys: Vec<String>,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(Client) -> Result<(), E> + Send + 'static,
    ) {
        let Some(client) = self.client.clone() else {
            self.last_error = Some("Podman is not connected".into());
            cx.notify();
            return;
        };
        if keys.iter().any(|k| self.busy.contains(k)) {
            return;
        }
        self.busy.extend(keys.iter().cloned());
        let id = self.tasks.start(title);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { op(client) })
                .await;
            this.update(cx, |this, cx| {
                for k in &keys {
                    this.busy.remove(k);
                }
                this.tasks.finish(id, result.map_err(|e| e.to_string()));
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
        cx: &mut Context<'_, Self>,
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

    pub fn dismiss_task(&mut self, id: u64, cx: &mut Context<'_, Self>) {
        self.tasks.dismiss(id);
        cx.notify();
    }

    pub fn clear_finished_tasks(&mut self, cx: &mut Context<'_, Self>) {
        self.tasks.clear_finished();
        cx.notify();
    }

    pub fn set_machine_running(&mut self, name: String, start: bool, cx: &mut Context<'_, Self>) {
        let key = format!("machine:{name}");
        if !self.busy.insert(key.clone()) {
            return;
        }
        if start {
            self.connection = Connection::MachineStarting(name.clone());
        }
        let id = self.tasks.start(format!(
            "{} machine {name}",
            if start { "Start" } else { "Stop" }
        ));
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
                this.tasks.finish(id, result.map_err(|e| e.to_string()));
                this.client = None;
                this.refresh(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop_events.store(true, Ordering::Relaxed);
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
    let candidates =
        socket_override.map_or_else(|| machine::socket_candidates(&machines), |path| vec![path]);
    let client = candidates
        .into_iter()
        .map(Client::new)
        .find(|c| c.ping().is_ok());

    let Some(client) = client else {
        let default = machines
            .iter()
            .find(|m| m.default)
            .or_else(|| machines.first());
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
        // Not worth taking the whole app offline for, should an engine not have them.
        secrets: client.secrets().unwrap_or_default(),
    })
}
