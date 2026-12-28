//! Podman engine access for Skie: a libpod REST client and `podman machine` helpers.

mod archive;
mod askpass;
mod body_stream;
mod build;
mod client;
pub mod compose;
mod connections;
mod container_tools;
pub mod diagnostics;
mod disk;
pub mod docker_compat;
mod error;
pub mod events;
mod files;
mod http;
mod image_info;
pub mod input;
mod kube_yaml;
mod limits;
mod live;
pub mod machine;
mod manifests;
pub mod models;
mod networks;
mod pods;
pub mod process;
mod progress;
pub mod proxy;
mod prune;
pub mod registry;
mod remote;
mod run_spec;
mod secrets;
mod ssh;
pub mod stats;
mod stream;
mod tags;
#[cfg(test)]
mod testutil;
pub mod tools;
mod transfer;
pub mod transport;
mod tunnel;
mod volumes;

/// The user's home directory: `$HOME`, else `%USERPROFILE%` (Windows does not set `HOME`).
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
        .map(std::path::PathBuf::from)
}

/// `~/x` as a path in the home directory; anything else as it is.
#[must_use]
pub fn expand_home(text: &str) -> std::path::PathBuf {
    let rest = match text.strip_prefix('~') {
        Some("") => Some(""),
        Some(rest) => rest.strip_prefix(['/', std::path::MAIN_SEPARATOR]),
        None => None,
    };
    match (rest, home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => std::path::PathBuf::from(text),
    }
}

pub use askpass::run_helper as run_askpass;
pub use build::{BuildLine, BuildOutcome, BuildSpec, IgnoreRules, parse_build_line};
pub use client::{Client, qualify_image_ref};
pub use connections::{Connection, Connections, HealthCheck};
pub use container_tools::Processes;
pub use disk::DiskUsage;
pub use error::{Error, Result};
pub use files::Copied;
pub use image_info::HistoryEntry;
pub use limits::Limits;
pub use live::{ExecSpec, ExecState, LogOptions, TtyConn};
pub use manifests::PlatformImage;
pub use networks::{NetworkSpec, PrunedNetwork, is_cidr};
pub use pods::{KubePlayReport, PodSpec};
pub use progress::{Layer, LayerState, TransferProgress};
pub use prune::{Prune, Pruned};
pub use remote::{Remote, RemoteEngines, ssh_secrets};
pub use run_spec::{Mount, NetworkMode, RestartPolicy, RunSpec, SecretUse, Security};
pub use secrets::{MAX_SECRET_SIZE, Secret};
pub use ssh::{Programs, SshAuth, SshConnection, SshProblem};
pub use stream::{CancelHandle, Demuxer, LogStream};
pub use tags::repository;
pub use transfer::{Credentials, PushOptions, split_image_name};
pub use tunnel::Login;
pub use volumes::{PrunedVolume, VolumeSpec};
