//! The bridge to Podman: a worker thread that owns the connection, and the messages it exchanges
//! with the UI thread.
//!
//! `skie-podman` is blocking, so every call happens off the UI thread. The UI sends [`Command`]s
//! and receives [`Msg`]s; it never touches a socket itself. Three threads cooperate:
//!
//! - the **worker** discovers the engine, takes snapshots and runs actions;
//! - the **events** thread follows `/libpod/events` and asks the worker to refresh;
//! - the worker also refreshes on a slow timer as a safety net;
//! - a **log** thread exists while a container's logs are open, pumping them to the UI.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::cluster_worker::{self, ClusterCommand, ClusterReport};
use crate::kube_worker::{self, KubeCommand, KubeItems, KubeQuery};
use crate::quadlet_worker::{self, QuadletCommand, QuadletList};
use skie_kube::KubeContext;
use skie_kube::resources::Namespace;
use skie_podman::events::{self, Update};
use skie_podman::machine::{Machine, MachineSpec};
use skie_podman::models::{Container, Image, Info, Network, Pod, Volume};
use skie_podman::{CancelHandle, Client, LogOptions, LogStream, machine};
use skie_podman::{NetworkSpec, PodSpec, PrunedNetwork, PrunedVolume, RunSpec, VolumeSpec};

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
            Self::Running => "Connected".to_owned(),
        }
    }
}

/// Everything the lists show, fetched together so they are consistent with each other.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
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
    /// Text fetched by another thread than Podman's: a Kubernetes object or a quadlet.
    Kube,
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
            Self::Kube => "object",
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
    /// Create a pod, then refresh.
    CreatePod(PodSpec),
    /// Create and start a container, pulling its image first if it is not local. It can take
    /// minutes, so it runs on its own thread and reports with a [`Msg::Done`].
    RunContainer(Box<RunSpec>),
    /// Remove every volume no container uses, then refresh. The data in them is lost.
    PruneVolumes,
    /// Remove every network no container uses, then refresh.
    PruneNetworks,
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
    /// Pull an image. It can take minutes, so it runs on its own thread and reports with a
    /// [`Msg::Done`] when finished.
    PullImage {
        /// What to pull, as typed (`alpine`, `docker.io/library/redis:7`).
        reference: String,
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
    /// The Podman machines, or why they could not be listed.
    Machines(Result<Vec<Machine>, String>),
    /// A report from the local Kubernetes cluster's commands.
    Cluster(ClusterReport),
    /// The quadlets, or why they could not be listed.
    Quadlets(Result<QuadletList, String>),
    /// A quadlet file's text, fetched so it can be edited.
    QuadletSource {
        /// The quadlet's file name.
        name: String,
        /// The file's text, or why it could not be read.
        result: Result<String, String>,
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
#[derive(Debug)]
pub struct Engine {
    commands: Sender<Command>,
    stop: Arc<AtomicBool>,
}

impl Engine {
    /// Spawn the worker and events threads. `socket_override` skips discovery.
    ///
    /// Every report is passed through `wrap` before being sent to `reports`, so the UI can fold
    /// engine messages into its own event type.
    pub fn spawn<T>(
        socket_override: Option<PathBuf>,
        reports: Sender<T>,
        wrap: fn(Msg) -> T,
    ) -> Self
    where
        T: Send + 'static,
    {
        let (commands, inbox) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(None::<Client>));

        let send: Arc<Reporter> = Arc::new(move |msg| reports.send(wrap(msg)).is_ok());
        let worker = Worker {
            socket_override,
            client: Arc::clone(&shared),
            kube: kube_worker::spawn(Arc::clone(&send)),
            commands: commands.clone(),
            send,
            logs: None,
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

        Self { commands, stop }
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
    }
}

/// Delivers a report to the UI; returns `false` once the UI is gone.
pub(crate) type Reporter = dyn Fn(Msg) -> bool + Send + Sync;

/// The state the worker thread owns.
struct Worker {
    socket_override: Option<PathBuf>,
    /// Shared with the events thread, which needs the current client to open its stream.
    client: Arc<Mutex<Option<Client>>>,
    /// Shared with the log thread, which reports on its own.
    send: Arc<Reporter>,
    /// Closes the open log stream, which unblocks the thread reading it.
    logs: Option<CancelHandle>,
    /// Commands that arrived while a refresh was being coalesced; they run before new ones.
    backlog: VecDeque<Command>,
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
                    self.act(action, &id, &name) && self.refresh()
                }
                Command::Pod { action, id, name } => {
                    self.act_on_pod(action, &id, &name) && self.refresh()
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
                Command::CreatePod(spec) => {
                    self.notify("create pod", |client| {
                        client
                            .create_pod(&spec)
                            .map(|id| format!("Created pod {}", display_name(&spec.name, &id)))
                    }) && self.refresh()
                }
                Command::RunContainer(spec) => self.run_container(*spec),
                Command::PruneVolumes => {
                    self.notify("prune volumes", |client| {
                        client
                            .prune_volumes()
                            .map(|pruned| describe_volume_prune(&pruned))
                    }) && self.refresh()
                }
                Command::PruneNetworks => {
                    self.notify("prune networks", |client| {
                        client
                            .prune_networks()
                            .map(|pruned| describe_network_prune(&pruned))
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
                Command::PullImage { reference } => self.pull_image(&reference),
                Command::Kube(command) => self.kube.send(command).is_ok(),
                Command::Machine(command) => self.machine(command),
                Command::Quadlet(command) => self.quadlet(command),
                Command::Cluster(command) => self.cluster(command),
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
        drop(self.kube.send(KubeCommand::Shutdown));
    }

    fn stop_logs(&mut self) {
        if let Some(handle) = self.logs.take() {
            handle.cancel();
        }
    }

    /// Fetch `inspect` output. `false` means the UI is gone.
    fn inspect(&self, resource: Resource, id: &str) -> bool {
        let result = self.current_client().map_or_else(
            || Err("Podman is not connected".to_owned()),
            |client| {
                match resource {
                    Resource::Kube => return Err("not a Podman object".to_owned()),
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
            return failed("Podman is not connected".to_owned());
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
            || Err("Podman is not connected".to_owned()),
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
    fn act(&self, action: ContainerAction, id: &str, name: &str) -> bool {
        self.report(
            &format!("{} {name}", action.past_tense()),
            &format!("{} {name}", action.verb()),
            |client| match action {
                ContainerAction::Start => client.start_container(id),
                ContainerAction::Stop => client.stop_container(id),
                ContainerAction::Restart => client.restart_container(id),
                ContainerAction::Remove => client.remove_container(id, true),
            },
        )
    }

    /// Run a pod action and report its outcome.
    fn act_on_pod(&self, action: PodAction, id: &str, name: &str) -> bool {
        self.report(
            &format!("{} pod {name}", action.past_tense()),
            &format!("{} pod {name}", action.verb()),
            |client| match action {
                PodAction::Start => client.start_pod(id),
                PodAction::Stop => client.stop_pod(id),
                // Confirmed by the user, who was told the pod's containers go with it.
                PodAction::Remove => client.remove_pod(id, true),
            },
        )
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

    /// Create and start a container on its own thread, pulling the image first when the engine
    /// does not have it. `false` means the UI is gone.
    fn run_container(&self, spec: RunSpec) -> bool {
        let Some(client) = self.current_client() else {
            return (self.send)(Msg::Done(Err("Podman is not connected".to_owned())));
        };
        if !(self.send)(Msg::Done(Ok(format!("Starting {}…", spec.image)))) {
            return false;
        }
        let send = Arc::clone(&self.send);
        thread::spawn(move || {
            let mut outcome = client.run_container(&spec, true);
            if let Err(error) = &outcome
                && is_missing_image(&error.to_string())
            {
                send(Msg::Done(Ok(format!("Pulling {}…", spec.image))));
                outcome = client
                    .pull_image(&spec.image)
                    .and_then(|()| client.run_container(&spec, true));
            }
            let notice = match outcome {
                Ok(id) => Ok(format!(
                    "Started {} from {}",
                    display_name(&spec.name, &id),
                    spec.image
                )),
                Err(error) => Err(format!("Could not run {}: {error}", spec.image)),
            };
            send(Msg::Done(notice));
        });
        true
    }

    /// Run a machine command on its own thread. `false` means the UI is gone.
    fn machine(&self, command: MachineCommand) -> bool {
        let send = Arc::clone(&self.send);
        let refresh = self.commands.clone();
        thread::spawn(move || run_machine(command, send.as_ref(), &refresh));
        true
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

    /// Start pulling `reference` on its own thread, so the worker keeps serving other commands.
    /// `false` means the UI is gone.
    fn pull_image(&self, reference: &str) -> bool {
        let Some(client) = self.current_client() else {
            return (self.send)(Msg::Done(Err("Podman is not connected".to_owned())));
        };
        if !(self.send)(Msg::Done(Ok(format!("Pulling {reference}…")))) {
            return false;
        }
        let send = Arc::clone(&self.send);
        let reference = reference.to_owned();
        thread::spawn(move || {
            let report = match client.pull_image(&reference) {
                Ok(()) => Ok(format!("Pulled {reference}")),
                Err(error) => Err(format!("Could not pull {reference}: {error}")),
            };
            send(Msg::Done(report));
        });
        true
    }

    /// Re-discover if needed, fetch a snapshot, and report. `false` means the UI is gone.
    fn refresh(&self) -> bool {
        let (connection, snapshot, client) =
            discover(self.current_client(), self.socket_override.as_deref());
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
) -> (Connection, Option<Snapshot>, Option<Client>) {
    if let Some(client) = previous
        && client.ping().is_ok()
        && let Ok(snapshot) = fetch(&client)
    {
        return (Connection::Running, Some(snapshot), Some(client));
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

/// Do one machine command, report it, and re-list. After a change the engine's connection may
/// have come or gone, so the worker is asked to look again.
fn run_machine(command: MachineCommand, send: &dyn Fn(Msg) -> bool, refresh: &Sender<Command>) {
    let (announce, done, failed, result) = match command {
        MachineCommand::List => {
            send(list_machines());
            return;
        }
        MachineCommand::Start { name } => (
            format!("Starting machine {name}…"),
            format!("Started machine {name}"),
            format!("start machine {name}"),
            machine::start_machine(&name),
        ),
        MachineCommand::Stop { name } => (
            format!("Stopping machine {name}…"),
            format!("Stopped machine {name}"),
            format!("stop machine {name}"),
            machine::stop_machine(&name),
        ),
        MachineCommand::Remove { name } => (
            format!("Removing machine {name}…"),
            format!("Removed machine {name}"),
            format!("remove machine {name}"),
            machine::remove_machine(&name),
        ),
        MachineCommand::Create(spec) => (
            format!("Creating machine {} (this can take minutes)…", spec.name),
            format!("Created machine {}", spec.name),
            format!("create machine {}", spec.name),
            machine::create_machine(&spec),
        ),
    };
    send(Msg::Done(Ok(announce)));
    let notice = result
        .map(|()| done)
        .map_err(|error| format!("Could not {failed}: {error}"));
    send(Msg::Done(notice));
    send(list_machines());
    drop(refresh.send(Command::Refresh));
}

/// What to call something the user may have left unnamed: its name, else the short id.
fn display_name<'a>(name: &'a str, id: &'a str) -> &'a str {
    if name.is_empty() {
        id.get(..12).unwrap_or(id)
    } else {
        name
    }
}

/// Whether an error from creating a container means its image is not local (so pulling it and
/// trying again can help).
fn is_missing_image(error: &str) -> bool {
    let lower = error.to_lowercase();
    lower.contains("image not known") || lower.contains("no such image")
}

/// The notice for a finished volume prune.
fn describe_volume_prune(pruned: &[PrunedVolume]) -> String {
    let removed: Vec<&PrunedVolume> = pruned
        .iter()
        .filter(|entry| entry.error.is_none())
        .collect();
    let freed: u64 = removed
        .iter()
        .map(|entry| entry.size)
        .fold(0, u64::saturating_add);
    let failed = pruned.len().saturating_sub(removed.len());
    let mut text = match removed.len() {
        0 => "No unused volumes".to_owned(),
        1 => "Removed 1 unused volume".to_owned(),
        count => format!("Removed {count} unused volumes"),
    };
    if freed > 0 {
        text = format!(
            "{text}, freed {}",
            crate::fmt::format_size(i64::try_from(freed).unwrap_or(i64::MAX))
        );
    }
    if failed > 0 {
        text = format!("{text} ({failed} could not be removed)");
    }
    text
}

/// The notice for a finished network prune.
fn describe_network_prune(pruned: &[PrunedNetwork]) -> String {
    let removed = pruned.iter().filter(|entry| entry.error.is_none()).count();
    let failed = pruned.len().saturating_sub(removed);
    let mut text = match removed {
        0 => "No unused networks".to_owned(),
        1 => "Removed 1 unused network".to_owned(),
        count => format!("Removed {count} unused networks"),
    };
    if failed > 0 {
        text = format!("{text} ({failed} could not be removed)");
    }
    text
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
    })
}

#[cfg(test)]
mod tests {
    use skie_podman::{PrunedNetwork, PrunedVolume};

    use super::{
        Command, Connection, ContainerAction, Utf8Decoder, describe_network_prune,
        describe_volume_prune, display_name, is_missing_image, without_refreshes,
    };

    fn volume(name: &str, size: u64, error: Option<&str>) -> PrunedVolume {
        PrunedVolume {
            name: name.to_owned(),
            size,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn unnamed_things_are_called_by_their_short_id() {
        assert_eq!(display_name("web", "0123456789abcdef"), "web", "name wins");
        assert_eq!(
            display_name("", "0123456789abcdef"),
            "0123456789ab",
            "short id"
        );
        assert_eq!(display_name("", "abc"), "abc", "short ids are kept whole");
    }

    #[test]
    fn only_missing_image_errors_trigger_a_pull() {
        for error in [
            "creating container: image not known",
            "Error: No such image: alpine",
        ] {
            assert!(is_missing_image(error), "{error}");
        }
        for error in ["name already in use", "port is already allocated", ""] {
            assert!(!is_missing_image(error), "{error}");
        }
    }

    #[test]
    fn volume_prune_notices_count_what_was_removed_and_freed() {
        assert_eq!(
            describe_volume_prune(&[]),
            "No unused volumes",
            "nothing to do"
        );
        assert_eq!(
            describe_volume_prune(&[volume("a", 0, None)]),
            "Removed 1 unused volume",
            "one, nothing measurable freed"
        );
        assert_eq!(
            describe_volume_prune(&[volume("a", 1_500_000, None), volume("b", 500_000, None)]),
            "Removed 2 unused volumes, freed 2.0 MB",
            "sizes add up"
        );
        assert_eq!(
            describe_volume_prune(&[volume("a", 1000, None), volume("b", 9999, Some("busy"))]),
            "Removed 1 unused volume, freed 1.0 kB (1 could not be removed)",
            "failures are reported and not counted as freed"
        );
    }

    #[test]
    fn network_prune_notices_count_what_was_removed() {
        let network = |error: Option<&str>| PrunedNetwork {
            name: "n".to_owned(),
            error: error.map(str::to_owned),
        };
        assert_eq!(
            describe_network_prune(&[]),
            "No unused networks",
            "nothing to do"
        );
        assert_eq!(
            describe_network_prune(&[network(None)]),
            "Removed 1 unused network",
            "one"
        );
        assert_eq!(
            describe_network_prune(&[network(None), network(Some("in use"))]),
            "Removed 1 unused network (1 could not be removed)",
            "failures reported"
        );
    }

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
