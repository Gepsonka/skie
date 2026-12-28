use std::{io, path::PathBuf};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not connect to the Podman socket at {}: {source}", path.display())]
    Connect { path: PathBuf, source: io::Error },
    #[error("SSH connection to {destination} failed: {message}")]
    Ssh {
        destination: String,
        message: String,
    },
    #[error("i/o error talking to Podman: {0}")]
    Io(#[from] io::Error),
    #[error("malformed HTTP response from Podman: {0}")]
    Protocol(String),
    #[error("Podman returned HTTP {status}: {message}")]
    Api { status: u16, message: String },
    #[error("unexpected JSON from Podman: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the `podman` executable was not found")]
    PodmanNotInstalled,
    /// A program failed; `command` is everything that was typed, program included.
    #[error("`{command}` failed: {stderr}")]
    Command { command: String, stderr: String },
    #[error("keychain error: {0}")]
    Keychain(String),
    #[error("{0}")]
    Invalid(String),
}

impl Error {
    /// True when the engine simply isn't reachable (VM stopped, service not running),
    /// as opposed to the engine answering with an error.
    #[must_use]
    pub const fn is_unreachable(&self) -> bool {
        matches!(self, Self::Connect { .. } | Self::Ssh { .. })
    }
}
