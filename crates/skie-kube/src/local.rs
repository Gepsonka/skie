//! Setting up Skie's local Kubernetes cluster end to end.
//!
//! The enable sequence, and keeping the `skie` context in the user's kubeconfig. Shared by the
//! desktop app and the terminal UI, so it knows nothing about either: progress and the machine
//! restart are passed in.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use skie_podman::machine::{self, Machine};
use skie_quadlet::{Backend, Shell};

use crate::{
    Result,
    cluster::{self, Cluster, Podman, Prereq, State},
    kubeconfig::config_paths,
    kubeconfig_edit,
};

/// How long enabling waits for the API server before giving up.
pub const READY_TIMEOUT: Duration = Duration::from_secs(300);

/// What an enable run ended with.
#[derive(Debug, PartialEq, Eq)]
pub enum Enabled {
    Done,
    /// Stopped before changing anything: the machine needs a restart the user hasn't approved.
    NeedsRestart,
}

/// The enable sequence, with the machine restart and progress reporting injected.
///
/// # Errors
///
/// When a prerequisite is missing, a step's command fails, or the kubeconfig can't be written.
pub fn enable<P: Podman, S: Shell>(
    cluster: &Cluster<P, S>,
    restart_approved: bool,
    restart_machine: &dyn Fn() -> Result<()>,
    progress: &dyn Fn(&str),
    kubeconfig_path: &Path,
) -> Result<Enabled> {
    match cluster.state()? {
        State::Running => {}
        State::Starting | State::Stopped => {
            progress("Starting Kubernetes…");
            if cluster.state()? == State::Stopped {
                cluster.start()?;
            }
            cluster.wait_ready(READY_TIMEOUT)?;
        }
        State::Missing => {
            progress("Checking the Podman machine…");
            if cluster.prereq()? == Prereq::NeedsDelegation {
                if !restart_approved {
                    return Ok(Enabled::NeedsRestart);
                }
                progress("Updating the machine's cgroup settings…");
                cluster.fix_delegation()?;
                progress("Restarting the Podman machine…");
                restart_machine()?;
                if cluster.prereq()? == Prereq::NeedsDelegation {
                    return Err(crate::Error::NeedsCgroupDelegation);
                }
            }
            progress("Pulling the k3s image (first time only)…");
            cluster.pull_image()?;
            progress("Creating the cluster…");
            cluster.create_container()?;
            progress("Waiting for Kubernetes to start…");
            cluster.wait_ready(READY_TIMEOUT)?;
        }
    }
    progress("Adding the skie context to your kubeconfig…");
    add_context(&cluster.kubeconfig()?, kubeconfig_path)?;
    Ok(Enabled::Done)
}

/// Stops and starts the named Podman machine (running containers stop).
///
/// # Errors
///
/// When Podman fails to stop or start the machine.
pub fn restart_machine(name: &str) -> Result<()> {
    machine::stop_machine(name)
        .and_then(|()| machine::start_machine(name))
        .map_err(|error| crate::Error::Invalid(error.to_string()))
}

/// Where the cluster's scripts can run, and the running machine's name.
///
/// The name is `None` on Linux, where Podman is local; otherwise it is the default running
/// machine, else any running one.
#[must_use]
pub fn backend_for(machines: &[Machine]) -> Option<(Backend, Option<String>)> {
    let running = machines
        .iter()
        .find(|m| m.running && m.default)
        .or_else(|| machines.iter().find(|m| m.running))
        .map(|m| m.name.clone());
    Backend::detect(running.as_deref()).map(|backend| (backend, running))
}

/// Merges the cluster's kubeconfig into the file at `path` (created if absent).
///
/// # Errors
///
/// When either kubeconfig can't be parsed or the file can't be written.
pub fn add_context(cluster_yaml: &str, path: &Path) -> Result<()> {
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    kubeconfig_edit::write_atomic(path, &kubeconfig_edit::merge(&existing, cluster_yaml)?)
}

/// Removes the `skie` context from the file at `path`, if it is there.
///
/// # Errors
///
/// When the kubeconfig can't be parsed or the file can't be written.
pub fn remove_context(path: &Path) -> Result<()> {
    let Ok(existing) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    if !kubeconfig_edit::has_context(&existing, cluster::CONTEXT) {
        return Ok(());
    }
    kubeconfig_edit::write_atomic(path, &kubeconfig_edit::remove(&existing, cluster::CONTEXT)?)
}

/// The kubeconfig file Skie edits: the first of `$KUBECONFIG`, else `~/.kube/config`.
pub fn kubeconfig_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    config_paths(
        std::env::var_os("KUBECONFIG").as_deref(),
        home.as_deref().map(Path::new),
    )
    .into_iter()
    .next()
}

#[cfg(test)]
mod tests {
    use super::*;

    const K3S: &str = "apiVersion: v1\nclusters:\n- cluster: {server: 'https://127.0.0.1:6443'}\n  name: skie\nusers:\n- name: skie\n  user: {token: t}\ncontexts:\n- context: {cluster: skie, user: skie}\n  name: skie\ncurrent-context: skie\n";

    #[test]
    fn add_and_remove_context_edit_the_file_in_place() {
        let dir = std::env::temp_dir().join(format!("skie-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("config");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "clusters: []\ncontexts:\n- name: mine\n  context: {cluster: c, user: u}\ncurrent-context: mine\n").unwrap();

        add_context(K3S, &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            kubeconfig_edit::has_context(&text, "skie")
                && kubeconfig_edit::has_context(&text, "mine")
        );
        assert!(
            dir.join("config.skie-backup").exists(),
            "the original was backed up"
        );

        remove_context(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !kubeconfig_edit::has_context(&text, "skie")
                && kubeconfig_edit::has_context(&text, "mine")
        );
        // Removing again, or from a missing file, is fine.
        remove_context(&path).unwrap();
        remove_context(&dir.join("absent")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
