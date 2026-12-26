//! Compose projects: detection from container labels, and lifecycle operations.
//!
//! Compose has no daemon-side object; a "project" is just the set of containers that carry the
//! same project label. Grouping is therefore pure label logic ([`group_projects`]). Start, stop and
//! remove go through the REST API; `up` and `down` need the compose file, so they shell out to
//! `podman compose` (which delegates to docker-compose / podman-compose) when one is installed.

use std::{
    collections::BTreeSet,
    env,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    client::Client,
    error::{Error, Result},
    machine,
    models::Container,
};

/// Labels set by `docker compose` (and also by podman-compose, for compatibility).
pub const LABEL_PROJECT: &str = "com.docker.compose.project";
pub const LABEL_SERVICE: &str = "com.docker.compose.service";
pub const LABEL_WORKING_DIR: &str = "com.docker.compose.project.working_dir";
pub const LABEL_CONFIG_FILES: &str = "com.docker.compose.project.config_files";
/// Labels set only by podman-compose.
pub const LABEL_PODMAN_PROJECT: &str = "io.podman.compose.project";
pub const LABEL_PODMAN_SERVICE: &str = "io.podman.compose.service";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectStatus {
    Running,
    /// Some containers are running, some are not.
    Partial,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeProject {
    pub name: String,
    pub working_dir: Option<String>,
    pub config_files: Vec<String>,
    /// Sorted by service name, then container name.
    pub containers: Vec<Container>,
}

impl ComposeProject {
    #[must_use]
    pub fn running(&self) -> usize {
        self.containers.iter().filter(|c| c.is_running()).count()
    }

    #[must_use]
    pub fn status(&self) -> ProjectStatus {
        match (self.running(), self.containers.len()) {
            (0, _) => ProjectStatus::Stopped,
            (r, n) if r == n => ProjectStatus::Running,
            _ => ProjectStatus::Partial,
        }
    }

    pub fn services(&self) -> Vec<String> {
        self.containers
            .iter()
            .map(service_of)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// `up` needs the compose file(s) the project was created from.
    #[must_use]
    pub const fn can_up(&self) -> bool {
        !self.config_files.is_empty() || self.working_dir.is_some()
    }
}

/// The project a container belongs to, if any.
pub fn project_of(c: &Container) -> Option<&str> {
    [LABEL_PROJECT, LABEL_PODMAN_PROJECT]
        .iter()
        .find_map(|k| c.labels.get(*k))
        .map(String::as_str)
        .filter(|p| !p.is_empty())
}

/// The compose service a container implements (falls back to its name).
#[must_use]
pub fn service_of(c: &Container) -> String {
    [LABEL_SERVICE, LABEL_PODMAN_SERVICE]
        .iter()
        .find_map(|k| c.labels.get(*k))
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| c.name().to_owned())
}

/// Groups containers into compose projects, sorted by project name. Containers without a
/// project label are ignored.
#[allow(
    clippy::indexing_slicing,
    reason = "the index comes from the position of the matching project just above"
)]
pub fn group_projects(containers: &[Container]) -> Vec<ComposeProject> {
    let mut projects: Vec<ComposeProject> = Vec::new();
    for c in containers {
        let Some(name) = project_of(c) else { continue };
        let idx = projects
            .iter()
            .position(|p| p.name == name)
            .unwrap_or_else(|| {
                projects.push(ComposeProject {
                    name: name.to_owned(),
                    working_dir: None,
                    config_files: Vec::new(),
                    containers: Vec::new(),
                });
                projects.len() - 1
            });
        let p = &mut projects[idx];
        if p.working_dir.is_none() {
            p.working_dir = c
                .labels
                .get(LABEL_WORKING_DIR)
                .filter(|d| !d.is_empty())
                .cloned();
        }
        if p.config_files.is_empty()
            && let Some(files) = c.labels.get(LABEL_CONFIG_FILES)
        {
            p.config_files = files
                .split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .map(str::to_owned)
                .collect();
        }
        p.containers.push(c.clone());
    }
    for p in &mut projects {
        p.containers
            .sort_by_cached_key(|c| (service_of(c), c.name().to_owned()));
    }
    projects.sort_by(|a, b| a.name.cmp(&b.name));
    projects
}

// ---------------------------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeAction {
    Up,
    Down,
}

impl ComposeAction {
    const fn args(self) -> &'static [&'static str] {
        match self {
            Self::Up => &["up", "-d"],
            Self::Down => &["down"],
        }
    }
}

/// How compose is invoked on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeCli {
    program: PathBuf,
    /// `["compose"]` for `podman compose`, empty when calling a provider directly.
    prefix: Vec<String>,
    /// A provider invoked directly needs `DOCKER_HOST` pointed at Podman's socket.
    direct: bool,
}

impl ComposeCli {
    #[must_use]
    pub fn describe(&self) -> String {
        let name = self
            .program
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if self.prefix.is_empty() {
            name
        } else {
            format!("{name} {}", self.prefix.join(" "))
        }
    }
}

const PROVIDERS: [&str; 2] = ["docker-compose", "podman-compose"];

/// Finds a way to run compose: `podman compose` when a provider is installed (it wires up the
/// socket itself), else a provider directly.
#[must_use]
pub fn detect_cli() -> Option<ComposeCli> {
    let provider = PROVIDERS.iter().find_map(|name| find_executable(name))?;
    Some(machine::find_podman().map_or_else(
        || ComposeCli {
            program: provider,
            prefix: Vec::new(),
            direct: true,
        },
        |podman| ComposeCli {
            program: podman,
            prefix: vec!["compose".into()],
            direct: false,
        },
    ))
}

/// Arguments after the program/prefix: `-p <name> -f <file>... up -d`.
#[must_use]
pub fn compose_args(project: &ComposeProject, action: ComposeAction) -> Vec<String> {
    let mut args = vec!["-p".to_owned(), project.name.clone()];
    for f in &project.config_files {
        args.push("-f".into());
        args.push(f.clone());
    }
    args.extend(action.args().iter().map(|s| (*s).to_owned()));
    args
}

/// Runs `up` or `down` for a project. Blocks until the command finishes (`up` may pull images).
///
/// # Errors
///
/// Returns an error if the compose program cannot be started, or [`Error::Command`] with its
/// cleaned-up stderr if it exits with a failure status.
pub fn run_compose(
    cli: &ComposeCli,
    socket: &Path,
    project: &ComposeProject,
    action: ComposeAction,
) -> Result<()> {
    let mut cmd = Command::new(&cli.program);
    crate::process::no_console(&mut cmd);
    cmd.args(&cli.prefix).args(compose_args(project, action));
    if let Some(dir) = project
        .working_dir
        .as_deref()
        .filter(|d| Path::new(d).is_dir())
    {
        cmd.current_dir(dir);
    }
    cmd.env("PATH", augmented_path());
    if cli.direct {
        cmd.env("DOCKER_HOST", crate::transport::host_url(socket));
    }
    let out = cmd.output()?;
    if out.status.success() {
        return Ok(());
    }
    Err(Error::Command {
        command: format!(
            "{} {}",
            cli.describe(),
            compose_args(project, action).join(" ")
        ),
        stderr: clean_stderr(&String::from_utf8_lossy(&out.stderr)),
    })
}

/// Drops `podman compose`'s "Executing external compose provider" banner and blank lines.
fn clean_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(">>>>"))
        .collect::<Vec<_>>()
        .join("\n")
}

const EXTRA_DIRS: [&str; 4] = [
    "/opt/podman/bin",
    "/opt/homebrew/bin",
    "/usr/local/bin",
    "/usr/bin",
];

/// `$PATH` plus the usual install directories, since GUI launches get a minimal `$PATH`.
fn augmented_path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in EXTRA_DIRS {
        let extra = PathBuf::from(extra);
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    env::join_paths(dirs).unwrap_or_default()
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    env::split_paths(&augmented_path())
        .map(|dir| dir.join(&file))
        .find(|p| p.is_file())
}

impl Client {
    /// Starts every container of the project that is not running, and resumes paused ones.
    ///
    /// # Errors
    ///
    /// Returns the first error from starting a stopped container; containers before it stay
    /// started.
    pub fn start_project(&self, project: &ComposeProject) -> Result<()> {
        for c in project.containers.iter().filter(|c| !c.is_running()) {
            self.start_container(&c.id)?;
        }
        Ok(())
    }

    /// Stops every running or paused container of the project.
    ///
    /// # Errors
    ///
    /// Returns the first error from stopping a running container; containers before it stay
    /// stopped.
    pub fn stop_project(&self, project: &ComposeProject) -> Result<()> {
        let up = |c: &&Container| c.is_running() || c.is_paused();
        for c in project.containers.iter().filter(up) {
            self.stop_container(&c.id)?;
        }
        Ok(())
    }

    /// Restarts running containers of the project and starts stopped ones.
    ///
    /// # Errors
    ///
    /// Returns the first error from restarting or starting a container; the containers before it
    /// have already been handled.
    pub fn restart_project(&self, project: &ComposeProject) -> Result<()> {
        for c in &project.containers {
            if c.is_running() {
                self.restart_container(&c.id)?;
            } else {
                self.start_container(&c.id)?;
            }
        }
        Ok(())
    }

    /// Force-removes every container of the project (networks and volumes are left alone;
    /// use `down` for a full teardown).
    ///
    /// # Errors
    ///
    /// Returns the first error from removing a container; the containers before it are already
    /// gone.
    pub fn remove_project(&self, project: &ComposeProject) -> Result<()> {
        for c in &project.containers {
            self.remove_container(&c.id, true)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn container(name: &str, state: &str, labels: &[(&str, &str)]) -> Container {
        Container {
            id: format!("{name}-id"),
            names: vec![name.into()],
            state: state.into(),
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect::<HashMap<_, _>>(),
            ..Default::default()
        }
    }

    #[test]
    fn groups_by_project_label_and_ignores_the_rest() {
        let cs = vec![
            container(
                "shop-web-1",
                "running",
                &[(LABEL_PROJECT, "shop"), (LABEL_SERVICE, "web")],
            ),
            container(
                "shop-db-1",
                "exited",
                &[(LABEL_PROJECT, "shop"), (LABEL_SERVICE, "db")],
            ),
            container(
                "blog-app-1",
                "running",
                &[(LABEL_PROJECT, "blog"), (LABEL_SERVICE, "app")],
            ),
            container("standalone", "running", &[]),
            container("empty-label", "running", &[(LABEL_PROJECT, "")]),
        ];
        let projects = group_projects(&cs);
        assert_eq!(
            projects.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["blog", "shop"]
        );
        let shop = &projects[1];
        // Sorted by service: db before web.
        assert_eq!(
            shop.containers
                .iter()
                .map(Container::name)
                .collect::<Vec<_>>(),
            ["shop-db-1", "shop-web-1"]
        );
        assert_eq!(shop.services(), ["db", "web"]);
        assert_eq!(shop.running(), 1);
        assert_eq!(shop.status(), ProjectStatus::Partial);
        assert_eq!(projects[0].status(), ProjectStatus::Running);
    }

    #[test]
    fn understands_podman_compose_labels() {
        let cs = vec![container(
            "pc_web_1",
            "exited",
            &[(LABEL_PODMAN_PROJECT, "pc"), (LABEL_PODMAN_SERVICE, "web")],
        )];
        let projects = group_projects(&cs);
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "pc");
        assert_eq!(projects[0].services(), ["web"]);
        assert_eq!(projects[0].status(), ProjectStatus::Stopped);
    }

    #[test]
    fn docker_label_wins_when_both_are_present() {
        let c = container(
            "x",
            "running",
            &[
                (LABEL_PROJECT, "docker-name"),
                (LABEL_PODMAN_PROJECT, "podman-name"),
            ],
        );
        assert_eq!(project_of(&c), Some("docker-name"));
    }

    #[test]
    fn reads_working_dir_and_config_files() {
        let cs = vec![
            container("a", "running", &[(LABEL_PROJECT, "p")]),
            container(
                "b",
                "running",
                &[
                    (LABEL_PROJECT, "p"),
                    (LABEL_WORKING_DIR, "/srv/p"),
                    (
                        LABEL_CONFIG_FILES,
                        "/srv/p/compose.yaml, /srv/p/override.yaml",
                    ),
                ],
            ),
        ];
        let p = &group_projects(&cs)[0];
        assert_eq!(p.working_dir.as_deref(), Some("/srv/p"));
        assert_eq!(
            p.config_files,
            ["/srv/p/compose.yaml", "/srv/p/override.yaml"]
        );
        assert!(p.can_up());
        assert!(!group_projects(&[container("a", "running", &[(LABEL_PROJECT, "q")])])[0].can_up());
    }

    #[test]
    fn builds_compose_arguments() {
        let p = ComposeProject {
            name: "shop".into(),
            working_dir: Some("/srv/shop".into()),
            config_files: vec!["/srv/shop/compose.yaml".into(), "/srv/shop/dev.yaml".into()],
            containers: vec![],
        };
        assert_eq!(
            compose_args(&p, ComposeAction::Up),
            [
                "-p",
                "shop",
                "-f",
                "/srv/shop/compose.yaml",
                "-f",
                "/srv/shop/dev.yaml",
                "up",
                "-d"
            ]
        );
        assert_eq!(
            compose_args(&p, ComposeAction::Down)
                .last()
                .map(String::as_str),
            Some("down")
        );
    }

    #[test]
    fn strips_the_provider_banner_from_errors() {
        let raw = ">>>> Executing external compose provider \"/x/docker-compose\". Please see podman-compose(1) for how to disable this message. <<<<\n\nno configuration file provided: not found\n";
        assert_eq!(
            clean_stderr(raw),
            "no configuration file provided: not found"
        );
    }
}
