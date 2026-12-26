//! The `Engine` entity: owns the latest Podman snapshot and connection state.
//!
//! All blocking I/O (CLI + socket) happens on GPUI's background executor; views only ever read
//! the cached [`Snapshot`] and call `run_op` / `start_machine` / `stop_machine` to mutate things.

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{Context, Subscription, Task};
use skie_podman::{
    Client, Error, Remote, Secret, SshConnection, SshProblem,
    events::{self, Update},
    machine::{self, Machine},
    models::{Container, Image, Info, Network, Pod, Volume},
};

use crate::{remotes, settings, tasks::TaskLog};

/// While `/libpod/events` is live, polling is only a safety net for anything events miss.
const FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// A burst of events (a container start emits several) triggers one refresh.
const EVENT_DEBOUNCE: Duration = Duration::from_millis(150);
/// How many connection changes to remember.
const HISTORY: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Connecting,
    NoPodman,
    /// Podman is installed, but this platform needs a VM and none exists yet.
    NoMachine,
    MachineStopped(String),
    MachineStarting(String),
    Unreachable(String),
    /// The chosen SSH engine cannot be used, and why.
    Ssh(SshProblem),
    Running,
}

impl Connection {
    /// One line for the tray, the Troubleshooting page and its report.
    pub fn summary(&self) -> String {
        match self {
            Self::Connecting => "Connecting to Podman…".to_owned(),
            Self::NoPodman => "Podman is not installed".to_owned(),
            Self::NoMachine => "No Podman machine yet".to_owned(),
            Self::MachineStopped(n) => format!("Machine {n} is stopped"),
            Self::MachineStarting(n) => format!("Starting machine {n}…"),
            Self::Unreachable(_) => "Podman is not responding".to_owned(),
            Self::Ssh(_) => "The SSH engine is not connected".to_owned(),
            Self::Running => "Podman is running".to_owned(),
        }
    }
}

/// When the connection became what it was next.
pub struct Change {
    pub at: SystemTime,
    pub to: Connection,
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

/// What the user says to a login that needs them.
pub enum Answer {
    /// The password or key passphrase, and whether to save it in the system keychain.
    Secret { secret: String, remember: bool },
    /// The server's key with this fingerprint is the right one.
    Trust(String),
    /// Try again.
    Retry,
}

/// The SSH engine in use. Connecting blocks, so `login` is only ever locked in the background.
struct Chosen {
    connection: SshConnection,
    login: Arc<Mutex<Remote>>,
    answer: Option<Answer>,
}

/// Where a poll looks for the engine.
enum Source {
    /// On this computer: at the socket from the settings, or wherever it is found.
    Local(Option<PathBuf>),
    Ssh(Arc<Mutex<Remote>>, Option<Answer>),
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
    /// The last changes of `connection`, oldest first, for the Troubleshooting page.
    pub history: VecDeque<Change>,
    client: Option<Client>,
    remote: Option<Chosen>,
    /// The machines changed while an SSH engine is in use, whose polls do not list them.
    list_machines: bool,
    /// The current connection, shared with the extension host and event threads.
    shared_client: Arc<Mutex<Option<Client>>>,
    refreshing: bool,
    /// Bumped by [`Engine::reconnect`]; a poll started under an older generation is discarded.
    generation: u64,
    /// An event or action arrived while a refresh was in flight: refresh again when it ends.
    stale: bool,
    refresh_scheduled: bool,
    /// Set once the app is quitting.
    stop: Arc<AtomicBool>,
    _poll: Task<()>,
    _events: Task<()>,
    _quit: Subscription,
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
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, mut rx) = mpsc::unbounded::<Update>();
        {
            let (shared, stop) = (Arc::clone(&shared_client), Arc::clone(&stop));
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
            history: VecDeque::new(),
            client: None,
            remote: remotes::startup(cx).map(|engine| choose(engine, cx)),
            list_machines: true,
            shared_client,
            refreshing: false,
            generation: 0,
            stale: false,
            refresh_scheduled: false,
            stop,
            _poll: poll,
            _events: events,
            // Nothing is dropped when an app quits, but an SSH engine has to be left properly.
            _quit: cx.on_app_quit(|this, _| {
                this.stop.store(true, Ordering::Relaxed);
                // Other threads may still hold the client, so dropping it here is not enough.
                if let Some(client) = &this.client {
                    client.close();
                }
                async {}
            }),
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

    /// The SSH engine in use, connected or not.
    pub fn remote(&self) -> Option<&SshConnection> {
        self.remote.as_ref().map(|chosen| &chosen.connection)
    }

    /// Switches to an SSH engine, or back to the one on this computer.
    pub fn use_remote(&mut self, connection: Option<SshConnection>, cx: &mut Context<'_, Self>) {
        if self.remote() != connection.as_ref() {
            self.remote = connection.map(|engine| choose(engine, cx));
            self.snapshot = Snapshot::default();
        }
        self.reconnect(cx);
    }

    /// Goes on logging in to the SSH engine with what the user said.
    pub fn answer_remote(&mut self, answer: Answer, cx: &mut Context<'_, Self>) {
        if let Some(chosen) = &mut self.remote {
            chosen.answer = Some(answer);
            self.restart_poll(cx);
        }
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
        let source = match &mut self.remote {
            Some(chosen) => Source::Ssh(Arc::clone(&chosen.login), chosen.answer.take()),
            None => Source::Local(settings::get(cx).socket_override()),
        };
        let list_machines = std::mem::take(&mut self.list_machines);
        let stop = Arc::clone(&self.stop);
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { poll(client, source, list_machines, &stop) })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    // Another engine was chosen meanwhile, and a newer poll is looking for it.
                    // Leaving an SSH engine waits for its processes.
                    cx.background_executor()
                        .spawn(async move { drop(result) })
                        .detach();
                    return;
                }
                this.refreshing = false;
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

    /// Drops the current connection and looks for the engine again (after settings changed, or
    /// because the user asked).
    pub fn reconnect(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(chosen) = &mut self.remote {
            chosen.answer = Some(Answer::Retry);
        }
        self.restart_poll(cx);
    }

    /// Starts over without waiting for a poll that is under way: an SSH server that does not
    /// answer can keep one busy for a while.
    fn restart_poll(&mut self, cx: &mut Context<'_, Self>) {
        self.generation += 1;
        self.refreshing = false;
        self.list_machines = true;
        self.events_live = false;
        self.connection = Connection::Connecting;
        let old = self.leave();
        cx.background_executor()
            .spawn(async move { drop(old) })
            .detach();
        self.refresh(cx);
        cx.notify();
    }

    /// Gives up the connection. An SSH engine's ends when the result is dropped, which waits for
    /// its processes.
    fn leave(&mut self) -> [Option<Client>; 2] {
        let shared = self.shared_client.lock().ok().and_then(|mut c| c.take());
        [self.client.take(), shared]
    }

    /// After something changed a machine: find out what that means for the connection.
    fn machines_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.list_machines = true;
        // An SSH engine has nothing to do with the machines here.
        if self.remote.is_none() {
            self.client = None;
        }
        self.refresh(cx);
        cx.notify();
    }

    fn remember(&mut self) {
        if self.history.back().map(|c| &c.to) == Some(&self.connection) {
            return;
        }
        if self.history.len() == HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(Change {
            at: SystemTime::now(),
            to: self.connection.clone(),
        });
    }

    fn apply(&mut self, r: PollResult) {
        self.connection = r.connection;
        self.remember();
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
                this.machines_changed(cx);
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
        if start {
            self.run_machine(name, "Start", true, machine::start_machine, cx);
        } else {
            self.run_machine(name, "Stop", false, machine::stop_machine, cx);
        }
    }

    pub fn restart_machine(&mut self, name: String, cx: &mut Context<'_, Self>) {
        self.run_machine(name, "Restart", true, machine::restart_machine, cx);
    }

    fn run_machine(
        &mut self,
        name: String,
        verb: &str,
        starts: bool,
        op: fn(&str) -> skie_podman::Result<()>,
        cx: &mut Context<'_, Self>,
    ) {
        let key = format!("machine:{name}");
        if !self.busy.insert(key.clone()) {
            return;
        }
        if starts && self.remote.is_none() {
            self.connection = Connection::MachineStarting(name.clone());
            self.remember();
        }
        let id = self.tasks.start(format!("{verb} machine {name}"));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { op(&name) })
                .await;
            this.update(cx, |this, cx| {
                this.busy.remove(&key);
                this.tasks.finish(id, result.map_err(|e| e.to_string()));
                this.machines_changed(cx);
            })
            .ok();
        })
        .detach();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn choose(connection: SshConnection, cx: &gpui::App) -> Chosen {
    Chosen {
        login: Arc::new(Mutex::new(remotes::login(connection.clone(), cx))),
        connection,
        answer: None,
    }
}

/// Blocking: reuse the previous connection if it still answers, else look for the engine.
fn poll(
    previous: Option<Client>,
    source: Source,
    list_machines: bool,
    stop: &AtomicBool,
) -> PollResult {
    match source {
        Source::Local(socket) => poll_local(previous, socket),
        Source::Ssh(login, answer) => poll_ssh(previous, &login, answer, list_machines, stop),
    }
}

fn poll_ssh(
    previous: Option<Client>,
    login: &Mutex<Remote>,
    answer: Option<Answer>,
    list_machines: bool,
    stop: &AtomicBool,
) -> PollResult {
    let result = |connection, snapshot, client| PollResult {
        connection,
        podman_version: None,
        // They are still there to manage, whichever engine is in use.
        machines: list_machines
            .then(|| machine::list_machines().ok())
            .flatten(),
        snapshot,
        client,
    };
    let failed = |error| match error {
        Error::Ssh { problem, .. } => result(Connection::Ssh(problem), None, None),
        other => result(
            Connection::Ssh(SshProblem::Failed(other.to_string())),
            None,
            None,
        ),
    };
    if answer.is_none()
        && let Some(client) = previous
        && client.ping().is_ok()
        && let Ok(snapshot) = fetch(&client)
    {
        return result(Connection::Running, Some(snapshot), Some(client));
    }
    // An app that is quitting closes its connection, and must not open another.
    if stop.load(Ordering::Relaxed) {
        return result(Connection::Connecting, None, None);
    }
    let connected = {
        let mut login = login.lock().unwrap_or_else(PoisonError::into_inner);
        match answer {
            Some(Answer::Secret { secret, remember }) => login.answer(secret, remember),
            Some(Answer::Trust(fingerprint)) => login.trust(fingerprint),
            Some(Answer::Retry) => login.retry(),
            None => {}
        }
        login.connect()
    };
    let client = match connected {
        Ok(client) => client,
        Err(error) => return failed(error),
    };
    match fetch(&client) {
        Ok(snapshot) => result(Connection::Running, Some(snapshot), Some(client)),
        Err(error) => failed(error),
    }
}

fn poll_local(previous: Option<Client>, socket_override: Option<PathBuf>) -> PollResult {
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
    let listed = machine::list_machines();
    // Fails on hosts without `podman machine` (native Linux); that's fine. Elsewhere it must not
    // pass for having no machine.
    let list_error = listed
        .as_ref()
        .err()
        .filter(|_| machine::machines_supported())
        .map(ToString::to_string);
    let machines = listed.unwrap_or_default();
    let custom = socket_override.is_some();
    let candidates =
        socket_override.map_or_else(|| machine::socket_candidates(&machines), |path| vec![path]);
    let client = candidates
        .into_iter()
        .map(Client::new)
        .find(|c| c.ping().is_ok());

    let Some(client) = client else {
        let connection = match machine::default_machine(&machines) {
            // Whatever the machines are doing, they are not what Skie was told to use.
            _ if custom => {
                Connection::Unreachable("The engine socket from Settings does not answer.".into())
            }
            None if let Some(e) = list_error => Connection::Unreachable(e),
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
