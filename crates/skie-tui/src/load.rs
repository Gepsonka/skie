//! What the pages show besides the engine's lists: read when a page asks for it, on a thread of
//! its own.

use std::path::PathBuf;

use skie_extensions::RegistryLogins;
use skie_podman::diagnostics::{Diagnosis, diagnose};
use skie_podman::docker_compat::{self, Compat};
use skie_podman::registry::{Credentials, RegistryEntry, SearchRegistry, SearchResult};
use skie_podman::tools::{Seen, Toolbox};
use skie_podman::{Client, DiskUsage, Limits, repository};

use crate::ops::NOT_CONNECTED;

/// Search results asked for.
const SEARCH_LIMIT: u32 = 40;

/// Something to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Load {
    /// The registries Skie keeps a login for.
    Registries,
    /// Images in a registry.
    Search {
        /// Where to look.
        registry: SearchRegistry,
        /// What for.
        query: String,
    },
    /// The tags an image has in its registry.
    Tags {
        /// The image; a tag in it does not matter.
        reference: String,
    },
    /// What a container may use, to change it.
    Limits {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
    },
    /// What images, containers and volumes take up.
    Disk,
    /// Who answers `docker` commands.
    Docker,
    /// The command line programs Skie uses.
    Tools {
        /// Whether to ask the internet for their newest versions.
        check: bool,
    },
    /// Every step of the way to Podman.
    Diagnosis,
}

/// What was read.
#[derive(Debug, Clone)]
pub enum Loaded {
    /// The registries with a login.
    Registries(Result<Vec<RegistryEntry>, String>),
    /// The images found for a search.
    Search {
        /// What was looked for.
        query: String,
        /// The images, or why the search failed.
        result: Result<Vec<SearchResult>, String>,
    },
    /// The tags of an image.
    Tags {
        /// The image, by its full name.
        repository: String,
        /// Its tags, or why they are not known.
        result: Result<Vec<String>, String>,
    },
    /// What a container may use.
    Limits {
        /// Its id.
        id: String,
        /// Its name.
        name: String,
        /// Its limits, or why they are not known.
        result: Result<Limits, String>,
    },
    /// What takes up space.
    Disk(Result<DiskUsage, String>),
    /// Who answers `docker` commands, and Podman's own socket.
    Docker(Box<Compat>, Option<PathBuf>),
    /// The command line programs Skie uses.
    Tools(Vec<Seen>),
    /// Every step of the way to Podman.
    Diagnosis(Box<Diagnosis>),
}

impl Load {
    /// Read it. `socket` is the one in use, or the one the settings name; `logins` are the ones
    /// extensions provide.
    #[must_use]
    pub fn run(
        self,
        client: Option<&Client>,
        socket: Option<PathBuf>,
        logins: &RegistryLogins,
    ) -> Loaded {
        match self {
            Self::Registries => {
                Loaded::Registries(Credentials::system().list().map_err(|e| e.to_string()))
            }
            Self::Search { registry, query } => Loaded::Search {
                result: search(client, registry, &query, logins),
                query,
            },
            Self::Tags { reference } => Loaded::Tags {
                result: tags(client, &reference, logins),
                repository: repository(&reference),
            },
            Self::Limits { id, name } => Loaded::Limits {
                result: client
                    .ok_or_else(|| NOT_CONNECTED.to_owned())
                    .and_then(|client| client.limits(&id).map_err(|error| error.to_string())),
                id,
                name,
            },
            Self::Disk => Loaded::Disk(
                client
                    .ok_or_else(|| NOT_CONNECTED.to_owned())
                    .and_then(|client| client.disk_usage().map_err(|error| error.to_string())),
            ),
            Self::Docker => Loaded::Docker(
                Box::new(docker_compat::detect()),
                client.map(|client| client.socket().to_path_buf()),
            ),
            Self::Tools { check } => Loaded::Tools(Toolbox::system().look(check)),
            Self::Diagnosis => Loaded::Diagnosis(Box::new(diagnose(socket))),
        }
    }
}

fn tags(
    client: Option<&Client>,
    reference: &str,
    logins: &RegistryLogins,
) -> Result<Vec<String>, String> {
    let client = client.ok_or_else(|| NOT_CONNECTED.to_owned())?;
    let auth = Credentials::system()
        .auth_for_reference(reference)
        .ok()
        .flatten()
        .or_else(|| logins.auth_for_reference(reference));
    client
        .image_tags(reference, auth.as_ref())
        .map_err(|error| error.to_string())
}

fn search(
    client: Option<&Client>,
    registry: SearchRegistry,
    query: &str,
    logins: &RegistryLogins,
) -> Result<Vec<SearchResult>, String> {
    let client = client.ok_or_else(|| NOT_CONNECTED.to_owned())?;
    // Without a login the search still works, only with fewer requests allowed.
    let auth = Credentials::system()
        .auth_for(registry.host())
        .ok()
        .flatten()
        .or_else(|| logins.auth_for(registry.host()));
    client
        .search_images(registry, query, SEARCH_LIMIT, auth.as_ref())
        .map_err(|error| error.to_string())
}
