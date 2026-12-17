//! The local cluster side of the engine bridge: Skie's own single-node k3s, which runs in a
//! container inside the Podman machine (see `skie_kube::cluster`).
//!
//! Enabling can take minutes (it pulls an image, and may restart the machine), so every command
//! runs on its own thread and reports progress as it goes. Like the machines and quadlets this
//! never needs the Podman API, so it works while the engine is down.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use skie_kube::cluster::{Cluster, Podman, State, SystemPodman};
use skie_kube::local::{self, Enabled};
use skie_podman::machine;
use skie_quadlet::{Shell, SystemShell};

use crate::engine::Msg;

/// Why there is nowhere to run the cluster.
const NO_PLACE: &str =
    "Start a Podman machine (Machines page, 7) to run a local Kubernetes cluster.";

/// One cluster operation at a time: a second command waits for the first, so an image load never
/// races an enable that is still creating the container.
static BUSY: Mutex<()> = Mutex::new(());

/// A request about the local cluster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClusterCommand {
    /// Read the container's state (cheap); answered with [`ClusterReport::State`].
    Refresh,
    /// Create the cluster, or start it if it exists, and add the `skie` kubeconfig context.
    Enable {
        /// Whether the user agreed to restart the Podman machine if it needs a config change.
        restart_approved: bool,
    },
    /// Stop the cluster, keeping its data.
    Stop,
    /// Delete the cluster, its data and the `skie` kubeconfig context.
    Delete,
    /// Load a local image into the cluster, so pods can use it without a registry.
    LoadImage {
        /// The image, as Podman names it (`localhost/web:latest`).
        reference: String,
    },
}

/// How a finished command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClusterOutcome {
    /// The cluster is running and the `skie` context is in the kubeconfig.
    Enabled,
    /// Nothing was changed: the machine needs a restart, which the user has not approved.
    NeedsRestart,
    /// The cluster is stopped.
    Stopped,
    /// The cluster, its data and its context are gone.
    Deleted,
    /// The image is in the cluster.
    Loaded(String),
}

/// A report from a cluster command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClusterReport {
    /// Where the cluster stands, or why that could not be read.
    State(Result<State, String>),
    /// What a long operation is doing now.
    Progress(String),
    /// A command ended.
    Finished(Result<ClusterOutcome, String>),
}

/// Run `command` against the real system and report. `send` returns `false` once the UI is gone.
pub fn run(command: ClusterCommand, send: &dyn Fn(Msg) -> bool) {
    let _turn = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
    let machines = machine::list_machines().unwrap_or_default();
    let Some((backend, machine)) = local::backend_for(&machines) else {
        let report = match command {
            ClusterCommand::Refresh => ClusterReport::State(Err(NO_PLACE.to_owned())),
            _ => ClusterReport::Finished(Err(NO_PLACE.to_owned())),
        };
        send(Msg::Cluster(report));
        return;
    };
    let cluster = Cluster::new(SystemPodman, SystemShell::new(backend));
    let path = local::kubeconfig_path();
    handle(
        &cluster,
        &Setup {
            machine: machine.as_deref(),
            kubeconfig: path.as_deref(),
            restart: &local::restart_machine,
        },
        command,
        send,
    );
}

/// What a command needs besides the cluster itself.
pub struct Setup<'a> {
    /// The running machine's name; `None` where Podman is local.
    pub machine: Option<&'a str>,
    /// The kubeconfig file to edit.
    pub kubeconfig: Option<&'a Path>,
    /// Restarts the named machine.
    pub restart: &'a dyn Fn(&str) -> skie_kube::Result<()>,
}

impl std::fmt::Debug for Setup<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Setup")
            .field("machine", &self.machine)
            .field("kubeconfig", &self.kubeconfig)
            .finish_non_exhaustive()
    }
}

/// Run `command` through `cluster` and report.
pub fn handle<P: Podman, S: Shell>(
    cluster: &Cluster<P, S>,
    setup: &Setup<'_>,
    command: ClusterCommand,
    send: &dyn Fn(Msg) -> bool,
) {
    let outcome = match command {
        ClusterCommand::Refresh => {
            send(Msg::Cluster(ClusterReport::State(
                cluster.state().map_err(|error| error.to_string()),
            )));
            return;
        }
        ClusterCommand::Enable { restart_approved } => {
            enable(cluster, setup, restart_approved, send)
        }
        ClusterCommand::Stop => {
            send(progress("Stopping Kubernetes…"));
            cluster
                .stop()
                .map(|()| ClusterOutcome::Stopped)
                .map_err(|error| error.to_string())
        }
        ClusterCommand::Delete => {
            send(progress("Deleting the cluster…"));
            delete(cluster, setup.kubeconfig)
        }
        ClusterCommand::LoadImage { reference } => {
            send(progress(&format!("Loading {reference} into Kubernetes…")));
            cluster
                .import_image(&reference)
                .map(|_| ClusterOutcome::Loaded(reference))
                .map_err(|error| error.to_string())
        }
    };
    send(Msg::Cluster(ClusterReport::Finished(outcome)));
    send(Msg::Cluster(ClusterReport::State(
        cluster.state().map_err(|error| error.to_string()),
    )));
}

fn progress(text: &str) -> Msg {
    Msg::Cluster(ClusterReport::Progress(text.to_owned()))
}

fn enable<P: Podman, S: Shell>(
    cluster: &Cluster<P, S>,
    setup: &Setup<'_>,
    restart_approved: bool,
    send: &dyn Fn(Msg) -> bool,
) -> Result<ClusterOutcome, String> {
    let path = setup
        .kubeconfig
        .ok_or("Could not locate a kubeconfig file")?;
    let restart = || {
        let name = setup.machine.ok_or_else(|| {
            skie_kube::Error::Invalid("there is no Podman machine to restart".to_owned())
        })?;
        (setup.restart)(name)
    };
    let report = |text: &str| {
        let _sent = send(progress(text));
    };
    match local::enable(cluster, restart_approved, &restart, &report, path) {
        Ok(Enabled::Done) => Ok(ClusterOutcome::Enabled),
        Ok(Enabled::NeedsRestart) => Ok(ClusterOutcome::NeedsRestart),
        Err(error) => Err(error.to_string()),
    }
}

fn delete<P: Podman, S: Shell>(
    cluster: &Cluster<P, S>,
    kubeconfig: Option<&Path>,
) -> Result<ClusterOutcome, String> {
    cluster.delete(true).map_err(|error| error.to_string())?;
    if let Some(path) = kubeconfig {
        local::remove_context(path).map_err(|error| error.to_string())?;
    }
    Ok(ClusterOutcome::Deleted)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use skie_kube::cluster::{Cluster, Podman, State};
    use skie_quadlet::shell::Output;
    use skie_quadlet::{Result as QuadletResult, Shell};

    use super::{ClusterCommand, ClusterOutcome, ClusterReport, Setup, handle};
    use crate::engine::Msg;

    const K3S: &str = "apiVersion: v1\nclusters:\n- cluster: {server: 'https://10.0.0.1:6443'}\n  name: default\nusers:\n- name: default\n  user: {token: t}\ncontexts:\n- context: {cluster: default, user: default}\n  name: default\ncurrent-context: default\n";

    /// A Podman whose container is in `status` (`None`: there is none), and records its calls.
    struct FakePodman {
        status: Mutex<Option<&'static str>>,
        calls: Mutex<Vec<String>>,
    }

    impl FakePodman {
        fn new(status: Option<&'static str>) -> Self {
            Self {
                status: Mutex::new(status),
                calls: Mutex::default(),
            }
        }

        fn saw(&self, needle: &str) -> bool {
            self.calls
                .lock()
                .is_ok_and(|calls| calls.iter().any(|call| call.contains(needle)))
        }
    }

    impl Podman for &FakePodman {
        fn run(&self, args: &[String]) -> skie_kube::Result<String> {
            let line = args.join(" ");
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(line.clone());
            }
            let status = self.status.lock().map_or(None, |status| *status);
            if line.starts_with("container inspect") {
                return match status {
                    Some(status) => Ok(status.to_owned()),
                    None => Err(skie_kube::Error::Podman {
                        command: "container".to_owned(),
                        stderr: "no such container".to_owned(),
                    }),
                };
            }
            let next = if line.starts_with("run ") || line.starts_with("start ") {
                Some(Some("running"))
            } else if line.starts_with("rm ") {
                Some(None)
            } else if line.starts_with("stop ") {
                Some(Some("exited"))
            } else {
                None
            };
            if let (Some(next), Ok(mut status)) = (next, self.status.lock()) {
                *status = next;
            }
            if line.starts_with("exec skie-k3s cat") {
                return Ok(K3S.to_owned());
            }
            Ok(String::new())
        }

        fn import_image(&self, reference: &str) -> skie_kube::Result<String> {
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(format!("import {reference}"));
            }
            Ok("imported".to_owned())
        }
    }

    /// A machine that delegates cpuset (`ok`) or does not.
    struct FakeVm(bool);

    impl Shell for &FakeVm {
        fn sh(&self, script: &str, _stdin: Option<&str>) -> QuadletResult<Output> {
            let stdout = if script.contains("cgroup.controllers") {
                if self.0 { "ok" } else { "missing" }
            } else {
                ""
            };
            Ok(Output {
                ok: true,
                stdout: stdout.to_owned(),
                stderr: String::new(),
            })
        }
    }

    fn temp_kubeconfig(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skie-tui-{}-{name}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).expect("a temp dir");
        dir.join("config")
    }

    fn run(
        podman: &FakePodman,
        vm: &FakeVm,
        command: ClusterCommand,
        path: &std::path::Path,
        restarts: &Mutex<Vec<String>>,
    ) -> Vec<Msg> {
        let sent = Mutex::new(Vec::new());
        let restart = |name: &str| {
            if let Ok(mut restarts) = restarts.lock() {
                restarts.push(name.to_owned());
            }
            Ok(())
        };
        handle(
            &Cluster::new(podman, vm),
            &Setup {
                machine: Some("dev"),
                kubeconfig: Some(path),
                restart: &restart,
            },
            command,
            &|msg| {
                if let Ok(mut sent) = sent.lock() {
                    sent.push(msg);
                }
                true
            },
        );
        sent.into_inner().unwrap_or_default()
    }

    fn reports(msgs: &[Msg]) -> Vec<&ClusterReport> {
        msgs.iter()
            .filter_map(|msg| match msg {
                Msg::Cluster(report) => Some(report),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn refresh_reports_the_state_only() {
        let msgs = run(
            &FakePodman::new(None),
            &FakeVm(true),
            ClusterCommand::Refresh,
            &temp_kubeconfig("refresh"),
            &Mutex::default(),
        );
        assert_eq!(
            reports(&msgs),
            vec![&ClusterReport::State(Ok(State::Missing))]
        );
    }

    #[test]
    fn enabling_creates_the_cluster_and_adds_the_context() {
        let podman = FakePodman::new(None);
        let path = temp_kubeconfig("enable");
        let msgs = run(
            &podman,
            &FakeVm(true),
            ClusterCommand::Enable {
                restart_approved: false,
            },
            &path,
            &Mutex::default(),
        );
        assert!(podman.saw("pull "), "the image is pulled");
        assert!(podman.saw("run "), "the container is created");
        let found = reports(&msgs);
        assert!(
            found.contains(&&ClusterReport::Finished(Ok(ClusterOutcome::Enabled))),
            "{found:?}"
        );
        assert_eq!(
            found.last(),
            Some(&&ClusterReport::State(Ok(State::Running))),
            "the new state follows"
        );
        assert!(
            found
                .iter()
                .any(|report| matches!(report, ClusterReport::Progress(text) if text.contains("Creating"))),
            "progress is reported: {found:?}"
        );
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            skie_kube::kubeconfig_edit::has_context(&text, "skie"),
            "the skie context is written: {text}"
        );
    }

    #[test]
    fn a_machine_that_needs_a_restart_waits_for_approval_and_changes_nothing() {
        let podman = FakePodman::new(None);
        let restarts = Mutex::default();
        let msgs = run(
            &podman,
            &FakeVm(false),
            ClusterCommand::Enable {
                restart_approved: false,
            },
            &temp_kubeconfig("needs-restart"),
            &restarts,
        );
        assert!(
            reports(&msgs).contains(&&ClusterReport::Finished(Ok(ClusterOutcome::NeedsRestart))),
            "{msgs:?}"
        );
        assert!(!podman.saw("pull "), "nothing was pulled");
        assert!(
            restarts.lock().is_ok_and(|restarts| restarts.is_empty()),
            "the machine was not restarted"
        );
    }

    #[test]
    fn an_approved_restart_restarts_the_named_machine_and_fails_if_it_did_not_help() {
        let restarts = Mutex::default();
        let msgs = run(
            &FakePodman::new(None),
            &FakeVm(false),
            ClusterCommand::Enable {
                restart_approved: true,
            },
            &temp_kubeconfig("approved"),
            &restarts,
        );
        assert_eq!(
            restarts
                .lock()
                .map(|restarts| restarts.clone())
                .unwrap_or_default(),
            vec!["dev".to_owned()],
            "the machine named dev restarts"
        );
        assert!(
            reports(&msgs)
                .iter()
                .any(|report| matches!(report, ClusterReport::Finished(Err(_)))),
            "still missing delegation after the restart is an error: {msgs:?}"
        );
    }

    #[test]
    fn stopping_and_deleting_report_their_outcome_and_deleting_removes_the_context() {
        let podman = FakePodman::new(Some("running"));
        let path = temp_kubeconfig("delete");
        std::fs::write(&path, "contexts: []\n").expect("write");
        skie_kube::local::add_context(K3S_SKIE, &path).expect("add");
        let msgs = run(
            &podman,
            &FakeVm(true),
            ClusterCommand::Stop,
            &path,
            &Mutex::default(),
        );
        assert!(
            reports(&msgs).contains(&&ClusterReport::Finished(Ok(ClusterOutcome::Stopped))),
            "{msgs:?}"
        );
        let msgs = run(
            &podman,
            &FakeVm(true),
            ClusterCommand::Delete,
            &path,
            &Mutex::default(),
        );
        assert!(
            reports(&msgs).contains(&&ClusterReport::Finished(Ok(ClusterOutcome::Deleted))),
            "{msgs:?}"
        );
        assert!(podman.saw("volume rm"), "the data volume goes too");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            !skie_kube::kubeconfig_edit::has_context(&text, "skie"),
            "the context is removed: {text}"
        );
    }

    const K3S_SKIE: &str = "apiVersion: v1\nclusters:\n- cluster: {server: 'https://127.0.0.1:6443'}\n  name: skie\nusers:\n- name: skie\n  user: {token: t}\ncontexts:\n- context: {cluster: skie, user: skie}\n  name: skie\ncurrent-context: skie\n";

    #[test]
    fn loading_an_image_imports_it_and_names_it_in_the_outcome() {
        let podman = FakePodman::new(Some("running"));
        let msgs = run(
            &podman,
            &FakeVm(true),
            ClusterCommand::LoadImage {
                reference: "localhost/web:latest".to_owned(),
            },
            &temp_kubeconfig("load"),
            &Mutex::default(),
        );
        assert!(podman.saw("import localhost/web:latest"), "imported");
        assert!(
            reports(&msgs).contains(&&ClusterReport::Finished(Ok(ClusterOutcome::Loaded(
                "localhost/web:latest".to_owned()
            )))),
            "{msgs:?}"
        );
    }
}
