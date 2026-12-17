//! First-run setup: checks what Skie needs and what it can use (Podman, its engine, Quadlets,
//! Compose, Kubernetes), shown as a checklist with a fix for each item.
//!
//! The checks are plain functions over a [`Probe`] (which programs exist, what commands print,
//! which files are there), so they are unit-tested against a fake system; [`SystemProbe`] is the
//! real one. Running them blocks for a moment (it runs `podman`, `systemctl`, ...): call
//! [`run`] on a background thread.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use skie_kube::kubeconfig::Kubeconfig;

/// What this computer can do and what it has, as the checks see it.
pub trait Probe {
    /// `std::env::consts::OS`.
    fn os(&self) -> &str;
    /// The program's path if it is installed (on `PATH` or a known location).
    fn which(&self, program: &str) -> Option<PathBuf>;
    /// Stdout of a command that exited successfully; `None` if it failed or could not start.
    fn run(&self, program: &str, args: &[&str]) -> Option<String>;
    fn exists(&self, path: &Path) -> bool;
    fn env(&self, key: &str) -> Option<String>;
    fn home(&self) -> Option<PathBuf>;
    /// Names of the contexts in the user's kubeconfig files.
    fn kube_contexts(&self) -> Vec<String>;
    /// File names in a directory (empty if it does not exist).
    fn list_dir(&self, dir: &Path) -> Vec<String>;
}

/// The real computer.
pub struct SystemProbe;

impl Probe for SystemProbe {
    fn os(&self) -> &str {
        std::env::consts::OS
    }

    fn which(&self, program: &str) -> Option<PathBuf> {
        if program == "podman" {
            return skie_podman::machine::find_podman();
        }
        if program == "kubectl" {
            return skie_kube::kubectl::find_kubectl();
        }
        let exe = if cfg!(windows) {
            format!("{program}.exe")
        } else {
            program.to_owned()
        };
        std::env::var_os("PATH").and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(&exe))
                .find(|p| p.is_file())
        })
    }

    fn run(&self, program: &str, args: &[&str]) -> Option<String> {
        let program = self.which(program)?;
        let mut cmd = Command::new(program);
        skie_podman::process::no_console(&mut cmd);
        let out = cmd
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }

    fn home(&self) -> Option<PathBuf> {
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
    }

    fn kube_contexts(&self) -> Vec<String> {
        Kubeconfig::load()
            .0
            .contexts
            .into_iter()
            .map(|c| c.name)
            .collect()
    }

    fn list_dir(&self, dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            },
        )
    }
}

/// How one check came out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Works.
    Ready,
    /// Works partly, or needs a step before it does.
    Attention,
    /// Not there.
    Missing,
}

/// What the "fix" button of a check does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Open podman.io's installation page.
    InstallPodman,
    /// Run a command for the user (no administrator rights needed), then check again.
    Run {
        label: &'static str,
        program: &'static str,
        args: Vec<&'static str>,
    },
    /// Copy an install command for the user to run in a terminal.
    Copy {
        label: &'static str,
        command: String,
    },
    /// Open the Podman Machines page with the "create" form.
    CreateMachine,
    /// Start the named machine.
    StartMachine(String),
    /// Open a page of Skie.
    Open {
        label: &'static str,
        page: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub id: &'static str,
    pub title: &'static str,
    /// Optional items never block "Continue" and say so.
    pub optional: bool,
    pub status: Status,
    /// One or two sentences: what was found, or what is missing and why it matters.
    pub detail: String,
    pub fix: Option<Fix>,
}

/// Quadlets need Podman 4.4 or newer.
const QUADLET_MIN: (u64, u64) = (4, 4);

/// Runs every check, in the order they are shown.
pub fn run(p: &impl Probe) -> Vec<Check> {
    let podman = podman_check(p);
    let installed = podman.status != Status::Missing;
    let version = installed
        .then(|| p.run("podman", &["--version"]))
        .flatten()
        .map(|v| parse_version(&v));
    let mut checks = vec![podman, engine_check(p, installed)];
    checks.push(quadlet_check(p, version));
    checks.push(compose_check(p, installed));
    checks.push(kubernetes_check(p, installed));
    checks
}

/// `podman version 5.7.0` → (5, 7).
pub fn parse_version(text: &str) -> (u64, u64) {
    let v = text
        .split_whitespace()
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or("0");
    let mut parts = v.split(['.', '-']).map(|n| n.parse::<u64>().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

fn install_hint(os: &str) -> &'static str {
    match os {
        "macos" => "brew install podman",
        "windows" => "winget install RedHat.Podman",
        _ => "sudo apt install podman   # or: sudo dnf install podman",
    }
}

fn podman_check(p: &impl Probe) -> Check {
    let check = |status, detail: String, fix| Check {
        id: "podman",
        title: "Podman",
        optional: false,
        status,
        detail,
        fix,
    };
    let Some(path) = p.which("podman") else {
        return check(
            Status::Missing,
            format!(
                "Skie needs the podman command. Install it from podman.io, or with: {}",
                install_hint(p.os())
            ),
            Some(Fix::InstallPodman),
        );
    };
    let Some(out) = p.run("podman", &["--version"]) else {
        return check(
            Status::Attention,
            format!("{} is there but `podman --version` failed.", path.display()),
            Some(Fix::InstallPodman),
        );
    };
    let (major, minor) = parse_version(&out);
    if major < 4 {
        return check(
            Status::Attention,
            format!(
                "Podman {major}.{minor} at {} is old; Skie is built for Podman 4 or newer.",
                path.display()
            ),
            Some(Fix::InstallPodman),
        );
    }
    check(
        Status::Ready,
        format!("Podman {major}.{minor} at {}", path.display()),
        None,
    )
}

/// On Linux Podman runs natively and Skie talks to the user's API socket; elsewhere it needs a
/// Podman machine (a small VM), and the default one has to be running.
fn engine_check(p: &impl Probe, installed: bool) -> Check {
    let linux = p.os() == "linux";
    let check = |status, detail: String, fix| Check {
        id: "engine",
        title: if linux {
            "Podman API socket"
        } else {
            "Default Podman machine"
        },
        optional: false,
        status,
        detail,
        fix,
    };
    if !installed {
        return check(Status::Missing, "Needs Podman first.".into(), None);
    }
    if linux {
        let socket = p
            .env("XDG_RUNTIME_DIR")
            .map(|dir| PathBuf::from(dir).join("podman/podman.sock"));
        let active = p
            .run("systemctl", &["--user", "is-active", "podman.socket"])
            .is_some_and(|s| s.trim() == "active");
        return match (active, socket) {
            (true, Some(sock)) => check(
                Status::Ready,
                format!("podman.socket is active ({})", sock.display()),
                None,
            ),
            (true, None) => check(Status::Ready, "podman.socket is active".into(), None),
            (false, Some(sock)) if p.exists(&sock) => check(
                Status::Ready,
                format!("Listening at {}", sock.display()),
                None,
            ),
            (false, _) => check(
                Status::Missing,
                "Skie talks to Podman through its API socket, a systemd user service that is not running."
                    .into(),
                Some(Fix::Run {
                    label: "Enable podman.socket",
                    program: "systemctl",
                    args: vec!["--user", "enable", "--now", "podman.socket"],
                }),
            ),
        };
    }
    let machines = p
        .run("podman", &["machine", "list", "--format", "json"])
        .map(|json| parse_machines(&json))
        .unwrap_or_default();
    let default = machines
        .iter()
        .find(|m| m.default)
        .or_else(|| machines.first());
    match default {
        None => check(
            Status::Missing,
            "Podman runs containers inside a small virtual machine on this system. Creating one takes a few minutes and downloads its image once."
                .into(),
            Some(Fix::CreateMachine),
        ),
        Some(m) if !m.running => check(
            Status::Attention,
            format!("{} exists but is stopped.", m.name),
            Some(Fix::StartMachine(m.name.clone())),
        ),
        Some(m) => check(Status::Ready, format!("{} is running", m.name), None),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct MachineRow {
    pub name: String,
    pub default: bool,
    pub running: bool,
}

/// The fields of `podman machine list --format json` the check needs.
pub fn parse_machines(json: &str) -> Vec<MachineRow> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(json).unwrap_or_default();
    rows.iter()
        .filter_map(|r| {
            Some(MachineRow {
                name: r.get("Name")?.as_str()?.trim_end_matches('*').to_owned(),
                default: r
                    .get("Default")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                running: r
                    .get("Running")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

/// Quadlets turn `.container`/`.pod`/... files into systemd services. Locally that needs Linux,
/// Podman 4.4+ and the systemd generator; on macOS and Windows Skie manages them inside the
/// Podman machine (which is Linux).
fn quadlet_check(p: &impl Probe, version: Option<(u64, u64)>) -> Check {
    let check = |status, detail: String, fix| Check {
        id: "quadlets",
        title: "Quadlets (containers as systemd services)",
        optional: true,
        status,
        detail,
        fix,
    };
    let Some(version) = version else {
        return check(Status::Missing, "Needs Podman first.".into(), None);
    };
    if version < QUADLET_MIN {
        return check(
            Status::Missing,
            format!(
                "Needs Podman {}.{} or newer (this is {}.{}).",
                QUADLET_MIN.0, QUADLET_MIN.1, version.0, version.1
            ),
            None,
        );
    }
    if p.os() != "linux" {
        return check(
            Status::Ready,
            "Managed inside the Podman machine.".into(),
            Some(Fix::Open {
                label: "Open Quadlets",
                page: "quadlets",
            }),
        );
    }
    let generator = [
        "/usr/lib/systemd/user-generators/podman-user-generator",
        "/usr/libexec/podman/quadlet",
        "/usr/lib/podman/quadlet",
    ]
    .iter()
    .any(|g| p.exists(Path::new(g)));
    if !generator {
        return check(
            Status::Attention,
            "Podman is new enough, but systemd's Quadlet generator was not found, so unit files will not become services."
                .into(),
            None,
        );
    }
    let units = p.home().map_or(0, |home| {
        p.list_dir(&home.join(".config/containers/systemd"))
            .iter()
            .filter(|f| {
                [
                    ".container",
                    ".pod",
                    ".volume",
                    ".network",
                    ".kube",
                    ".image",
                    ".build",
                ]
                .iter()
                .any(|ext| f.ends_with(ext))
            })
            .count()
    });
    check(
        Status::Ready,
        match units {
            0 => "Available. No Quadlets yet.".to_owned(),
            1 => "Available. 1 Quadlet in ~/.config/containers/systemd.".to_owned(),
            n => format!("Available. {n} Quadlets in ~/.config/containers/systemd."),
        },
        Some(Fix::Open {
            label: "Open Quadlets",
            page: "quadlets",
        }),
    )
}

fn compose_check(p: &impl Probe, installed: bool) -> Check {
    let check = |status, detail: String, fix| Check {
        id: "compose",
        title: "Compose",
        optional: true,
        status,
        detail,
        fix,
    };
    if !installed {
        return check(Status::Missing, "Needs Podman first.".into(), None);
    }
    let provider = ["docker-compose", "podman-compose"]
        .into_iter()
        .find(|tool| p.which(tool).is_some());
    if let Some(tool) = provider {
        return check(
            Status::Ready,
            format!("`podman compose` uses {tool} for Up and Down."),
            None,
        );
    }
    check(
            Status::Missing,
            "Skie groups Compose projects either way; starting and stopping them with Up and Down needs docker-compose or podman-compose."
                .into(),
            Some(Fix::Copy {
                label: "Copy install command",
                command: match p.os() {
                    "macos" => "brew install docker-compose".into(),
                    "windows" => "winget install Docker.DockerCompose".into(),
                    _ => "pip install --user podman-compose   # or your distribution's podman-compose package"
                        .into(),
                },
            }),
    )
}

/// Kubernetes is optional: Skie works without it. It looks for kubectl, existing clusters
/// (kubeconfig contexts), local cluster tools, and Skie's own k3s cluster.
fn kubernetes_check(p: &impl Probe, podman: bool) -> Check {
    let check = |status, detail: String, fix| Check {
        id: "kubernetes",
        title: "Kubernetes",
        optional: true,
        status,
        detail,
        fix,
    };
    let tools: Vec<&str> = ["k3s", "kind", "minikube", "k3d", "microk8s"]
        .into_iter()
        .filter(|t| p.which(t).is_some())
        .collect();
    let skie_cluster = podman
        && p.run(
            "podman",
            &["container", "exists", skie_kube::cluster::CONTAINER],
        )
        .is_some();
    let contexts = p.kube_contexts();
    let mut found = Vec::new();
    if skie_cluster {
        found.push("Skie's local k3s cluster".to_owned());
    }
    if !tools.is_empty() {
        found.push(tools.join(", "));
    }
    let found = if found.is_empty() {
        String::new()
    } else {
        format!(" Found: {}.", found.join("; "))
    };
    let open = Some(Fix::Open {
        label: "Open Kubernetes",
        page: "kubernetes",
    });
    if p.which("kubectl").is_none() {
        return check(
            Status::Missing,
            format!("Optional. Skie uses kubectl to talk to clusters.{found}"),
            Some(Fix::Copy {
                label: "Copy install command",
                command: match p.os() {
                    "macos" => "brew install kubectl".into(),
                    "windows" => "winget install Kubernetes.kubectl".into(),
                    _ => "sudo snap install kubectl --classic   # or your distribution's kubectl package"
                        .into(),
                },
            }),
        );
    }
    match contexts.len() {
        0 => check(
            Status::Attention,
            format!(
                "Optional. kubectl is installed but no cluster is configured. Skie can run a single-node k3s cluster inside Podman for you.{found}"
            ),
            open,
        ),
        n => check(
            Status::Ready,
            format!(
                "{n} cluster context{} ({}).{found}",
                if n == 1 { "" } else { "s" },
                contexts.join(", ")
            ),
            open,
        ),
    }
}

/// Whether a fix's command is one Skie may run for the user: only user-level systemd commands
/// (`systemctl --user ...`), never anything that needs administrator rights.
#[must_use]
pub fn is_user_level(program: &str, args: &[&str]) -> bool {
    program == "systemctl" && args.first() == Some(&"--user")
}

/// Runs the command of a [`Fix::Run`]. Blocks: call it on a background thread.
///
/// # Errors
///
/// When the command is not a user-level one (see [`is_user_level`]), cannot be found or started,
/// or exits unsuccessfully; the message includes what it printed on stderr.
pub fn run_user_command(program: &str, args: &[&str]) -> Result<(), String> {
    let shown = format!("{program} {}", args.join(" "));
    if !is_user_level(program, args) {
        return Err(format!(
            "Skie only runs user-level commands, not `{shown}`."
        ));
    }
    let path = SystemProbe
        .which(program)
        .ok_or_else(|| format!("`{program}` was not found."))?;
    let mut cmd = Command::new(path);
    skie_podman::process::no_console(&mut cmd);
    let out = cmd
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not run `{shown}`: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim();
    Err(if stderr.is_empty() {
        format!("`{shown}` failed ({}).", out.status)
    } else {
        format!("`{shown}` failed: {stderr}")
    })
}

/// Whether the required checks pass, so Skie can be used.
pub fn ready(checks: &[Check]) -> bool {
    checks
        .iter()
        .all(|c| c.optional || c.status == Status::Ready)
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    #[derive(Default)]
    struct Fake {
        os: &'static str,
        programs: HashSet<&'static str>,
        output: HashMap<String, String>,
        files: HashSet<PathBuf>,
        env: HashMap<&'static str, String>,
        contexts: Vec<String>,
        dirs: HashMap<PathBuf, Vec<String>>,
    }

    impl Fake {
        fn linux() -> Self {
            Self {
                os: "linux",
                ..Self::default()
            }
        }
        fn with(mut self, program: &'static str) -> Self {
            self.programs.insert(program);
            self
        }
        fn out(mut self, cmd: &str, stdout: &str) -> Self {
            self.output.insert(cmd.to_owned(), stdout.to_owned());
            self
        }
        fn file(mut self, path: &str) -> Self {
            self.files.insert(path.into());
            self
        }
    }

    impl Probe for Fake {
        fn os(&self) -> &str {
            self.os
        }
        fn which(&self, program: &str) -> Option<PathBuf> {
            self.programs
                .contains(program)
                .then(|| PathBuf::from("/usr/bin").join(program))
        }
        fn run(&self, program: &str, args: &[&str]) -> Option<String> {
            if !self.programs.contains(program) {
                return None;
            }
            self.output
                .get(&format!("{program} {}", args.join(" ")))
                .cloned()
        }
        fn exists(&self, path: &Path) -> bool {
            self.files.contains(path)
        }
        fn env(&self, key: &str) -> Option<String> {
            self.env.get(key).cloned()
        }
        fn home(&self) -> Option<PathBuf> {
            Some("/home/me".into())
        }
        fn kube_contexts(&self) -> Vec<String> {
            self.contexts.clone()
        }
        fn list_dir(&self, dir: &Path) -> Vec<String> {
            self.dirs.get(dir).cloned().unwrap_or_default()
        }
    }

    fn by_id<'a>(checks: &'a [Check], id: &str) -> &'a Check {
        checks.iter().find(|c| c.id == id).unwrap()
    }

    fn healthy_linux() -> Fake {
        let mut f = Fake::linux()
            .with("podman")
            .with("systemctl")
            .out("podman --version", "podman version 5.7.0\n")
            .out("systemctl --user is-active podman.socket", "active\n")
            .file("/usr/lib/systemd/user-generators/podman-user-generator");
        f.env.insert("XDG_RUNTIME_DIR", "/run/user/1000".into());
        f
    }

    #[test]
    fn only_user_level_commands_run() {
        assert!(is_user_level(
            "systemctl",
            &["--user", "enable", "--now", "podman.socket"]
        ));
        assert!(!is_user_level(
            "systemctl",
            &["enable", "--now", "podman.socket"]
        ));
        assert!(!is_user_level(
            "sudo",
            &["systemctl", "--user", "start", "x"]
        ));
        assert!(run_user_command("sh", &["-c", "true"]).is_err());
    }

    #[test]
    fn parses_versions() {
        assert_eq!(parse_version("podman version 5.7.0"), (5, 7));
        assert_eq!(parse_version("podman version 4.4.1-dev"), (4, 4));
        assert_eq!(parse_version("garbage"), (0, 0));
    }

    #[test]
    fn nothing_installed_points_at_podman() {
        let checks = run(&Fake::linux());
        let podman = by_id(&checks, "podman");
        assert_eq!(podman.status, Status::Missing);
        assert_eq!(podman.fix, Some(Fix::InstallPodman));
        assert!(podman.detail.contains("apt install podman"));
        assert_eq!(by_id(&checks, "engine").status, Status::Missing);
        assert!(!ready(&checks));
        // Optional items never block.
        assert!(
            checks
                .iter()
                .filter(|c| c.optional)
                .all(|c| c.id != "podman" && c.id != "engine")
        );
    }

    #[test]
    fn healthy_linux_is_ready_and_counts_quadlets() {
        let mut fake = healthy_linux();
        // Joined like the code joins them, so the test also passes on Windows (backslashes).
        fake.dirs.insert(
            PathBuf::from("/home/me").join(".config/containers/systemd"),
            vec!["valheim.container".into(), "notes.txt".into()],
        );
        let socket = PathBuf::from("/run/user/1000").join("podman/podman.sock");
        let checks = run(&fake);
        assert!(ready(&checks), "{checks:#?}");
        let engine = &by_id(&checks, "engine").detail;
        assert!(engine.contains(&socket.display().to_string()), "{engine}");
        let q = by_id(&checks, "quadlets");
        assert_eq!(q.status, Status::Ready);
        assert!(q.detail.contains("1 Quadlet in"));
        // Optional items may be missing while the app is ready.
        assert_eq!(by_id(&checks, "kubernetes").status, Status::Missing);
        assert_eq!(by_id(&checks, "compose").status, Status::Missing);
    }

    #[test]
    fn inactive_socket_offers_to_enable_it() {
        let fake = Fake::linux()
            .with("podman")
            .with("systemctl")
            .out("podman --version", "podman version 5.0.0");
        let engine = by_id(&run(&fake), "engine").clone();
        assert_eq!(engine.status, Status::Missing);
        assert_eq!(
            engine.fix,
            Some(Fix::Run {
                label: "Enable podman.socket",
                program: "systemctl",
                args: vec!["--user", "enable", "--now", "podman.socket"],
            })
        );
    }

    #[test]
    fn machines_on_macos_and_windows() {
        let base = |list: &str| {
            Fake {
                os: "macos",
                ..Fake::default()
            }
            .with("podman")
            .out("podman --version", "podman version 5.3.1")
            .out("podman machine list --format json", list)
        };
        let engine = |f: Fake| by_id(&run(&f), "engine").clone();

        let none = engine(base("[]"));
        assert_eq!(
            (none.status, none.fix),
            (Status::Missing, Some(Fix::CreateMachine))
        );
        let stopped = engine(base(
            r#"[{"Name":"podman-machine-default*","Default":true,"Running":false}]"#,
        ));
        assert_eq!(stopped.status, Status::Attention);
        assert_eq!(
            stopped.fix,
            Some(Fix::StartMachine("podman-machine-default".into()))
        );
        let running = engine(base(
            r#"[{"Name":"dev","Default":false,"Running":false},{"Name":"main","Default":true,"Running":true}]"#,
        ));
        assert_eq!(running.status, Status::Ready);
        assert!(running.detail.contains("main"));
        // Quadlets run inside the machine there.
        assert_eq!(by_id(&run(&base("[]")), "quadlets").status, Status::Ready);
    }

    #[test]
    fn old_podman_has_no_quadlets() {
        let fake = healthy_linux().out("podman --version", "podman version 4.3.1");
        let q = by_id(&run(&fake), "quadlets").clone();
        assert_eq!(q.status, Status::Missing);
        assert!(q.detail.contains("4.4"));
    }

    #[test]
    fn missing_quadlet_generator_needs_attention() {
        let mut fake = healthy_linux();
        fake.files.clear();
        assert_eq!(by_id(&run(&fake), "quadlets").status, Status::Attention);
    }

    #[test]
    fn compose_provider_is_found() {
        let checks = run(&healthy_linux().with("podman-compose"));
        let compose = by_id(&checks, "compose");
        assert_eq!(compose.status, Status::Ready);
        assert!(compose.detail.contains("podman-compose"));
    }

    #[test]
    fn kubernetes_is_optional_and_reports_what_it_finds() {
        let no_kubectl = by_id(&run(&healthy_linux().with("kind")), "kubernetes").clone();
        assert!(no_kubectl.optional);
        assert_eq!(no_kubectl.status, Status::Missing);
        assert!(no_kubectl.detail.contains("kind"));
        assert!(matches!(no_kubectl.fix, Some(Fix::Copy { .. })));

        let empty = by_id(&run(&healthy_linux().with("kubectl")), "kubernetes").clone();
        assert_eq!(empty.status, Status::Attention);
        assert!(empty.detail.contains("k3s"));

        let mut fake = healthy_linux()
            .with("kubectl")
            .out("podman container exists skie-k3s", "");
        fake.contexts = vec!["skie".into(), "prod".into()];
        let ok = by_id(&run(&fake), "kubernetes").clone();
        assert_eq!(ok.status, Status::Ready);
        assert!(ok.detail.contains("2 cluster contexts (skie, prod)"));
        assert!(ok.detail.contains("Skie's local k3s cluster"));
    }
}
