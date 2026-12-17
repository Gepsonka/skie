//! Docker compatibility: is the `docker` CLI talking to Podman, to a real Docker engine, or to
//! nothing?
//!
//! Podman serves a Docker-compatible API; tools that speak to `/var/run/docker.sock` (or
//! `$DOCKER_HOST`) work against Podman when that socket is Podman's. On macOS that is what
//! `podman-mac-helper` sets up, on Linux the `podman-docker` package or `podman.socket`.
//!
//! Detection probes candidate sockets with `GET /version` and classifies the answer. It is
//! read-only: we never touch sockets, symlinks or environment variables — toggling needs root
//! (macOS) or shell configuration, so we show guidance instead ([`guidance`]).
//!
//! [`DockerEngine`] describes a *real* Docker daemon found on the machine, so the engine
//! abstraction can later target it.

use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use crate::http;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// What `docker` uses when neither `$DOCKER_HOST` nor a context says otherwise.
pub const DEFAULT_SOCKET: &str = if cfg!(windows) {
    r"\\.\pipe\docker_engine"
} else {
    "/var/run/docker.sock"
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    Podman,
    Docker,
    Unknown,
}

/// What a socket's `GET /version` said about the daemon behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineInfo {
    pub kind: EngineKind,
    pub version: String,
    pub api_version: String,
}

/// A parsed `$DOCKER_HOST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerHost {
    Unix(PathBuf),
    /// `tcp://`, `ssh://`, `npipe://`… — configured, but not something we probe.
    Remote(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketProbe {
    pub path: PathBuf,
    /// Human label such as "Default Docker socket" or "Colima".
    pub label: &'static str,
    pub exists: bool,
    /// Where a symlink at `path` points (e.g. `podman-mac-helper`'s link).
    pub link_target: Option<PathBuf>,
    pub engine: Option<EngineInfo>,
}

impl SocketProbe {
    fn kind(&self) -> Option<EngineKind> {
        self.engine.as_ref().map(|e| e.kind)
    }
}

/// A real Docker daemon that answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerEngine {
    pub socket: PathBuf,
    pub label: &'static str,
    pub version: String,
    pub api_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::enum_variant_names,
    reason = "`MacOs` is the platform's own name"
)]
pub enum Os {
    MacOs,
    Linux,
    Other,
}

impl Os {
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// The environment detection depends on, injectable for tests.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub docker_host: Option<String>,
    pub home: Option<PathBuf>,
    pub xdg_runtime_dir: Option<PathBuf>,
}

impl Env {
    pub fn from_process() -> Self {
        Self {
            docker_host: env::var("DOCKER_HOST").ok().filter(|v| !v.is_empty()),
            home: crate::home_dir(),
            xdg_runtime_dir: env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        }
    }
}

/// Where the `docker` CLI ends up connecting, as far as it can be told from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The Docker socket is served by Podman: `docker` commands run against Podman.
    PodmanCompat { socket: PathBuf },
    /// A real Docker daemon owns the socket.
    Docker { socket: PathBuf },
    /// `$DOCKER_HOST` points at a remote engine (not probed).
    Remote { host: String },
    /// The socket exists (or is a dangling link) but nothing answers there.
    Stale { socket: PathBuf },
    /// Something answers, but it isn't clearly Docker or Podman.
    Other { socket: PathBuf },
    /// No Docker socket at all: compatibility is off.
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compat {
    pub docker_host: Option<DockerHost>,
    /// Probes of every candidate socket, `$DOCKER_HOST` / default socket first.
    pub sockets: Vec<SocketProbe>,
}

impl Compat {
    /// The socket the `docker` CLI would use.
    #[must_use]
    pub fn effective_socket(&self) -> PathBuf {
        match &self.docker_host {
            Some(DockerHost::Unix(p)) => p.clone(),
            _ => PathBuf::from(DEFAULT_SOCKET),
        }
    }

    #[must_use]
    pub fn status(&self) -> Status {
        if let Some(DockerHost::Remote(host)) = &self.docker_host {
            return Status::Remote { host: host.clone() };
        }
        let socket = self.effective_socket();
        let probe = self.sockets.iter().find(|p| p.path == socket);
        match probe {
            Some(p) => match p.kind() {
                Some(EngineKind::Podman) => Status::PodmanCompat { socket },
                Some(EngineKind::Docker) => Status::Docker { socket },
                Some(EngineKind::Unknown) => Status::Other { socket },
                None if p.exists || p.link_target.is_some() => Status::Stale { socket },
                None => Status::Disabled,
            },
            None => Status::Disabled,
        }
    }

    /// Real Docker daemons found on any candidate socket (de-duplicated by resolved path).
    #[must_use]
    pub fn docker_engines(&self) -> Vec<DockerEngine> {
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut out = Vec::new();
        for p in &self.sockets {
            let Some(info) = p.engine.as_ref().filter(|e| e.kind == EngineKind::Docker) else {
                continue;
            };
            let resolved = fs::canonicalize(&p.path).unwrap_or_else(|_| p.path.clone());
            if seen.contains(&resolved) {
                continue;
            }
            seen.push(resolved);
            out.push(DockerEngine {
                socket: p.path.clone(),
                label: p.label,
                version: info.version.clone(),
                api_version: info.api_version.clone(),
            });
        }
        out
    }
}

/// Probes the real machine.
pub fn detect() -> Compat {
    detect_with(&Env::from_process(), probe_socket)
}

/// Detection with injectable environment and prober (the prober answers for one socket path).
pub fn detect_with(env: &Env, probe: impl Fn(&Path, &'static str) -> SocketProbe) -> Compat {
    let docker_host = env.docker_host.as_deref().and_then(parse_docker_host);
    let sockets = candidate_sockets(env)
        .into_iter()
        .map(|(path, label)| probe(&path, label))
        .collect();
    Compat {
        docker_host,
        sockets,
    }
}

#[must_use]
pub fn parse_docker_host(raw: &str) -> Option<DockerHost> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("npipe:") {
        return Some(match crate::transport::parse_endpoint(raw) {
            Some(path) => DockerHost::Unix(path),
            None => DockerHost::Remote(raw.to_owned()),
        });
    }
    match raw.strip_prefix("unix://") {
        Some(path) if path.starts_with('/') => Some(DockerHost::Unix(PathBuf::from(path))),
        Some(_) => Some(DockerHost::Remote(raw.to_owned())),
        None => Some(DockerHost::Remote(raw.to_owned())),
    }
}

/// Sockets worth probing, in priority order. The first entries are the ones the `docker` CLI
/// itself would use; the rest are the usual homes of other Docker-compatible engines.
pub fn candidate_sockets(env: &Env) -> Vec<(PathBuf, &'static str)> {
    let mut out: Vec<(PathBuf, &'static str)> = Vec::new();
    let mut push = |p: PathBuf, label: &'static str| {
        if !out.iter().any(|(existing, _)| *existing == p) {
            out.push((p, label));
        }
    };
    if let Some(DockerHost::Unix(p)) = env.docker_host.as_deref().and_then(parse_docker_host) {
        push(p, "$DOCKER_HOST");
    }
    push(PathBuf::from(DEFAULT_SOCKET), "Default Docker socket");
    if let Some(home) = &env.home {
        push(home.join(".docker/run/docker.sock"), "Docker Desktop");
        push(home.join(".colima/default/docker.sock"), "Colima");
        push(home.join(".rd/docker.sock"), "Rancher Desktop");
        push(home.join(".orbstack/run/docker.sock"), "OrbStack");
    }
    if let Some(xdg) = &env.xdg_runtime_dir {
        push(xdg.join("docker.sock"), "Docker (rootless)");
    }
    out
}

/// Probes one socket: file-system facts plus a `GET /version` classification.
#[must_use]
pub fn probe_socket(path: &Path, label: &'static str) -> SocketProbe {
    // Named pipes are not links, and `read_link` would open (and so consume) a pipe instance.
    let link_target = if crate::transport::is_pipe_path(path) {
        None
    } else {
        fs::read_link(path).ok()
    };
    let exists = crate::transport::endpoint_exists(path);
    let engine = if exists {
        http::request(path, "GET", "/version", None, PROBE_TIMEOUT)
            .ok()
            .filter(|r| (200..300).contains(&r.status))
            .map(|r| classify_version(&String::from_utf8_lossy(&r.body)))
    } else {
        None
    };
    SocketProbe {
        path: path.to_path_buf(),
        label,
        exists,
        link_target,
        engine,
    }
}

/// Classifies a `/version` response body. Podman reports a `Podman Engine` component (and a
/// `Libpod` API-version field); Docker/Moby report an `Engine` component.
#[must_use]
pub fn classify_version(json: &str) -> EngineInfo {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let components: Vec<&str> = v
        .get("Components")
        .and_then(|c| c.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|c| c.get("Name").and_then(|n| n.as_str()))
                .collect()
        })
        .unwrap_or_default();
    let platform = v
        .pointer("/Platform/Name")
        .and_then(|n| n.as_str())
        .unwrap_or_default();
    let lower = |s: &str| s.to_ascii_lowercase();
    let is_podman = components.iter().any(|c| lower(c).contains("podman"))
        || lower(platform).contains("podman")
        || v.get("Components")
            .and_then(|c| c.as_array())
            .is_some_and(|a| {
                a.iter().any(|c| {
                    c.pointer("/Details/APIVersion").is_some()
                        && c.pointer("/Details/MinAPIVersion").is_some()
                        && lower(c.get("Name").and_then(|n| n.as_str()).unwrap_or_default())
                            .contains("podman")
                })
            });
    let is_docker = components.iter().any(|c| {
        let c = lower(c);
        c == "engine" || c.contains("docker")
    }) || lower(platform).contains("docker");
    let kind = if is_podman {
        EngineKind::Podman
    } else if is_docker {
        EngineKind::Docker
    } else {
        EngineKind::Unknown
    };
    let text = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    EngineInfo {
        kind,
        version: text("Version"),
        api_version: text("ApiVersion"),
    }
}

/// One block of how-to text: a heading, an explanation and shell commands to copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guidance {
    pub title: String,
    pub detail: String,
    pub commands: Vec<String>,
}

/// What the user should do to make `docker` talk to Podman (or understand why it doesn't).
/// `podman_socket` is the Podman API socket Skie is connected to, when known.
#[must_use]
pub fn guidance(status: &Status, os: Os, podman_socket: Option<&Path>) -> Vec<Guidance> {
    let g = |title: &str, detail: &str, commands: &[&str]| Guidance {
        title: title.to_owned(),
        detail: detail.to_owned(),
        commands: commands.iter().map(|c| (*c).to_owned()).collect(),
    };
    let export = podman_socket.map(|p| format!("export DOCKER_HOST=unix://{}", p.display()));
    let per_shell = |detail: &str| Guidance {
        title: "Or point docker at Podman for this shell".into(),
        detail: detail.to_owned(),
        commands: export.iter().cloned().collect(),
    };
    let mut out = Vec::new();
    match status {
        Status::PodmanCompat { .. } => {
            out.push(g(
                "Docker compatibility is on",
                "The docker CLI and Docker-API tools (Testcontainers, IDEs…) are served by Podman.",
                &[],
            ));
        }
        Status::Docker { .. } => {
            out.push(g(
                "A real Docker engine owns the Docker socket",
                "Skie leaves it alone. To use Podman from docker-API tools, point them at \
                 Podman's socket instead of replacing Docker's.",
                &[],
            ));
            if podman_socket.is_some() {
                out.push(per_shell(
                    "Affects only that shell, so Docker keeps working elsewhere.",
                ));
            }
        }
        Status::Remote { .. } => {
            out.push(g(
                "$DOCKER_HOST points at a remote engine",
                "Unset DOCKER_HOST to use the local Docker socket again.",
                &["unset DOCKER_HOST"],
            ));
        }
        Status::Stale { .. } | Status::Other { .. } | Status::Disabled => {
            match os {
                Os::MacOs => {
                    out.push(g(
                        "Enable Docker compatibility (macOS)",
                        "podman-mac-helper links /var/run/docker.sock to the Podman machine's API \
                         socket. It needs administrator rights, so run it in a terminal, then \
                         restart the machine.",
                        &[
                            "sudo podman-mac-helper install",
                            "podman machine stop && podman machine start",
                        ],
                    ));
                }
                Os::Linux => {
                    out.push(g(
                        "Enable Docker compatibility (Linux)",
                        "Enable Podman's API socket and install the podman-docker package, which \
                         links /var/run/docker.sock to it.",
                        &[
                            "systemctl --user enable --now podman.socket",
                            "sudo dnf install podman-docker   # or: sudo apt install podman-docker",
                        ],
                    ));
                }
                Os::Other => {
                    out.push(g(
                        "Enable Docker compatibility",
                        "Point docker-API tools at Podman's API socket with DOCKER_HOST.",
                        &[],
                    ));
                }
            }
            if matches!(status, Status::Stale { .. }) {
                out.push(g(
                    "The Docker socket is stale",
                    "/var/run/docker.sock exists but nothing answers. Start the Podman machine \
                     (or the engine that owns the socket), or reinstall the helper.",
                    &[],
                ));
            }
            if podman_socket.is_some() {
                out.push(per_shell(
                    "No admin rights needed; add it to your shell profile to keep it.",
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PODMAN_VERSION: &str = r#"{"Platform":{"Name":"linux/arm64/fedora-42"},"Components":[
        {"Name":"Podman Engine","Version":"5.6.0","Details":{"APIVersion":"5.6.0","MinAPIVersion":"4.0.0"}}],
        "Version":"5.6.0","ApiVersion":"1.41","MinAPIVersion":"1.24"}"#;
    const DOCKER_VERSION: &str = r#"{"Platform":{"Name":"Docker Desktop 4.40.0 (187762)"},"Components":[
        {"Name":"Engine","Version":"28.0.4","Details":{"ApiVersion":"1.48"}}],
        "Version":"28.0.4","ApiVersion":"1.48","MinAPIVersion":"1.24"}"#;

    #[test]
    fn classifies_podman_and_docker() {
        let p = classify_version(PODMAN_VERSION);
        assert_eq!(p.kind, EngineKind::Podman);
        assert_eq!(p.version, "5.6.0");
        assert_eq!(p.api_version, "1.41");
        let d = classify_version(DOCKER_VERSION);
        assert_eq!(d.kind, EngineKind::Docker);
        assert_eq!(d.version, "28.0.4");
        assert_eq!(classify_version("{}").kind, EngineKind::Unknown);
        assert_eq!(classify_version("<html>").kind, EngineKind::Unknown);
        // Minimal Moby response without a platform name.
        let moby = classify_version(r#"{"Components":[{"Name":"Engine"}],"Version":"24.0.1"}"#);
        assert_eq!(moby.kind, EngineKind::Docker);
    }

    #[test]
    fn parses_docker_host() {
        assert_eq!(
            parse_docker_host("unix:///run/user/1000/podman/podman.sock"),
            Some(DockerHost::Unix("/run/user/1000/podman/podman.sock".into()))
        );
        assert_eq!(
            parse_docker_host("tcp://10.0.0.5:2375"),
            Some(DockerHost::Remote("tcp://10.0.0.5:2375".into()))
        );
        assert_eq!(
            parse_docker_host("ssh://me@box"),
            Some(DockerHost::Remote("ssh://me@box".into()))
        );
        assert_eq!(parse_docker_host("  "), None);
        assert!(matches!(
            parse_docker_host("unix://relative.sock"),
            Some(DockerHost::Remote(_))
        ));
    }

    fn env(docker_host: Option<&str>) -> Env {
        Env {
            docker_host: docker_host.map(str::to_owned),
            home: Some("/Users/me".into()),
            xdg_runtime_dir: Some("/run/user/1000".into()),
        }
    }

    #[test]
    fn candidates_are_ordered_and_deduplicated() {
        let c = candidate_sockets(&env(Some("unix:///tmp/custom.sock")));
        let paths: Vec<_> = c.iter().map(|(p, _)| p.to_str().unwrap()).collect();
        assert_eq!(paths[0], "/tmp/custom.sock");
        assert_eq!(paths[1], DEFAULT_SOCKET);
        // Compared as paths: `join` uses the platform separator, so a string match would not hold.
        let has = |p: &str| c.iter().any(|(found, _)| found == Path::new(p));
        assert!(has("/Users/me/.colima/default/docker.sock"));
        assert!(has("/run/user/1000/docker.sock"));

        let default_host = if cfg!(windows) {
            "npipe:////./pipe/docker_engine"
        } else {
            "unix:///var/run/docker.sock"
        };
        let again = candidate_sockets(&env(Some(default_host)));
        assert_eq!(
            again
                .iter()
                .filter(|(p, _)| p == Path::new(DEFAULT_SOCKET))
                .count(),
            1
        );
        assert_eq!(candidate_sockets(&Env::default()).len(), 1);
    }

    /// A prober backed by a table instead of the file system.
    fn fake(
        answers: Vec<(&'static str, Option<EngineInfo>, bool)>,
    ) -> impl Fn(&Path, &'static str) -> SocketProbe {
        move |path, label| {
            let hit = answers.iter().find(|(p, _, _)| Path::new(p) == path);
            SocketProbe {
                path: path.to_path_buf(),
                label,
                exists: hit.is_some_and(|(_, _, exists)| *exists),
                link_target: None,
                engine: hit.and_then(|(_, e, _)| e.clone()),
            }
        }
    }

    fn info(kind: EngineKind) -> Option<EngineInfo> {
        Some(EngineInfo {
            kind,
            version: "1".into(),
            api_version: "1.41".into(),
        })
    }

    #[test]
    fn status_podman_compat_via_default_socket() {
        let c = detect_with(
            &env(None),
            fake(vec![(DEFAULT_SOCKET, info(EngineKind::Podman), true)]),
        );
        assert_eq!(
            c.status(),
            Status::PodmanCompat {
                socket: DEFAULT_SOCKET.into()
            }
        );
        assert!(c.docker_engines().is_empty());
    }

    #[test]
    fn status_real_docker_and_engine_list() {
        let c = detect_with(
            &env(None),
            fake(vec![
                (DEFAULT_SOCKET, info(EngineKind::Docker), true),
                (
                    "/Users/me/.colima/default/docker.sock",
                    info(EngineKind::Docker),
                    true,
                ),
            ]),
        );
        assert_eq!(
            c.status(),
            Status::Docker {
                socket: DEFAULT_SOCKET.into()
            }
        );
        let engines = c.docker_engines();
        assert_eq!(engines.len(), 2);
        assert_eq!(engines[0].label, "Default Docker socket");
        assert_eq!(engines[1].label, "Colima");
    }

    #[test]
    fn docker_host_overrides_the_default_socket() {
        let c = detect_with(
            &env(Some("unix:///run/user/1000/podman/podman.sock")),
            fake(vec![
                (
                    "/run/user/1000/podman/podman.sock",
                    info(EngineKind::Podman),
                    true,
                ),
                (DEFAULT_SOCKET, info(EngineKind::Docker), true),
            ]),
        );
        assert_eq!(
            c.status(),
            Status::PodmanCompat {
                socket: "/run/user/1000/podman/podman.sock".into()
            }
        );
        // A real Docker is still discoverable for the engine abstraction.
        assert_eq!(c.docker_engines().len(), 1);
    }

    #[test]
    fn status_remote_stale_other_disabled() {
        let remote = detect_with(&env(Some("tcp://box:2375")), fake(vec![]));
        assert_eq!(
            remote.status(),
            Status::Remote {
                host: "tcp://box:2375".into()
            }
        );

        let stale = detect_with(&env(None), fake(vec![(DEFAULT_SOCKET, None, true)]));
        assert_eq!(
            stale.status(),
            Status::Stale {
                socket: DEFAULT_SOCKET.into()
            }
        );

        let other = detect_with(
            &env(None),
            fake(vec![(DEFAULT_SOCKET, info(EngineKind::Unknown), true)]),
        );
        assert_eq!(
            other.status(),
            Status::Other {
                socket: DEFAULT_SOCKET.into()
            }
        );

        let off = detect_with(&env(None), fake(vec![]));
        assert_eq!(off.status(), Status::Disabled);
    }

    #[test]
    fn dangling_link_counts_as_stale() {
        let c = detect_with(&env(None), |path, label| SocketProbe {
            path: path.to_path_buf(),
            label,
            exists: false,
            link_target: Some("/gone/podman-machine-default-api.sock".into()),
            engine: None,
        });
        assert!(matches!(c.status(), Status::Stale { .. }));
    }

    #[test]
    fn guidance_per_platform() {
        let podman = Path::new("/tmp/podman/podman-machine-default-api.sock");
        let mac = guidance(&Status::Disabled, Os::MacOs, Some(podman));
        assert!(
            mac[0]
                .commands
                .iter()
                .any(|c| c == "sudo podman-mac-helper install")
        );
        assert!(mac.iter().any(|g| {
            g.commands.iter().any(|c| {
                c == "export DOCKER_HOST=unix:///tmp/podman/podman-machine-default-api.sock"
            })
        }));

        let linux = guidance(&Status::Disabled, Os::Linux, None);
        assert!(linux[0].commands[0].contains("podman.socket"));
        // Without a known Podman socket there is nothing to export.
        assert_eq!(linux.len(), 1);

        let docker = guidance(
            &Status::Docker {
                socket: DEFAULT_SOCKET.into(),
            },
            Os::MacOs,
            Some(podman),
        );
        assert!(docker[0].title.contains("real Docker"));
        assert!(
            docker
                .iter()
                .all(|g| !g.commands.iter().any(|c| c.contains("sudo")))
        );

        let on = guidance(
            &Status::PodmanCompat {
                socket: DEFAULT_SOCKET.into(),
            },
            Os::MacOs,
            None,
        );
        assert_eq!(on.len(), 1);
        assert!(on[0].commands.is_empty());

        let stale = guidance(
            &Status::Stale {
                socket: DEFAULT_SOCKET.into(),
            },
            Os::MacOs,
            None,
        );
        assert!(stale.iter().any(|g| g.title.contains("stale")));
    }

    #[test]
    fn probes_a_real_unix_socket() {
        use std::io::{Read as _, Write as _};
        let path = crate::transport::test_endpoint("compat");
        let _ = fs::remove_file(&path);
        let listener = crate::transport::Listener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 1024];
            let n = conn.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            let body = PODMAN_VERSION;
            write!(
                conn,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            req
        });
        let probe = probe_socket(&path, "test");
        assert!(probe.exists);
        assert_eq!(probe.kind(), Some(EngineKind::Podman));
        assert!(server.join().unwrap().starts_with("GET /version HTTP/1.1"));
        fs::remove_file(&path).ok();

        let gone = probe_socket(&path, "test");
        assert!(!gone.exists);
        assert_eq!(gone.engine, None);
    }
}
