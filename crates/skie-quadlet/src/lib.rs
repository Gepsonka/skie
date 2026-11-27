//! Quadlet management for Skie.
//!
//! [Quadlets](https://docs.podman.io/en/latest/markdown/podman-systemd.unit.5.html) are small
//! `.container` / `.pod` / `.volume` / `.network` / `.kube` / `.image` / `.build` files in
//! `~/.config/containers/systemd` that Podman's systemd generator turns into services.
//!
//! * [`model`] describes quadlets, their kinds, starter templates and a light linter (pure).
//! * [`manager`] lists, reads, saves, removes and runs them through a [`Shell`].
//! * [`shell`] is that seam: [`Backend::Local`] runs `sh` on this machine (Linux), while
//!   [`Backend::Machine`] runs the same script inside a Podman machine with `podman machine ssh`
//!   (macOS and Windows, where the Podman client is remote and has no `quadlet` command).

pub mod manager;
pub mod model;
pub mod shell;

pub use manager::Quadlets;
pub use model::{Kind, Problem, Quadlet};
pub use shell::{Backend, Shell, SystemShell};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("could not run {what}: {source}")]
    Spawn {
        what: String,
        source: std::io::Error,
    },
    #[error("`podman` was not found")]
    PodmanNotFound,
    #[error("{0}")]
    Failed(String),
    #[error("unexpected output from podman quadlet: {0}")]
    Json(#[from] serde_json::Error),
}
