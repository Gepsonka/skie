//! Kubernetes support for Skie.
//!
//! * [`kubeconfig`] parses `~/.kube/config` / `$KUBECONFIG` into a list of contexts (pure, tested).
//! * [`resources`] turns `kubectl get -o json` output into small display-ready summaries.
//! * [`objects`] does the same for the kinds that need no more than a few columns.
//! * [`kubectl`] runs `kubectl` for listing and applying manifests. Every call needs an explicit
//!   [`Target`] (context + optional namespace), so nothing ever acts on a cluster implicitly.
//!
//! Talking to the cluster through `kubectl` (instead of an in-process client) gives us every auth
//! method kubeconfig supports — exec plugins, OIDC, cloud providers — for free, without pulling a
//! TLS stack and an async runtime into the app.

pub mod cluster;
pub mod edit;
pub mod kubeconfig;
pub mod kubeconfig_edit;
pub mod kubectl;
pub mod local;
pub mod objects;
pub mod portforward;
pub mod resources;

pub use kubeconfig::{KubeContext, Kubeconfig};
pub use kubectl::{Kubectl, LogSource, Runner, Target};
pub use resources::ResourceKind;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid kubeconfig {path}: {message}")]
    Kubeconfig { path: String, message: String },
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("the `kubectl` executable was not found (install it, or add it to PATH)")]
    KubectlNotFound,
    #[error("`kubectl {command}` failed: {stderr}")]
    Command { command: String, stderr: String },
    #[error("unexpected output from kubectl: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
    #[error(
        "the Podman machine does not delegate the cpuset cgroup controller to your user session, which Kubernetes needs"
    )]
    NeedsCgroupDelegation,
    #[error("`podman {command}` failed: {stderr}")]
    Podman { command: String, stderr: String },
}
