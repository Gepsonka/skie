//! The bridge to Podman: a worker thread that owns the connection, and the messages it exchanges
//! with the UI thread.
//!
//! `skie-podman` is blocking, so every call happens off the UI thread. The UI sends [`Command`]s
//! and receives [`Msg`]s; it never touches a socket itself. Three threads cooperate:
//!
//! - the **worker** discovers the engine, takes snapshots and runs actions;
//! - the **events** thread follows `/libpod/events` and asks the worker to refresh;
//! - the worker also refreshes on a slow timer as a safety net;
//! - every operation ([`Op`]) and everything read for one page ([`Load`]) has its own thread;
//! - a **watch** thread keeps the live part of the screen current;
//! - a **log** thread exists while a container's logs are open, pumping them to the UI.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use skie_extensions::{ExtensionHost, ExtensionInfo, HostEvent, RegistryLogins};

use crate::cluster_worker::{self, ClusterCommand, ClusterReport};
use crate::detail::Tab;
use crate::ext_worker::{self, ExtCommand};
use crate::kube_worker::{self, KubeCommand, KubeItems, KubeObject, KubeQuery};
use crate::load::{Load, Loaded};
use crate::local::Local;
use crate::ops::{Hidden, NOT_CONNECTED, Op};
use crate::quadlet_worker::{self, QuadletCommand, QuadletList};
use crate::tasks::TaskEvent;
use crate::watch::{self, Watch};
use skie_kube::KubeContext;
use skie_kube::portforward::{Forward, Forwards};
use skie_kube::resources::Namespace;
use skie_podman::events::{self, Update};
use skie_podman::machine::MachineResources;
use skie_podman::machine::{Machine, MachineSpec};
use skie_podman::models::{Container, Image, Info, Network, Pod, Volume};
use skie_podman::registry::SecretStore as _;
use skie_podman::stats::Totals;
use skie_podman::{
    CancelHandle, Client, LogOptions, LogStream, Programs, Remote, SshConnection, SshProblem,
    machine,
};
use skie_podman::{NetworkSpec, Secret, VolumeSpec};

/// How often to refresh when no event arrived (events normally trigger refreshes sooner).
const FALLBACK_POLL: Duration = Duration::from_secs(30);
/// A burst of events (one container start emits several) triggers a single refresh.
const EVENT_DEBOUNCE: Duration = Duration::from_millis(150);
/// How many existing log lines to load before following new output.
const LOG_TAIL: u32 = 1_000;

/// Where the app stands with respect to the engine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Connection {
    /// Looking for the engine.
    #[default]
    Connecting,
    /// The `podman` binary is not installed.
    NoPodman,
    /// Podman is installed, but this platform needs a VM and none exists yet.
    NoMachine,
    /// A Podman machine exists but is not running.
    MachineStopped(String),
    /// A Podman machine is booting.
    MachineStarting(String),
    /// The engine did not answer; carries the reason.
    Unreachable(String),
    /// There is no connection to the chosen SSH engine.
    Ssh {
        /// The engine's name.
        name: String,
        /// What is wrong, or what it needs.
        problem: SshProblem,
        /// Counts what the user has done about it, so that the same answer twice is news twice.
        attempt: u64,
    },
    /// Connected and listing.
    Running,
}

impl Connection {
    /// A one-line, human-readable description for the status bar.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Connecting => "Connecting to Podman…".to_owned(),
            Self::NoPodman => "Podman is not installed (or not on PATH).".to_owned(),
            Self::NoMachine => {
                "No Podman machine yet: open the Machines page (7) and press n.".to_owned()
            }
            Self::MachineStopped(name) => {
                format!("Podman machine {name} is stopped: open the Machines page (7) and press s.")
            }
            Self::MachineStarting(name) => format!("Podman machine {name} is starting…"),
            Self::Unreachable(reason) => format!("Podman is unreachable: {reason}"),
            Self::Ssh { name, problem, .. } => format!("SSH engine {name}: {problem}"),
            Self::Running => "Connected".to_owned(),
        }
    }
}

/// What the user tells an SSH engine that asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteAnswer {
    /// The password, or the key's passphrase.
    Secret {
        /// What was typed.
        secret: Hidden,
        /// Keep it in the system keychain once it has worked.
        remember: bool,
    },
    /// The server's key is the right one.
    Trust {
        /// The key's fingerprint.
        fingerprint: String,
    },
}

/// Everything the lists show, fetched together so they are consistent with each other.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// The engine's socket; for an SSH engine, the local one that leads to it.
    pub socket: Option<PathBuf>,
    /// The SSH engine, unless it is a local one.
    pub remote: Option<SshConnection>,
    /// Engine and host information.
    pub info: Info,
    /// Containers, without pods' infrastructure containers.
    pub containers: Vec<Container>,
    /// Local images.
    pub images: Vec<Image>,
    /// Pods.
    pub pods: Vec<Pod>,
    /// Named volumes.
    pub volumes: Vec<Volume>,
    /// Container networks.
    pub networks: Vec<Network>,
    /// Secrets: their names, never their values.
    pub secrets: Vec<Secret>,
}

/// What can be done to a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerAction {
    /// Start a stopped container.
    Start,
    /// Stop a running container.
    Stop,
    /// Stop and start again.
    Restart,
    /// Force-remove the container.
    Remove,
}

impl ContainerAction {
    /// What is happening while it runs ("Stopping web").
    #[must_use]
    pub const fn doing(self) -> &'static str {
        match self {
            Self::Start => "Starting",
            Self::Stop => "Stopping",
            Self::Restart => "Restarting",
            Self::Remove => "Removing",
        }
    }

    /// Past-tense verb for notices ("Stopped web").
    #[must_use]
    pub const fn past_tense(self) -> &'static str {
        match self {
            Self::Start => "Started",
            Self::Stop => "Stopped",
            Self::Restart => "Restarted",
            Self::Remove => "Removed",
        }
    }

    /// Imperative verb for failures ("Could not stop web").
    #[must_use]
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Remove => "remove",
        }
    }
}

/// A kind of thing the engine manages that has an `inspect` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    /// A container.
    Container,
    /// A pod.
    Pod,
    /// A named volume.
    Volume,
    /// A container network.
    Network,
    /// An image.
    Image,
    /// Text fetched by another thread than Podman's: a Kubernetes object or a quadlet.
    Kube,
    /// An operation's output.
    Task,
}

impl Resource {
    /// The lowercase singular name, for titles and messages.
    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Pod => "pod",
            Self::Volume => "volume",
            Self::Network => "network",
            Self::Image => "image",
            Self::Kube => "object",
            Self::Task => "task",
        }
    }
}

/// What can be done to a pod.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PodAction {
    /// Start all of the pod's containers.
    Start,
    /// Stop all of the pod's containers.
    Stop,
    /// Remove the pod and its containers.
    Remove,
}

impl PodAction {
    /// What is happening while it runs ("Stopping pod web").
    #[must_use]
    pub const fn doing(self) -> &'static str {
        match self {
            Self::Start => "Starting",
            Self::Stop => "Stopping",
            Self::Remove => "Removing",
        }
    }

    /// Past-tense verb for notices ("Stopped web").
    #[must_use]
    pub const fn past_tense(self) -> &'static str {
        match self {
            Self::Start => "Started",
            Self::Stop => "Stopped",
            Self::Remove => "Removed",
        }
    }

    /// Imperative verb for failures ("Could not stop web").
    #[must_use]
    pub const fn verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Remove => "remove",
        }
    }
}

/// A request about Podman machines. They are managed with the `podman machine` command and can
/// take minutes, so each runs on its own thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MachineCommand {
    /// List the machines; answered with [`Msg::Machines`].
    List,
    /// Start a machine.
    Start {
        /// The machine's name.
        name: String,
    },
    /// Stop a machine.
    Stop {
        /// The machine's name.
        name: String,
    },
    /// Stop a machine and start it again.
    Restart {
        /// The machine's name.
        name: String,
    },
    /// Give a machine other CPUs, memory or disk; it has to be stopped.
    Resources {
        /// The machine's name.
        name: String,
        /// What to change.
        resources: MachineResources,
    },
    /// Make a machine the one `podman` talks to.
    MakeDefault {
        /// The machine's name.
        name: String,
        /// Talk to its root engine.
        rootful: bool,
    },
    /// Delete a machine and its disk.
    Remove {
        /// The machine's name.
        name: String,
    },
    /// Create a machine (downloads its image on first use).
    Create(MachineSpec),
}

/// A request from the UI to the worker.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Re-fetch the snapshot now.
    Refresh,
    /// Run `action` on the container `id`, then refresh. `name` is only for the notice.
    Container {
        /// What to do.
        action: ContainerAction,
        /// The container's full id.
        id: String,
        /// The container's display name.
        name: String,
    },
    /// Run `action` on the pod `id`, then refresh. `name` is only for the notice.
    Pod {
        /// What to do.
        action: PodAction,
        /// The pod's full id.
        id: String,
        /// The pod's display name.
        name: String,
    },
    /// Create a volume, then refresh.
    CreateVolume(VolumeSpec),
    /// Create a network, then refresh.
    CreateNetwork(NetworkSpec),
    /// Something that can take a while; it runs on its own thread and reports with
    /// [`Msg::Task`]s, or a [`Msg::Done`] when it is quick.
    Op(Op),
    /// Read something for a page; answered with [`Msg::Loaded`].
    Load(Load),
    /// Keep reporting on this, or on nothing; replaces what was watched before.
    Watch(Option<Watch>),
    /// Use this socket from now on, or look for one again.
    UseSocket(Option<PathBuf>),
    /// Use this saved SSH engine, or `None` to return to local discovery.
    UseRemote(Option<SshConnection>),
    /// Give the SSH engine in use what it asked for, and connect again.
    AnswerRemote(RemoteAnswer),
    /// Delete the password or passphrase saved under this name.
    ForgetSecret(String),
    /// Select a saved SSH engine by name, or `None` for local discovery.
    SelectConnection(Option<String>),
    /// Add or update a saved SSH engine and connect to it.
    SaveConnection {
        connection: SshConnection,
        previous: Option<String>,
    },
    /// Remove a saved SSH engine.
    RemoveConnection(String),
    /// Mark a saved SSH engine as the startup default.
    DefaultConnection(String),
    /// Something the app does itself; it never gets here.
    Local(Local),
    /// Remove a volume (not forced: one in use is refused), then refresh.
    RemoveVolume {
        /// The volume's name, which is also its id.
        name: String,
    },
    /// Remove a network (not forced: one in use is refused), then refresh.
    RemoveNetwork {
        /// The network's name.
        name: String,
    },
    /// Remove an image, then refresh. `name` is only for the notice.
    RemoveImage {
        /// The image's full id.
        id: String,
        /// The image's display name.
        name: String,
    },
    /// Fetch a resource's `inspect` JSON; answered with [`Msg::Inspect`].
    Inspect {
        /// What kind of resource `id` names.
        resource: Resource,
        /// The container's full id.
        id: String,
    },
    /// Stream a container's logs (replacing any stream already open) as [`Msg::LogChunk`]s
    /// tagged with `session`, so late chunks from an earlier stream can be recognised.
    FollowLogs {
        /// Chosen by the UI; echoed on every message of this stream.
        session: u64,
        /// The container's full id.
        id: String,
    },
    /// Close the open log stream, if any.
    StopLogs,
    /// A request for the Kubernetes thread.
    Kube(KubeCommand),
    /// Something to do with Podman machines.
    Machine(MachineCommand),
    /// Something to do with quadlets.
    Quadlet(QuadletCommand),
    /// Something to do with the local Kubernetes cluster.
    Cluster(ClusterCommand),
    /// Something to do with extensions.
    Extension(ExtCommand),
    /// Stop the worker.
    Shutdown,
}

/// A report from the engine threads to the UI.
#[derive(Debug, Clone)]
pub enum Msg {
    /// The connection state, with a fresh snapshot when connected.
    State {
        /// Where the connection stands.
        connection: Connection,
        /// Present exactly when `connection` is [`Connection::Running`].
        snapshot: Option<Box<Snapshot>>,
    },
    /// The result of an action: `Ok` is a notice, `Err` the failure message.
    Done(Result<String, String>),
    /// News about an operation that takes a while.
    Task {
        /// The operation.
        number: u64,
        /// What happened.
        event: TaskEvent,
    },
    /// What a page asked for.
    Loaded(Loaded),
    /// What all containers use together, once there are two samples to compare.
    Usage(Option<Totals>),
    /// The text of a detail tab, or why there is none.
    TabText {
        /// The detail view.
        session: u64,
        /// The tab.
        tab: Tab,
        /// The text, or the failure message.
        result: Result<String, String>,
    },
    /// The Podman machines, or why they could not be listed.
    Machines(Result<Vec<Machine>, String>),
    /// A report from the local Kubernetes cluster's commands.
    Cluster(ClusterReport),
    /// The installed extensions.
    Extensions(Vec<ExtensionInfo>),
    /// Something an extension did.
    ExtensionEvent(HostEvent),
    /// The quadlets, or why they could not be listed.
    Quadlets(Result<QuadletList, String>),
    /// A quadlet file's text, fetched so it can be edited.
    QuadletSource {
        /// The quadlet's file name.
        name: String,
        /// The file's text, or why it could not be read.
        result: Result<String, String>,
    },
    /// A Kubernetes object's YAML, fetched so it can be edited.
    KubeSource {
        /// The cluster, and the list to show again once it is saved.
        refresh: KubeQuery,
        /// The object.
        object: KubeObject,
        /// Its YAML, or why it could not be read.
        result: Result<String, String>,
    },
    /// An edited Kubernetes object was not saved.
    KubeRefused {
        /// The cluster, and the list to show again once it is saved.
        refresh: KubeQuery,
        /// The object.
        object: KubeObject,
        /// The edited YAML.
        yaml: String,
        /// Why.
        error: String,
    },
    /// The contexts found in the kubeconfig.
    KubeConfig {
        /// Every context, in file order.
        contexts: Vec<KubeContext>,
        /// The kubeconfig's current context, if it names one.
        current: Option<String>,
        /// Files that could not be read or parsed.
        warnings: Vec<String>,
        /// Whether a `kubectl` binary was found.
        kubectl_installed: bool,
    },
    /// A context's namespaces, or why it could not be reached.
    KubeNamespaces {
        /// The context asked.
        context: String,
        /// The namespaces, or the failure.
        result: Result<Vec<Namespace>, String>,
    },
    /// The Kubernetes ports forwarded to this computer.
    Forwards(Vec<Forward>),
    /// The answer to a list request.
    KubeItems {
        /// What was asked.
        query: KubeQuery,
        /// The objects, or the failure.
        result: Result<KubeItems, String>,
    },
    /// A resource's `inspect` JSON (or a Kubernetes object's text), or why it could not be
    /// fetched.
    Inspect {
        /// What kind of resource `id` names.
        resource: Resource,
        /// The container's full id.
        id: String,
        /// The pretty-printed JSON, or the failure message.
        result: Result<String, String>,
    },
    /// New log output.
    LogChunk {
        /// The stream this belongs to.
        session: u64,
        /// Decoded text; may end mid-line.
        text: String,
    },
    /// The log stream is over (the container's log ended, it was closed, or it failed).
    LogEnded {
        /// The stream this belongs to.
        session: u64,
        /// The failure, if it did not end normally.
        error: Option<String>,
    },
}

/// Handles to the engine threads. Dropping it stops them.
pub struct Engine {
    commands: Sender<Command>,
    stop: Arc<AtomicBool>,
    /// The `kubectl port-forward` processes, which must not outlive the app.
    forwards: Arc<Mutex<Forwards>>,
    /// The current client. An SSH engine's has to be closed.
    client: Arc<Mutex<Option<Client>>>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Engine {
    /// Spawn the worker and events threads. `socket_override` skips discovery; the extensions
    /// installed in the folder `extensions` are started, or none without one.
    ///
    /// Every report is passed through `wrap` before being sent to `reports`, so the UI can fold
    /// engine messages into its own event type.
    pub fn spawn<T>(
        socket_override: Option<PathBuf>,
        extensions: Option<PathBuf>,
        reports: Sender<T>,
        wrap: fn(Msg) -> T,
    ) -> Self
    where
        T: Send + 'static,
    {
        let (commands, inbox) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(None::<Client>));

        let forwards = Arc::new(Mutex::new(Forwards::default()));
        let send: Arc<Reporter> = Arc::new(move |msg| reports.send(wrap(msg)).is_ok());
        let extensions = extensions.map(|dir| {
            let client = Arc::clone(&shared);
            let engine = Arc::new(move || {
                client
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            });
            ext_worker::start(dir, engine, Arc::clone(&send))
        });
        let client = Arc::clone(&shared);
        let worker = Worker {
            socket_override,
            stop: Arc::clone(&stop),
            remote: None,
            attempt: 0,
            client: Arc::clone(&shared),
            kube: kube_worker::spawn(Arc::clone(&send), Arc::clone(&forwards)),
            extensions,
            commands: commands.clone(),
            send,
            logs: None,
            watching: Arc::new(AtomicBool::new(false)),
            operations: 0,
            backlog: VecDeque::new(),
        };
        thread::spawn(move || worker.run(&inbox));

        let watch_commands = commands.clone();
        let watch_stop = Arc::clone(&stop);
        thread::spawn(move || {
            events::watch(
                || {
                    shared
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                },
                &watch_stop,
                |update| match update {
                    Update::Connected => drop(watch_commands.send(Command::Refresh)),
                    Update::Event(event) if event.affects_lists() => {
                        drop(watch_commands.send(Command::Refresh));
                    }
                    Update::Event(_) | Update::Disconnected(_) => {}
                },
            );
        });

        Self {
            commands,
            stop,
            forwards,
            client,
        }
    }

    /// The channel the UI sends [`Command`]s on.
    #[must_use]
    pub fn commands(&self) -> Sender<Command> {
        self.commands.clone()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.commands.send(Command::Shutdown));
        self.forwards
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stop_all();
        // The threads may never get to it: the program is about to end.
        let client = self.client.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(client) = client.as_ref() {
            client.close();
        }
    }
}

/// Delivers a report to the UI; returns `false` once the UI is gone.
pub(crate) type Reporter = dyn Fn(Msg) -> bool + Send + Sync;

/// The state the worker thread owns.
struct Worker {
    socket_override: Option<PathBuf>,
    /// Set once the app is ending.
    stop: Arc<AtomicBool>,
    remote: Option<Remote>,
    /// What the user has done about the SSH engine, counted.
    attempt: u64,
    /// Shared with the events thread, which needs the current client to open its stream.
    client: Arc<Mutex<Option<Client>>>,
    /// Shared with the log thread, which reports on its own.
    send: Arc<Reporter>,
    /// Closes the open log stream, which unblocks the thread reading it.
    logs: Option<CancelHandle>,
    /// Stops what is being watched.
    watching: Arc<AtomicBool>,
    /// Operations started so far, to number them.
    operations: u64,
    /// Commands that arrived while a refresh was being coalesced; they run before new ones.
    backlog: VecDeque<Command>,
    /// The extensions, unless there is no folder for them.
    extensions: Option<ExtensionHost>,
    /// The Kubernetes thread's inbox.
    kube: Sender<KubeCommand>,
    /// This worker's own inbox, for threads that must ask it to refresh when they finish.
    commands: Sender<Command>,
}

impl Worker {
    fn run(mut self, inbox: &Receiver<Command>) {
        if !self.refresh() {
            return;
        }
        loop {
            let command = match self.backlog.pop_front() {
                Some(command) => command,
                None => match inbox.recv_timeout(FALLBACK_POLL) {
                    Ok(command) => command,
                    Err(RecvTimeoutError::Timeout) => Command::Refresh,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };
            let alive = match command {
                Command::Shutdown => break,
                Command::Refresh => {
                    // Coalesce the burst: wait briefly, then drop the refreshes queued meanwhile
                    // but keep everything else, in order.
                    thread::sleep(EVENT_DEBOUNCE);
                    self.backlog.extend(without_refreshes(inbox.try_iter()));
                    self.refresh()
                }
                Command::Container { action, id, name } => {
                    self.act(action, id, &name);
                    true
                }
                Command::Pod { action, id, name } => {
                    self.act_on_pod(action, id, &name);
                    true
                }
                Command::CreateVolume(spec) => {
                    self.notify("create volume", |client| {
                        client
                            .create_volume(&spec)
                            .map(|volume| format!("Created volume {}", volume.name))
                    }) && self.refresh()
                }
                Command::CreateNetwork(spec) => {
                    self.notify("create network", |client| {
                        client
                            .create_network(&spec)
                            .map(|network| format!("Created network {}", network.name))
                    }) && self.refresh()
                }
                Command::RemoveVolume { name } => {
                    self.report(
                        &format!("Removed volume {name}"),
                        &format!("remove volume {name}"),
                        |client| client.remove_volume(&name, false),
                    ) && self.refresh()
                }
                Command::RemoveNetwork { name } => {
                    self.report(
                        &format!("Removed network {name}"),
                        &format!("remove network {name}"),
                        |client| client.remove_network(&name, false),
                    ) && self.refresh()
                }
                Command::RemoveImage { id, name } => {
                    self.remove_image(&id, &name) && self.refresh()
                }
                Command::Kube(command) => self.kube.send(command).is_ok(),
                Command::Machine(command) => {
                    self.machine(command);
                    true
                }
                Command::Op(op) => {
                    self.operate(op);
                    true
                }
                Command::Load(load) => {
                    self.load(load);
                    true
                }
                Command::Watch(watch) => {
                    self.watch(watch);
                    true
                }
                Command::Local(_)
                | Command::SelectConnection(_)
                | Command::SaveConnection { .. }
                | Command::RemoveConnection(_)
                | Command::DefaultConnection(_) => true,
                Command::UseSocket(socket) => {
                    if self.socket_override != socket || self.remote.is_some() {
                        self.socket_override = socket;
                        self.remote = None;
                        self.set_client(None);
                    }
                    self.refresh()
                }
                Command::UseRemote(connection) => {
                    self.use_remote(connection);
                    self.refresh()
                }
                Command::AnswerRemote(answer) => {
                    self.attempt = self.attempt.wrapping_add(1);
                    if let Some(remote) = &mut self.remote {
                        match answer {
                            RemoteAnswer::Secret { secret, remember } => {
                                remote.answer(secret.0, remember);
                            }
                            RemoteAnswer::Trust { fingerprint } => remote.trust(fingerprint),
                        }
                    }
                    self.refresh()
                }
                Command::ForgetSecret(account) => {
                    if let Err(error) = skie_podman::ssh_secrets().delete(&account) {
                        (self.send)(Msg::Done(Err(error.to_string())));
                    }
                    true
                }
                Command::Quadlet(command) => self.quadlet(command),
                Command::Cluster(command) => self.cluster(command),
                Command::Extension(command) => {
                    self.extension(command);
                    true
                }
                Command::Inspect { resource, id } => self.inspect(resource, &id),
                Command::FollowLogs { session, id } => self.follow_logs(session, &id),
                Command::StopLogs => {
                    self.stop_logs();
                    true
                }
            };
            if !alive {
                break;
            }
        }
        self.stop_logs();
        self.watching.store(true, Ordering::Release);
        drop(self.kube.send(KubeCommand::Shutdown));
    }

    /// Switch to an SSH engine, or back to the local one. The same engine again is another try.
    fn use_remote(&mut self, connection: Option<SshConnection>) {
        self.attempt = self.attempt.wrapping_add(1);
        if let (Some(remote), Some(connection)) = (&mut self.remote, &connection)
            && remote.connection() == connection
        {
            remote.retry();
            return;
        }
        if self.remote.is_none() && connection.is_none() {
            return;
        }
        self.remote = connection.map(|connection| {
            Remote::new(
                connection,
                Arc::new(skie_podman::ssh_secrets()),
                Programs::system(),
            )
        });
        self.set_client(None);
        // Logging in can take a while.
        (self.send)(Msg::State {
            connection: Connection::Connecting,
            snapshot: None,
        });
    }

    fn stop_logs(&mut self) {
        if let Some(handle) = self.logs.take() {
            handle.cancel();
        }
    }

    /// Fetch `inspect` output. `false` means the UI is gone.
    fn inspect(&self, resource: Resource, id: &str) -> bool {
        let result = self.current_client().map_or_else(
            || Err(NOT_CONNECTED.to_owned()),
            |client| {
                match resource {
                    Resource::Kube | Resource::Task => {
                        return Err("not a Podman object".to_owned());
                    }
                    Resource::Image if client.is_multi_platform(id) => {
                        client.inspect_multi_platform(id)
                    }
                    Resource::Image => client.inspect_image(id),
                    Resource::Container => client.inspect_container(id),
                    Resource::Pod => client.inspect_pod(id),
                    Resource::Volume => client.inspect_volume(id),
                    Resource::Network => client.inspect_network(id),
                }
                .map_err(|error| error.to_string())
            },
        );
        (self.send)(Msg::Inspect {
            resource,
            id: id.to_owned(),
            result,
        })
    }

    /// Open a log stream and pump it from its own thread. `false` means the UI is gone.
    fn follow_logs(&mut self, session: u64, id: &str) -> bool {
        self.stop_logs();
        let failed = |error: String| {
            (self.send)(Msg::LogEnded {
                session,
                error: Some(error),
            })
        };
        let Some(client) = self.current_client() else {
            return failed(NOT_CONNECTED.to_owned());
        };
        let options = LogOptions {
            tail: Some(LOG_TAIL),
            since: None,
            follow: true,
        };
        match client.stream_logs(id, &options) {
            Ok(mut stream) => {
                self.logs = Some(stream.cancel_handle());
                let send = Arc::clone(&self.send);
                thread::spawn(move || pump_logs(&mut stream, session, send.as_ref()));
                true
            }
            Err(error) => failed(error.to_string()),
        }
    }

    fn current_client(&self) -> Option<Client> {
        self.client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_client(&self, client: Option<Client>) {
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = client;
    }

    /// Run `call` against the connected client and report the outcome as a notice: its text on
    /// success, "Could not `failed`: why" otherwise. `false` means the UI is gone.
    fn notify(
        &self,
        failed: &str,
        call: impl FnOnce(&Client) -> skie_podman::Result<String>,
    ) -> bool {
        let outcome = self.current_client().map_or_else(
            || Err(NOT_CONNECTED.to_owned()),
            |client| call(&client).map_err(|error| error.to_string()),
        );
        let notice = outcome.map_err(|error| format!("Could not {failed}: {error}"));
        (self.send)(Msg::Done(notice))
    }

    /// Like [`Worker::notify`] for calls that return nothing: `done` is the success text.
    fn report(
        &self,
        done: &str,
        failed: &str,
        call: impl FnOnce(&Client) -> skie_podman::Result<()>,
    ) -> bool {
        self.notify(failed, |client| call(client).map(|()| done.to_owned()))
    }

    /// Run a container action and report its outcome.
    fn act(&mut self, action: ContainerAction, id: String, name: &str) {
        self.in_background(
            format!("container {id}"),
            format!("{} {name}", action.doing()),
            format!("{} {name}", action.past_tense()),
            format!("{} {name}", action.verb()),
            move |client| match action {
                ContainerAction::Start => client.start_container(&id),
                ContainerAction::Stop => client.stop_container(&id),
                ContainerAction::Restart => client.restart_container(&id),
                ContainerAction::Remove => client.remove_container(&id, true),
            },
        );
    }

    /// Run a pod action and report its outcome.
    fn act_on_pod(&mut self, action: PodAction, id: String, name: &str) {
        self.in_background(
            format!("pod {id}"),
            format!("{} pod {name}", action.doing()),
            format!("{} pod {name}", action.past_tense()),
            format!("{} pod {name}", action.verb()),
            move |client| match action {
                PodAction::Start => client.start_pod(&id),
                PodAction::Stop => client.stop_pod(&id),
                // Confirmed by the user, who was told the pod's containers go with it.
                PodAction::Remove => client.remove_pod(&id, true),
            },
        );
    }

    /// Run `call` on its own thread: what does not listen to being stopped takes ten seconds, and
    /// everything else must go on meanwhile.
    fn in_background(
        &mut self,
        target: String,
        doing: String,
        done: String,
        failed: String,
        call: impl FnOnce(&Client) -> skie_podman::Result<()> + Send + 'static,
    ) {
        self.operations = self.operations.wrapping_add(1);
        let number = self.operations;
        let client = self.current_client();
        let send = Arc::clone(&self.send);
        let refresh = self.commands.clone();
        thread::spawn(move || {
            send(Msg::Task {
                number,
                event: TaskEvent::Started {
                    title: doing,
                    target: Some(target),
                    brief: true,
                },
            });
            let result = client
                .ok_or_else(|| NOT_CONNECTED.to_owned())
                .and_then(|client| call(&client).map_err(|error| error.to_string()))
                .map(|()| done)
                .map_err(|error| format!("Could not {failed}: {error}"));
            send(Msg::Task {
                number,
                event: TaskEvent::Finished(result),
            });
            drop(refresh.send(Command::Refresh));
        });
    }

    /// Remove an image and report the outcome.
    fn remove_image(&self, id: &str, name: &str) -> bool {
        // Not forced: an image that containers use must not vanish from under them.
        self.report(
            &format!("Removed {name}"),
            &format!("remove {name}"),
            |client| client.remove_image(id, false),
        )
    }

    /// The registry logins that extensions provide.
    fn logins(&self) -> RegistryLogins {
        self.extensions
            .as_ref()
            .map(ExtensionHost::registry_logins)
            .unwrap_or_default()
    }

    /// Run an operation on its own thread, so the worker keeps serving other commands.
    fn operate(&mut self, op: Op) {
        self.operations = self.operations.wrapping_add(1);
        let number = self.operations;
        let client = self.current_client();
        let send = Arc::clone(&self.send);
        let refresh = self.commands.clone();
        let logins = self.logins();
        thread::spawn(move || {
            run_op(
                op,
                number,
                client.as_ref(),
                &logins,
                send.as_ref(),
                &refresh,
            );
        });
    }

    /// Read something for a page on its own thread.
    fn load(&self, load: Load) {
        let client = self.current_client();
        let send = Arc::clone(&self.send);
        let socket = client
            .as_ref()
            .map(|client| client.socket().to_path_buf())
            .or_else(|| self.socket_override.clone());
        let logins = self.logins();
        thread::spawn(move || send(Msg::Loaded(load.run(client.as_ref(), socket, &logins))));
    }

    /// Watch this instead of what was watched before.
    fn watch(&mut self, watch: Option<Watch>) {
        self.watching.store(true, Ordering::Release);
        self.watching = Arc::new(AtomicBool::new(false));
        let Some(watch) = watch else { return };
        let Some(client) = self.current_client() else {
            if let Watch::Tab { session, tab, .. } = watch {
                (self.send)(Msg::TabText {
                    session,
                    tab,
                    result: Err(NOT_CONNECTED.to_owned()),
                });
            }
            return;
        };
        let stop = Arc::clone(&self.watching);
        let send = Arc::clone(&self.send);
        let extensions = self.extensions.clone();
        thread::spawn(move || {
            watch::run(&watch, &client, extensions.as_ref(), &stop, send.as_ref());
        });
    }

    /// Run a machine command on its own thread.
    fn machine(&mut self, command: MachineCommand) {
        if command == MachineCommand::List {
            let send = Arc::clone(&self.send);
            thread::spawn(move || send(list_machines()));
        } else {
            self.operate(Op::Machine(command));
        }
    }

    /// Run an extension command on its own thread, and list the extensions again.
    fn extension(&mut self, command: ExtCommand) {
        let Some(host) = self.extensions.clone() else {
            (self.send)(Msg::Done(Err(
                "There is no folder for extensions".to_owned()
            )));
            return;
        };
        self.operations = self.operations.wrapping_add(1);
        let number = self.operations;
        let send = Arc::clone(&self.send);
        thread::spawn(move || {
            send(Msg::Task {
                number,
                event: TaskEvent::Started {
                    title: command.doing(),
                    target: command.target(),
                    brief: command.is_brief(),
                },
            });
            let result = command.run(&host);
            send(Msg::Extensions(host.list()));
            send(Msg::Task {
                number,
                event: TaskEvent::Finished(result),
            });
        });
    }

    /// Run a local cluster command on its own thread. `false` means the UI is gone.
    fn cluster(&self, command: ClusterCommand) -> bool {
        let send = Arc::clone(&self.send);
        thread::spawn(move || cluster_worker::run(command, send.as_ref()));
        true
    }

    /// Run a quadlet command on its own thread. `false` means the UI is gone.
    fn quadlet(&self, command: QuadletCommand) -> bool {
        let send = Arc::clone(&self.send);
        thread::spawn(move || quadlet_worker::run(command, send.as_ref()));
        true
    }

    /// Re-discover if needed, fetch a snapshot, and report. `false` means the UI is gone.
    fn refresh(&mut self) -> bool {
        let (connection, snapshot, client) = discover(
            self.current_client(),
            self.socket_override.as_deref(),
            // An app that is ending closes its connection, and must not open another.
            self.remote
                .as_mut()
                .filter(|_| !self.stop.load(Ordering::Relaxed)),
            self.attempt,
        );
        self.set_client(client);
        (self.send)(Msg::State {
            connection,
            snapshot: snapshot.map(Box::new),
        })
    }
}

/// Reuse the previous connection if it still answers, else look for the engine again.
fn discover(
    previous: Option<Client>,
    socket_override: Option<&Path>,
    remote: Option<&mut Remote>,
    attempt: u64,
) -> (Connection, Option<Snapshot>, Option<Client>) {
    if let Some(client) = previous
        && client.ping().is_ok()
        && let Ok(snapshot) = fetch(&client)
    {
        return (Connection::Running, Some(snapshot), Some(client));
    }

    if let Some(remote) = remote {
        let result = remote
            .connect()
            .and_then(|client| fetch(&client).map(|snapshot| (snapshot, client)));
        return match result {
            Ok((snapshot, client)) => (Connection::Running, Some(snapshot), Some(client)),
            Err(error) => {
                let problem = match error {
                    skie_podman::Error::Ssh { problem, .. } => problem,
                    other => SshProblem::Failed(other.to_string()),
                };
                let name = remote.connection().name.clone();
                let connection = Connection::Ssh {
                    name,
                    problem,
                    attempt,
                };
                (connection, None, None)
            }
        };
    }

    // An explicit socket does not need the `podman` binary (e.g. a remote engine).
    if socket_override.is_none() && machine::find_podman().is_none() {
        return (Connection::NoPodman, None, None);
    }

    let listed = machine::list_machines();
    // Fails on hosts without `podman machine` (native Linux); that is fine. Elsewhere it must not
    // pass for having no machine.
    let list_error = listed
        .as_ref()
        .err()
        .filter(|_| machine::machines_supported())
        .map(ToString::to_string);
    let machines = listed.unwrap_or_default();
    let candidates = socket_override.map_or_else(
        || machine::socket_candidates(&machines),
        |path| vec![path.to_path_buf()],
    );
    let Some(client) = candidates
        .into_iter()
        .map(Client::new)
        .find(|client| client.ping().is_ok())
    else {
        let connection = match machine::default_machine(&machines) {
            None if let Some(error) = list_error => Connection::Unreachable(error),
            None if machine::machines_supported() => Connection::NoMachine,
            Some(found) if found.starting => Connection::MachineStarting(found.name.clone()),
            Some(found) if !found.running => Connection::MachineStopped(found.name.clone()),
            _ => Connection::Unreachable("the API socket could not be reached".to_owned()),
        };
        return (connection, None, None);
    };

    match fetch(&client) {
        Ok(snapshot) => (Connection::Running, Some(snapshot), Some(client)),
        Err(error) => (Connection::Unreachable(error.to_string()), None, None),
    }
}

fn list_machines() -> Msg {
    Msg::Machines(machine::list_machines().map_err(|error| error.to_string()))
}

/// Run an operation and report how it goes: as a task with progress when it can take long, as a
/// plain notice otherwise. What it may have changed is read again afterwards.
fn run_op(
    op: Op,
    number: u64,
    client: Option<&Client>,
    logins: &RegistryLogins,
    send: &dyn Fn(Msg) -> bool,
    refresh: &Sender<Command>,
) {
    let is_task = op.is_task();
    let is_machine = matches!(op, Op::Machine(_));
    let reload = op.reload();
    let news = |event| {
        if is_task {
            send(Msg::Task { number, event });
        }
    };
    news(TaskEvent::Started {
        title: op.title(),
        target: op.target(),
        brief: false,
    });
    let result = op.run(client, logins, &|progress| {
        news(TaskEvent::Progress(progress));
    });
    if is_task {
        news(TaskEvent::Finished(result));
    } else {
        send(Msg::Done(result));
    }
    if is_machine {
        send(list_machines());
    }
    if let Some(load) = reload {
        drop(refresh.send(Command::Load(load)));
    }
    drop(refresh.send(Command::Refresh));
}

/// Read `stream` until it ends, reporting each chunk as text. Runs on its own thread.
fn pump_logs(stream: &mut LogStream, session: u64, send: &Reporter) {
    let mut decoder = Utf8Decoder::default();
    let error = loop {
        match stream.read_chunk() {
            Ok(Some(bytes)) => {
                let text = decoder.push(&bytes);
                if !text.is_empty() && !send(Msg::LogChunk { session, text }) {
                    return;
                }
            }
            Ok(None) => break None,
            Err(error) => break Some(error.to_string()),
        }
    };
    send(Msg::LogEnded { session, error });
}

/// Decodes a byte stream whose chunks may split a multi-byte character in two.
#[derive(Debug, Default)]
struct Utf8Decoder {
    /// An incomplete character held back until its remaining bytes arrive.
    pending: Vec<u8>,
}

impl Utf8Decoder {
    /// The text completed by `bytes`; invalid bytes become `U+FFFD`.
    fn push(&mut self, bytes: &[u8]) -> String {
        self.pending.extend_from_slice(bytes);
        let mut out = String::new();
        loop {
            match std::str::from_utf8(&self.pending) {
                Ok(valid) => {
                    out.push_str(valid);
                    self.pending.clear();
                    return out;
                }
                Err(error) => {
                    let valid = error.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(
                        self.pending.get(..valid).unwrap_or_default(),
                    ));
                    let Some(bad) = error.error_len() else {
                        // Incomplete at the end: keep it for the next chunk.
                        self.pending.drain(..valid);
                        return out;
                    };
                    out.push(char::REPLACEMENT_CHARACTER);
                    self.pending.drain(..valid.saturating_add(bad));
                }
            }
        }
    }
}

/// Every command except [`Command::Refresh`], in order: refreshes are interchangeable, so one
/// stands in for any number, while everything else must still run.
fn without_refreshes(commands: impl Iterator<Item = Command>) -> Vec<Command> {
    commands
        .filter(|command| *command != Command::Refresh)
        .collect()
}

fn fetch(client: &Client) -> skie_podman::Result<Snapshot> {
    Ok(Snapshot {
        socket: Some(client.socket().to_path_buf()),
        remote: client.remote().cloned(),
        info: client.info()?,
        // Pod infrastructure containers are an implementation detail; Podman Desktop hides them
        // too.
        containers: client
            .containers()?
            .into_iter()
            .filter(|container| !container.is_infra)
            .collect(),
        images: client.images()?,
        pods: client.pods()?,
        volumes: client.volumes()?,
        networks: client.networks()?,
        // Secrets came to Podman later than the rest: an engine without them still works.
        secrets: client.secrets().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::{Command, Connection, ContainerAction, Utf8Decoder, without_refreshes};

    #[test]
    fn coalescing_refreshes_keeps_every_other_command_in_order() {
        let remove = Command::Container {
            action: ContainerAction::Remove,
            id: "abc".to_owned(),
            name: "web".to_owned(),
        };
        let queued = vec![
            Command::Refresh,
            remove.clone(),
            Command::Refresh,
            Command::StopLogs,
            Command::Shutdown,
        ];
        assert_eq!(
            without_refreshes(queued.into_iter()),
            [remove, Command::StopLogs, Command::Shutdown],
            "actions and shutdown survive"
        );
    }

    #[test]
    fn utf8_split_across_chunks_is_reassembled() {
        let mut decoder = Utf8Decoder::default();
        let bytes = "héllo ✓".as_bytes();
        // Split inside the two-byte "é" and inside the three-byte "✓".
        let (first, rest) = bytes.split_at(2);
        let (middle, last) = rest.split_at(rest.len().saturating_sub(2));
        let text = [first, middle, last]
            .iter()
            .map(|chunk| decoder.push(chunk))
            .collect::<String>();
        assert_eq!(text, "héllo ✓", "no replacement characters");
    }

    #[test]
    fn invalid_utf8_is_replaced_and_decoding_continues() {
        let mut decoder = Utf8Decoder::default();
        assert_eq!(
            decoder.push(b"ok\xFFfine"),
            "ok\u{FFFD}fine",
            "bad byte replaced"
        );
        assert_eq!(decoder.push(b" more"), " more", "decoder recovers");
    }

    #[test]
    fn every_non_running_state_explains_itself() {
        let states = [
            Connection::Connecting,
            Connection::NoPodman,
            Connection::NoMachine,
            Connection::MachineStopped("dev".to_owned()),
            Connection::MachineStarting("dev".to_owned()),
            Connection::Unreachable("boom".to_owned()),
        ];
        for state in states {
            assert!(!state.describe().is_empty(), "{state:?} has no description");
        }
        assert!(
            Connection::MachineStopped("dev".to_owned())
                .describe()
                .contains("dev"),
            "the machine name must appear"
        );
        assert!(
            Connection::Unreachable("boom".to_owned())
                .describe()
                .contains("boom"),
            "the reason must appear"
        );
    }

    #[test]
    fn actions_have_distinct_words() {
        let all = [
            ContainerAction::Start,
            ContainerAction::Stop,
            ContainerAction::Restart,
            ContainerAction::Remove,
        ];
        for (index, action) in all.iter().enumerate() {
            for other in all.iter().skip(index.saturating_add(1)) {
                assert_ne!(action.verb(), other.verb(), "verbs must differ");
                assert_ne!(
                    action.past_tense(),
                    other.past_tense(),
                    "past tenses must differ"
                );
            }
        }
    }
}
