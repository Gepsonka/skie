//! Skie's own local Kubernetes cluster: a single-node [k3s](https://k3s.io) running in a
//! privileged container inside the Podman machine (or directly on Linux).
//!
//! The container publishes the API server on `127.0.0.1:6443`, so the host's `kubectl` reaches
//! it, and Skie adds a `skie` context to your kubeconfig. Data lives in a named volume, so the
//! cluster survives stop/start; deleting it removes the container, optionally the volume, and
//! the kubeconfig entries.
//!
//! Rootless Podman needs three things k3s does not do on its own, all handled here: the
//! machine must delegate the `cpuset` cgroup controller to the user session ([`Prereq`]), the
//! kubelet must be told it runs in a user namespace, and the container's own processes must be
//! moved out of the cgroup root before the kubelet takes over ([`ENTRY_SCRIPT`]).

use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use skie_quadlet::Shell;

use crate::{Error, Result};

pub const CONTAINER: &str = "skie-k3s";
pub const VOLUME: &str = "skie-k3s-data";
pub const IMAGE: &str = "docker.io/rancher/k3s:v1.31.4-k3s1";
pub const API_PORT: u16 = 6443;
/// The kubeconfig context (and cluster and user) name Skie adds.
pub const CONTEXT: &str = "skie";
pub const API_SERVER: &str = "https://127.0.0.1:6443";

const DELEGATE_FILE: &str = "/etc/systemd/system/user@.service.d/delegate.conf";

/// Runs `podman <args>` and returns stdout.
pub trait Podman: Send + Sync {
    /// # Errors
    ///
    /// Fails if podman cannot be found or started, or exits non-zero ([`Error::Podman`] with its stderr).
    fn run(&self, args: &[String]) -> Result<String>;

    /// Streams `podman save <reference>` into the cluster container's `ctr images import`.
    ///
    /// # Errors
    ///
    /// Fails if podman cannot be found or started, or if either the save or the import exits
    /// non-zero (e.g. the image does not exist, or the cluster container is not running).
    fn import_image(&self, reference: &str) -> Result<String>;
}

impl Podman for std::sync::Arc<dyn Podman> {
    fn run(&self, args: &[String]) -> Result<String> {
        (**self).run(args)
    }

    fn import_image(&self, reference: &str) -> Result<String> {
        (**self).import_image(reference)
    }
}

/// The real `podman` binary.
#[derive(Clone, Debug, Default)]
pub struct SystemPodman;

impl Podman for SystemPodman {
    fn run(&self, args: &[String]) -> Result<String> {
        let bin = skie_podman::machine::find_podman()
            .ok_or_else(|| Error::Invalid("the `podman` executable was not found".into()))?;
        let mut cmd = Command::new(bin);
        skie_podman::process::no_console(&mut cmd);
        let out = cmd
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(Error::Io)?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(Error::Podman {
                command: args.first().cloned().unwrap_or_default(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            })
        }
    }

    fn import_image(&self, reference: &str) -> Result<String> {
        let bin = skie_podman::machine::find_podman()
            .ok_or_else(|| Error::Invalid("the `podman` executable was not found".into()))?;
        let mut save_cmd = Command::new(&bin);
        skie_podman::process::no_console(&mut save_cmd);
        let mut save = save_cmd
            .args(["save", reference])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(Error::Io)?;
        let tar = save
            .stdout
            .take()
            .ok_or_else(|| Error::Invalid("no output from podman save".into()))?;
        let mut import_cmd = Command::new(&bin);
        skie_podman::process::no_console(&mut import_cmd);
        let import = import_cmd
            .args([
                "exec", "-i", CONTAINER, "ctr", "-n", "k8s.io", "images", "import", "-",
            ])
            .stdin(Stdio::from(tar))
            .output()
            .map_err(Error::Io)?;
        let saved = save.wait_with_output().map_err(Error::Io)?;
        if !saved.status.success() {
            return Err(Error::Podman {
                command: "save".into(),
                stderr: String::from_utf8_lossy(&saved.stderr).trim().to_owned(),
            });
        }
        if !import.status.success() {
            return Err(Error::Podman {
                command: "exec ctr images import".into(),
                stderr: String::from_utf8_lossy(&import.stderr).trim().to_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&import.stdout).trim().to_owned())
    }
}

/// Moves the container's processes into a child cgroup and hands the controllers to the kubelet
/// (cgroup v2's "no internal processes" rule), then becomes k3s. The same trick k3d and kind use.
pub const ENTRY_SCRIPT: &str = r#"if [ -f /sys/fs/cgroup/cgroup.controllers ]; then mkdir -p /sys/fs/cgroup/init; xargs -rn1 < /sys/fs/cgroup/cgroup.procs > /sys/fs/cgroup/init/cgroup.procs 2>/dev/null || true; sed -e 's/ / +/g' -e 's/^/+/' < /sys/fs/cgroup/cgroup.controllers > /sys/fs/cgroup/cgroup.subtree_control 2>/dev/null || true; fi; exec /bin/k3s "$@""#;

/// Run inside the container: ready means a node has registered and is Ready *and* the default
/// namespace's service account exists (pods can't be created before that).
const READY_PROBE: &str = "kubectl get serviceaccount default -n default -o name && kubectl wait --for=condition=Ready nodes --all --timeout=2s";

/// Where the cluster stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// No container yet.
    Missing,
    Stopped,
    /// The container is up but the API server isn't answering yet.
    Starting,
    Running,
}

/// `podman container inspect --format {{.State.Status}}` plus an API probe, as a [`State`].
#[must_use]
pub fn state_from(status: &str, api_ready: bool) -> State {
    match status.trim() {
        "running" if api_ready => State::Running,
        "running" | "created" | "initialized" => State::Starting,
        _ => State::Stopped,
    }
}

/// `podman run` arguments that create the cluster container.
pub fn run_args() -> Vec<String> {
    let mut a: Vec<String> = [
        "run",
        "-d",
        "--name",
        CONTAINER,
        "--hostname",
        "skie",
        "--privileged",
        "-p",
        "127.0.0.1:6443:6443",
        "-v",
        "skie-k3s-data:/var/lib/rancher/k3s",
        "--entrypoint",
        "sh",
        IMAGE,
        "-c",
        ENTRY_SCRIPT,
        "sh",
        "server",
        // Services get reached through `kubectl port-forward`; no ingress controller.
        "--disable=traefik",
        "--tls-san=127.0.0.1",
        "--write-kubeconfig-mode=644",
        // Rootless: the kubelet runs inside a user namespace and may not touch conntrack.
        "--kubelet-arg=feature-gates=KubeletInUserNamespace=true",
        "--kube-proxy-arg=conntrack-max-per-core=0",
    ]
    .map(str::to_owned)
    .into();
    a.shrink_to_fit();
    a
}

/// Result of checking that the VM can host Kubernetes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prereq {
    Ready,
    /// `cpuset` is missing from the delegated controllers; see [`Cluster::fix_delegation`].
    NeedsDelegation,
}

/// The new contents of the systemd drop-in that delegates cgroup controllers, given the old
/// contents: every controller k3s needs is present, anything else on the line is kept.
pub fn delegate_conf(existing: Option<&str>) -> String {
    const NEEDED: [&str; 5] = ["cpuset", "cpu", "io", "memory", "pids"];
    let mut have: Vec<String> = Vec::new();
    let mut other: Vec<String> = Vec::new();
    for line in existing.unwrap_or_default().lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Delegate=") {
            have.extend(rest.split_whitespace().map(str::to_owned));
        } else if !t.is_empty() && t != "[Service]" {
            other.push(t.to_owned());
        }
    }
    for n in NEEDED {
        if !have.iter().any(|h| h == n) {
            have.push(n.to_owned());
        }
    }
    // Keep a stable, readable order: the needed ones first.
    have.sort_by_key(|h| NEEDED.iter().position(|n| n == h).unwrap_or(usize::MAX));
    have.dedup();
    let mut out = format!("[Service]\nDelegate={}\n", have.join(" "));
    for o in other {
        out.push_str(&o);
        out.push('\n');
    }
    out
}

pub struct Cluster<P, S> {
    podman: P,
    vm: S,
}

impl<P: Podman, S: Shell> Cluster<P, S> {
    /// `vm` runs shell scripts where the containers run (inside the machine, or locally).
    pub const fn new(podman: P, vm: S) -> Self {
        Self { podman, vm }
    }

    fn p(&self, args: &[&str]) -> Result<String> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.podman.run(&args)
    }

    fn sh(&self, script: &str, stdin: Option<&str>) -> Result<String> {
        self.vm
            .sh(script, stdin)
            .map_err(|e| Error::Invalid(e.to_string()))?
            .into_result()
            .map_err(|e| Error::Invalid(e.to_string()))
    }

    // ---- state --------------------------------------------------------------------------

    /// Where the cluster container stands, probing the API server if it is running.
    ///
    /// # Errors
    ///
    /// Fails if `podman container inspect` fails for any reason other than the container not
    /// existing (which is [`State::Missing`]).
    pub fn state(&self) -> Result<State> {
        let status = match self.p(&[
            "container",
            "inspect",
            CONTAINER,
            "--format",
            "{{.State.Status}}",
        ]) {
            Ok(s) => s,
            Err(Error::Podman { stderr, .. })
                if stderr.contains("no such") || stderr.contains("No such") =>
            {
                return Ok(State::Missing);
            }
            Err(e) => return Err(e),
        };
        let ready = status.trim() == "running"
            && self
                .p(&["exec", CONTAINER, "sh", "-c", READY_PROBE])
                .is_ok();
        Ok(state_from(&status, ready))
    }

    /// Whether the VM delegates the cgroup controllers k3s needs to the user session.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the script cannot be run in the VM or exits non-zero.
    pub fn prereq(&self) -> Result<Prereq> {
        let out = self.sh(
            "u=$(id -u); f=/sys/fs/cgroup/user.slice/user-$u.slice/user@$u.service/cgroup.controllers; \
             if [ -r \"$f\" ]; then grep -qw cpuset \"$f\" && echo ok || echo missing; \
             else [ \"$u\" = 0 ] && echo ok || echo missing; fi",
            None,
        )?;
        Ok(if out.trim() == "ok" {
            Prereq::Ready
        } else {
            Prereq::NeedsDelegation
        })
    }

    /// Adds `cpuset` (and the rest) to the delegated controllers. Takes effect after the machine
    /// restarts; needs passwordless `sudo`, which Podman machines have.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the script cannot be run in the VM or exits non-zero (e.g. `sudo` asks for a password).
    pub fn fix_delegation(&self) -> Result<()> {
        let existing = self
            .sh(
                &format!("sudo -n cat {DELEGATE_FILE} 2>/dev/null; true"),
                None,
            )
            .unwrap_or_default();
        let conf = delegate_conf((!existing.trim().is_empty()).then_some(existing.as_str()));
        self.sh(
            &format!(
                "sudo -n mkdir -p /etc/systemd/system/user@.service.d && sudo -n tee {DELEGATE_FILE} >/dev/null && sudo -n systemctl daemon-reload"
            ),
            Some(&conf),
        )
        .map(drop)
    }

    // ---- lifecycle ----------------------------------------------------------------------

    /// Pulls the k3s image.
    ///
    /// # Errors
    ///
    /// Fails if `podman pull` fails (e.g. no network, or the registry refuses).
    pub fn pull_image(&self) -> Result<()> {
        self.p(&["pull", IMAGE]).map(drop)
    }

    /// Creates and starts the container. The data volume is created by `podman run`.
    ///
    /// # Errors
    ///
    /// Fails if `podman run` fails (e.g. the container already exists or port 6443 is taken).
    pub fn create_container(&self) -> Result<()> {
        let args = run_args();
        self.podman.run(&args).map(drop)
    }

    /// Starts the existing cluster container.
    ///
    /// # Errors
    ///
    /// Fails if `podman start` fails (e.g. the container does not exist).
    pub fn start(&self) -> Result<()> {
        self.p(&["start", CONTAINER]).map(drop)
    }

    /// Stops the cluster container, giving k3s 20 seconds to shut down.
    ///
    /// # Errors
    ///
    /// Fails if `podman stop` fails (e.g. the container does not exist).
    pub fn stop(&self) -> Result<()> {
        self.p(&["stop", "-t", "20", CONTAINER]).map(drop)
    }

    /// Removes the container; with `purge`, also the data volume (all cluster state).
    ///
    /// # Errors
    ///
    /// Fails if `podman rm` or (with `purge`) `podman volume rm` fails.
    pub fn delete(&self, purge: bool) -> Result<()> {
        // -v also removes the image's anonymous volumes (kubelet, CNI, logs) so nothing leaks.
        self.p(&["rm", "-f", "-v", CONTAINER])?;
        if purge {
            self.p(&["volume", "rm", "-f", VOLUME])?;
        }
        Ok(())
    }

    /// Polls until the API server answers `/readyz`, or `timeout` passes.
    ///
    /// # Errors
    ///
    /// Fails if checking the state fails, or [`Error::Invalid`] if `timeout` passes first.
    pub fn wait_ready(&self, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            if self.state()? == State::Running {
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(Error::Invalid(format!(
                    "the cluster did not become ready within {}s; see `podman logs {CONTAINER}`",
                    timeout.as_secs()
                )));
            }
            thread::sleep(Duration::from_secs(2));
        }
    }

    /// The cluster's admin kubeconfig, retargeted to the `skie` context on `127.0.0.1:6443`.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be read from the container (e.g. it is not running or k3s has
    /// not written it yet) or is not a kubeconfig that can be retargeted.
    pub fn kubeconfig(&self) -> Result<String> {
        let raw = self.p(&["exec", CONTAINER, "cat", "/etc/rancher/k3s/k3s.yaml"])?;
        crate::kubeconfig_edit::retarget(&raw, CONTEXT, API_SERVER)
    }

    /// Loads a local image into the cluster's containerd so pods can use it without a registry.
    ///
    /// # Errors
    ///
    /// See [`Podman::import_image`].
    pub fn import_image(&self, reference: &str) -> Result<String> {
        self.podman.import_image(reference)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use skie_quadlet::{Result as QResult, shell::Output};

    use super::*;

    #[derive(Default)]
    struct FakePodman {
        calls: Mutex<Vec<Vec<String>>>,
        /// First matching (prefix of joined args) reply wins.
        replies: Mutex<Vec<(String, Result<String>)>>,
    }

    impl FakePodman {
        fn reply(&self, prefix: &str, r: Result<String>) {
            self.replies.lock().unwrap().push((prefix.into(), r));
        }
        fn joined(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|a| a.join(" "))
                .collect()
        }
    }

    impl Podman for &FakePodman {
        fn import_image(&self, reference: &str) -> Result<String> {
            self.calls
                .lock()
                .unwrap()
                .push(vec!["import".into(), reference.into()]);
            Ok("imported".into())
        }

        fn run(&self, args: &[String]) -> Result<String> {
            self.calls.lock().unwrap().push(args.to_vec());
            let line = args.join(" ");
            let replies = self.replies.lock().unwrap();
            replies
                .iter()
                .find(|(p, _)| line.starts_with(p.as_str()))
                .map_or_else(
                    || Ok(String::new()),
                    |(_, reply)| match reply {
                        Ok(s) => Ok(s.clone()),
                        Err(Error::Podman { command, stderr }) => Err(Error::Podman {
                            command: command.clone(),
                            stderr: stderr.clone(),
                        }),
                        Err(e) => Err(Error::Invalid(e.to_string())),
                    },
                )
        }
    }

    #[derive(Default)]
    struct FakeVm {
        scripts: Mutex<Vec<(String, Option<String>)>>,
        out: Mutex<String>,
    }

    impl Shell for &FakeVm {
        fn sh(&self, script: &str, stdin: Option<&str>) -> QResult<Output> {
            self.scripts
                .lock()
                .unwrap()
                .push((script.into(), stdin.map(str::to_owned)));
            Ok(Output {
                ok: true,
                stdout: self.out.lock().unwrap().clone(),
                stderr: String::new(),
            })
        }
    }

    fn no_such() -> Error {
        Error::Podman {
            command: "container".into(),
            stderr: "no such container".into(),
        }
    }

    #[test]
    fn state_follows_podman_and_the_api() {
        assert_eq!(state_from("running\n", true), State::Running);
        assert_eq!(state_from("running", false), State::Starting);
        assert_eq!(state_from("created", false), State::Starting);
        assert_eq!(state_from("exited", false), State::Stopped);
        assert_eq!(state_from("", false), State::Stopped);
    }

    #[test]
    fn a_missing_container_is_not_an_error() {
        let (p, vm) = (FakePodman::default(), FakeVm::default());
        p.reply("container inspect", Err(no_such()));
        assert_eq!(Cluster::new(&p, &vm).state().unwrap(), State::Missing);
        // Other failures are.
        let p2 = FakePodman::default();
        p2.reply(
            "container inspect",
            Err(Error::Podman {
                command: "container".into(),
                stderr: "cannot connect".into(),
            }),
        );
        assert!(Cluster::new(&p2, &vm).state().is_err());
    }

    #[test]
    fn readiness_waits_for_a_ready_node_and_the_default_service_account() {
        assert!(READY_PROBE.contains("serviceaccount default"));
        assert!(READY_PROBE.contains("condition=Ready nodes --all"));
    }

    #[test]
    fn running_needs_the_api_to_answer() {
        let (p, vm) = (FakePodman::default(), FakeVm::default());
        p.reply("container inspect", Ok("running\n".into()));
        p.reply("exec skie-k3s sh -c", Err(Error::Invalid("not yet".into())));
        assert_eq!(Cluster::new(&p, &vm).state().unwrap(), State::Starting);
        let p = FakePodman::default();
        p.reply("container inspect", Ok("running\n".into()));
        assert_eq!(Cluster::new(&p, &vm).state().unwrap(), State::Running);
        // A stopped container isn't probed.
        let p = FakePodman::default();
        p.reply("container inspect", Ok("exited\n".into()));
        assert_eq!(Cluster::new(&p, &vm).state().unwrap(), State::Stopped);
        assert_eq!(p.joined().len(), 1);
    }

    #[test]
    fn run_args_have_everything_rootless_k3s_needs() {
        let a = run_args();
        let line = a.join(" ");
        assert_eq!(&a[..4], ["run", "-d", "--name", CONTAINER]);
        assert!(a.contains(&"--privileged".to_owned()));
        assert!(
            line.contains("-p 127.0.0.1:6443:6443"),
            "API only on localhost"
        );
        assert!(line.contains("-v skie-k3s-data:/var/lib/rancher/k3s"));
        assert!(line.contains("--entrypoint sh"));
        assert!(line.contains("feature-gates=KubeletInUserNamespace=true"));
        assert!(line.contains("conntrack-max-per-core=0"));
        assert!(line.contains(IMAGE));
        // The cgroup evacuation runs before k3s and k3s gets its arguments.
        let script_at = a.iter().position(|x| x == ENTRY_SCRIPT).unwrap();
        assert_eq!(a[script_at - 1], "-c");
        assert_eq!(&a[script_at + 1..script_at + 3], ["sh", "server"]);
        assert!(
            ENTRY_SCRIPT.contains("cgroup.subtree_control") && ENTRY_SCRIPT.ends_with("\"$@\"")
        );
    }

    #[test]
    fn delegation_conf_adds_cpuset_and_keeps_the_rest() {
        let fedora = "[Service]\nDelegate=memory pids cpu io\n";
        assert_eq!(
            delegate_conf(Some(fedora)),
            "[Service]\nDelegate=cpuset cpu io memory pids\n"
        );
        assert_eq!(
            delegate_conf(None),
            "[Service]\nDelegate=cpuset cpu io memory pids\n"
        );
        // Already complete: unchanged apart from ordering; extras and other keys survive.
        let rich = "[Service]\nDelegate=cpuset cpu io memory pids hugetlb\nTasksMax=infinity\n";
        let out = delegate_conf(Some(rich));
        assert_eq!(
            out,
            "[Service]\nDelegate=cpuset cpu io memory pids hugetlb\nTasksMax=infinity\n"
        );
        // Idempotent.
        assert_eq!(delegate_conf(Some(&out)), out);
    }

    #[test]
    fn prereq_reads_the_vm_and_the_fix_writes_a_dropin() {
        let (p, vm) = (FakePodman::default(), FakeVm::default());
        *vm.out.lock().unwrap() = "missing\n".into();
        let c = Cluster::new(&p, &vm);
        assert_eq!(c.prereq().unwrap(), Prereq::NeedsDelegation);
        *vm.out.lock().unwrap() = "ok\n".into();
        assert_eq!(c.prereq().unwrap(), Prereq::Ready);

        *vm.out.lock().unwrap() = "[Service]\nDelegate=memory pids cpu io\n".into();
        c.fix_delegation().unwrap();
        let (script, stdin) = vm.scripts.lock().unwrap().last().cloned().unwrap();
        assert!(script.contains("sudo -n tee /etc/systemd/system/user@.service.d/delegate.conf"));
        assert!(script.ends_with("systemctl daemon-reload"));
        assert_eq!(
            stdin.as_deref(),
            Some("[Service]\nDelegate=cpuset cpu io memory pids\n")
        );
    }

    #[test]
    fn lifecycle_commands_target_the_skie_container() {
        let (p, vm) = (FakePodman::default(), FakeVm::default());
        let c = Cluster::new(&p, &vm);
        c.pull_image().unwrap();
        c.start().unwrap();
        c.stop().unwrap();
        c.delete(false).unwrap();
        c.delete(true).unwrap();
        let calls = p.joined();
        assert_eq!(calls[0], format!("pull {IMAGE}"));
        assert_eq!(calls[1], "start skie-k3s");
        assert_eq!(calls[2], "stop -t 20 skie-k3s");
        assert_eq!(calls[3], "rm -f -v skie-k3s");
        assert_eq!(
            &calls[4..],
            ["rm -f -v skie-k3s", "volume rm -f skie-k3s-data"]
        );
    }

    #[test]
    fn importing_an_image_goes_through_the_podman_seam() {
        let (p, vm) = (FakePodman::default(), FakeVm::default());
        assert_eq!(
            Cluster::new(&p, &vm)
                .import_image("localhost/app:1")
                .unwrap(),
            "imported"
        );
        assert_eq!(p.joined(), ["import localhost/app:1"]);
    }

    #[test]
    fn kubeconfig_comes_back_as_the_skie_context() {
        let (p, vm) = (FakePodman::default(), FakeVm::default());
        p.reply(
            "exec skie-k3s cat",
            Ok("apiVersion: v1\nclusters:\n- cluster: {server: 'https://127.0.0.1:6443'}\n  name: default\nusers:\n- name: default\n  user: {token: t}\ncontexts:\n- context: {cluster: default, user: default}\n  name: default\ncurrent-context: default\n".into()),
        );
        let yaml = Cluster::new(&p, &vm).kubeconfig().unwrap();
        let cfg = crate::Kubeconfig::parse(&yaml).unwrap();
        assert_eq!(cfg.contexts[0].name, CONTEXT);
        assert_eq!(cfg.contexts[0].server.as_deref(), Some(API_SERVER));
    }
}
