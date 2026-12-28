//! `podman machine` integration (macOS / Windows) and socket discovery.
//!
//! We shell out to the `podman` CLI for VM lifecycle, as Podman Desktop does; everything
//! container-related goes through the REST API instead.

use std::{
    env,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::RwLock,
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Deserializer};

use crate::error::{Error, Result};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Machine {
    pub name: String,
    pub default: bool,
    pub running: bool,
    pub starting: bool,
    #[serde(rename = "VMType")]
    pub vm_type: String,
    #[serde(rename = "CPUs")]
    pub cpus: u32,
    #[serde(deserialize_with = "lenient_u64")]
    pub memory: u64,
    #[serde(deserialize_with = "lenient_u64")]
    pub disk_size: u64,
    #[serde(skip)]
    pub socket: Option<PathBuf>,
    /// Whether containers run as root inside the VM (from `machine inspect`).
    #[serde(skip)]
    pub rootful: bool,
}

/// Podman versions disagree on whether sizes are JSON numbers or numeric strings.
fn lenient_u64<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        Num(u64),
        Str(String),
        Null,
    }
    Ok(match N::deserialize(d)? {
        N::Num(n) => n,
        N::Str(s) => s.parse().unwrap_or(0),
        N::Null => 0,
    })
}

/// User-configured overrides (Settings page), applied to every `podman` invocation.
#[derive(Default)]
struct Overrides {
    podman: Option<PathBuf>,
    proxy_env: Vec<(String, String)>,
}

static OVERRIDES: RwLock<Overrides> = RwLock::new(Overrides {
    podman: None,
    proxy_env: Vec::new(),
});

/// Uses this `podman` binary instead of searching `$PATH`. Ignored while it isn't a file.
pub fn set_podman_path(path: Option<PathBuf>) {
    if let Ok(mut o) = OVERRIDES.write() {
        o.podman = path;
    }
}

/// Environment variables (`HTTP_PROXY`, …) added to every `podman` command.
pub fn set_proxy_env(env: Vec<(String, String)>) {
    if let Ok(mut o) = OVERRIDES.write() {
        o.proxy_env = env;
    }
}

/// What [`set_proxy_env`] was given.
pub(crate) fn proxy_env() -> Vec<(String, String)> {
    OVERRIDES
        .read()
        .map(|o| o.proxy_env.clone())
        .unwrap_or_default()
}

/// Locates the `podman` binary: the configured override if valid, else `$PATH` plus well-known
/// install locations (GUI apps launched from Finder don't inherit the shell PATH).
pub fn find_podman() -> Option<PathBuf> {
    let configured = OVERRIDES.read().ok().and_then(|o| o.podman.clone());
    if let Some(p) = configured.filter(|p| p.is_file()) {
        return Some(p);
    }
    let from_path = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    let mut extras: Vec<PathBuf> = [
        "/opt/podman/bin",
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
    ]
    .map(PathBuf::from)
    .to_vec();
    if cfg!(windows) {
        // The MSI installs per machine; the Podman Desktop / winget installers per user.
        for var in ["ProgramFiles", "LOCALAPPDATA"] {
            if let Some(base) = env::var_os(var).map(PathBuf::from) {
                extras.push(base.join("RedHat").join("Podman"));
                extras.push(base.join("Programs").join("Podman"));
            }
        }
    }
    let exe = if cfg!(windows) {
        "podman.exe"
    } else {
        "podman"
    };
    from_path
        .into_iter()
        .chain(extras)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

/// For commands that only look something up. Podman can hang on a broken machine, and Skie must
/// not wait for it forever.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);

fn podman<S: AsRef<str>>(args: &[S]) -> Result<String> {
    podman_within(args, None)
}

fn podman_within<S: AsRef<str>>(args: &[S], limit: Option<Duration>) -> Result<String> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let bin = find_podman().ok_or(Error::PodmanNotInstalled)?;
    let mut cmd = Command::new(bin);
    crate::process::no_console(&mut cmd);
    cmd.args(&args).envs(proxy_env());
    let out = match limit {
        None => cmd.output()?,
        Some(limit) => output_within(&mut cmd, limit)?.ok_or_else(|| Error::Command {
            command: format!("podman {}", args.join(" ")),
            stderr: format!("it did not finish within {} seconds", limit.as_secs()),
        })?,
    };
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(Error::Command {
            command: format!("podman {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

/// Runs `cmd`, or stops it and returns `None` once `limit` has passed.
pub(crate) fn output_within(cmd: &mut Command, limit: Duration) -> std::io::Result<Option<Output>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Read while it runs: a child that fills a pipe nobody reads would never finish.
    let stdout = child.stdout.take().map(read_all);
    let stderr = child.stderr.take().map(read_all);
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= limit {
            child.kill()?;
            child.wait()?;
            // The readers are left to end by themselves: a process the child started may still
            // hold the pipes open.
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(10));
    };
    let collect = |reader: Option<thread::JoinHandle<Vec<u8>>>| {
        reader.and_then(|r| r.join().ok()).unwrap_or_default()
    };
    Ok(Some(Output {
        status,
        stdout: collect(stdout),
        stderr: collect(stderr),
    }))
}

fn read_all(mut pipe: impl std::io::Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut out = Vec::new();
        // What was read before an error is still worth showing.
        let _ = pipe.read_to_end(&mut out);
        out
    })
}

/// The installed `podman` version, e.g. `5.3.1`.
///
/// # Errors
///
/// Returns an error if the `podman` executable cannot be found or started, or the command exits
/// with a failure status (the error carries its stderr).
pub fn podman_version() -> Result<String> {
    let out = podman_within(&["--version"], Some(LOOKUP_TIMEOUT))?;
    Ok(out.trim().trim_start_matches("podman version ").to_owned())
}

/// Lists machines and resolves each machine's host-side API socket.
///
/// # Errors
///
/// Returns an error if the `podman` executable cannot be found or started, `podman machine list`
/// exits with a failure status (the error carries its stderr), or its JSON output cannot be parsed.
pub fn list_machines() -> Result<Vec<Machine>> {
    let json = podman_within(
        &["machine", "list", "--format", "json"],
        Some(LOOKUP_TIMEOUT),
    )?;
    let mut machines: Vec<Machine> = serde_json::from_str(&json)?;
    for m in &mut machines {
        m.name = m.name.trim_end_matches('*').to_owned();
        if let Some((socket, rootful)) = inspect_machine(&m.name) {
            m.socket = socket;
            m.rootful = rootful;
        }
    }
    Ok(machines)
}

/// Host-side API socket and rootful flag from `podman machine inspect`.
fn inspect_machine(name: &str) -> Option<(Option<PathBuf>, bool)> {
    let json = podman_within(&["machine", "inspect", name], Some(LOOKUP_TIMEOUT)).ok()?;
    parse_inspect(&json)
}

fn parse_inspect(json: &str) -> Option<(Option<PathBuf>, bool)> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    // Windows machines also report a unix socket path, but Rust's std can't open one there and
    // the engine is reached through the named pipe, so prefer the pipe when it is reported.
    let path_at = |pointer: &str| {
        v.pointer(pointer)
            .and_then(|p| p.as_str())
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
    };
    let socket = path_at("/0/ConnectionInfo/PodmanPipe/Path")
        .or_else(|| path_at("/0/ConnectionInfo/PodmanSocket/Path"));
    let rootful = v
        .pointer("/0/Rootful")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Some((socket, rootful))
}

/// Starts a machine.
///
/// # Errors
///
/// Returns an error if the `podman` executable cannot be found or started, or the command exits
/// with a failure status (the error carries its stderr).
pub fn start_machine(name: &str) -> Result<()> {
    podman(&["machine", "start", name]).map(|_| ())
}

/// Stops a machine.
///
/// # Errors
///
/// Returns an error if the `podman` executable cannot be found or started, or the command exits
/// with a failure status (the error carries its stderr).
pub fn stop_machine(name: &str) -> Result<()> {
    podman(&["machine", "stop", name]).map(|_| ())
}

/// The machine Skie connects to: the default one, else the first.
#[must_use]
pub fn default_machine(machines: &[Machine]) -> Option<&Machine> {
    machines
        .iter()
        .find(|m| m.default)
        .or_else(|| machines.first())
}

/// Stops a machine and starts it again.
///
/// # Errors
///
/// Returns an error if the machine does not start. Failing to stop is only part of that error: a
/// machine that is broken enough to need this may well not stop properly.
pub fn restart_machine(name: &str) -> Result<()> {
    let stopped = stop_machine(name);
    start_machine(name).map_err(|start| match stopped {
        Ok(()) => start,
        Err(stop) => Error::Invalid(format!("{start} (and before that, {stop})")),
    })
}

/// Whether this platform runs Podman inside a VM managed by `podman machine`.
/// On Linux Podman is native and no machine is needed.
#[must_use]
pub const fn machines_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

/// Parameters for `podman machine init`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineSpec {
    pub name: String,
    pub cpus: u32,
    /// Memory in MiB.
    pub memory_mib: u64,
    /// Disk size in GiB.
    pub disk_gib: u64,
    pub rootful: bool,
    /// Start the machine as soon as it has been created.
    pub start_now: bool,
    /// What the machine starts from, as [`machine_image`] returns it; `None` for Podman's own.
    pub image: Option<String>,
    /// Send its traffic through a program on the host, which helps with some VPNs. Only WSL
    /// machines have a choice; the others always do.
    pub user_mode_networking: bool,
}

impl Default for MachineSpec {
    fn default() -> Self {
        Self {
            name: "podman-machine-default".into(),
            cpus: 4,
            memory_mib: 4096,
            disk_gib: 100,
            rootful: false,
            start_now: true,
            image: None,
            user_mode_networking: false,
        }
    }
}

/// What to give `podman machine init --image` for what the user typed: the path of a file, a URL,
/// or an image in a registry. `None` if that was nothing.
///
/// # Errors
///
/// Returns a user-facing message if the file does not exist, the URL is of a kind Podman does not
/// know, or the image does not name its registry.
pub fn machine_image(text: &str) -> std::result::Result<Option<String>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    if let Some((scheme, rest)) = text.split_once("://") {
        return if ["http", "https", "docker"].contains(&scheme) && !rest.is_empty() {
            Ok(Some(text.to_owned()))
        } else {
            Err("Image: use a file, an https:// address or an image in a registry".into())
        };
    }
    let path = crate::expand_home(text);
    if path.is_absolute() || text.starts_with('.') {
        return match std::path::absolute(&path) {
            Ok(path) if path.is_file() => Ok(Some(path.display().to_string())),
            _ => Err(format!("Image: there is no file {}", path.display())),
        };
    }
    // Podman asks no default registry here, and a bare name would be looked for as a file.
    match text.split_once('/') {
        Some((registry, name))
            if !name.is_empty()
                && !text.contains(char::is_whitespace)
                && (registry.contains(['.', ':']) || registry == "localhost") =>
        {
            Ok(Some(format!("docker://{text}")))
        }
        _ => Err("Image: name the registry too, such as quay.io/podman/machine-os:5.8".into()),
    }
}

impl MachineSpec {
    /// Checks the spec before shelling out so the user gets a precise message.
    ///
    /// # Errors
    ///
    /// Returns a user-facing message if the name is invalid (see [`validate_name`]), CPUs is 0,
    /// memory is below 512 MiB, or the disk size is 0.
    pub fn validate(&self) -> std::result::Result<(), String> {
        validate_name(&self.name)?;
        if self.cpus == 0 {
            return Err("CPUs must be at least 1".into());
        }
        if self.memory_mib < 512 {
            return Err("Memory must be at least 512 MiB".into());
        }
        if self.disk_gib == 0 {
            return Err("Disk size must be at least 1 GiB".into());
        }
        Ok(())
    }

    /// The argument vector for `podman machine init`.
    pub fn init_args(&self) -> Vec<String> {
        let mut a: Vec<String> = ["machine", "init"].map(String::from).into();
        a.push(format!("--cpus={}", self.cpus));
        a.push(format!("--memory={}", self.memory_mib));
        a.push(format!("--disk-size={}", self.disk_gib));
        if self.rootful {
            a.push("--rootful".into());
        }
        if self.start_now {
            a.push("--now".into());
        }
        if let Some(image) = &self.image {
            a.push(format!("--image={image}"));
        }
        if self.user_mode_networking {
            a.push("--user-mode-networking".into());
        }
        a.push(self.name.clone());
        a
    }
}

/// Resources that can be changed on an existing machine with `podman machine set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineResources {
    pub cpus: u32,
    pub memory_mib: u64,
    pub disk_gib: u64,
    pub rootful: bool,
}

impl MachineResources {
    /// Checks the resources before shelling out so the user gets a precise message.
    ///
    /// # Errors
    ///
    /// Returns a user-facing message if CPUs is 0, memory is below 512 MiB, or the disk size is 0.
    pub fn validate(&self) -> std::result::Result<(), String> {
        MachineSpec {
            cpus: self.cpus,
            memory_mib: self.memory_mib,
            disk_gib: self.disk_gib,
            ..MachineSpec::default()
        }
        .validate()
    }

    /// The argument vector for `podman machine set`.
    #[must_use]
    pub fn set_args(&self, name: &str) -> Vec<String> {
        vec![
            "machine".into(),
            "set".into(),
            format!("--cpus={}", self.cpus),
            format!("--memory={}", self.memory_mib),
            format!("--disk-size={}", self.disk_gib),
            format!("--rootful={}", self.rootful),
            name.to_owned(),
        ]
    }
}

/// Machine names become file names and connection names: letters, digits, `_`, `.` and `-`,
/// starting with an alphanumeric character.
///
/// # Errors
///
/// Returns a user-facing message if the name is empty, starts with something other than a letter or
/// digit, or contains characters other than letters, digits, `_`, `.` and `-`.
pub fn validate_name(name: &str) -> std::result::Result<(), String> {
    let mut chars = name.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if ok {
        Ok(())
    } else {
        Err("Name may only contain letters, digits, `_`, `.` and `-`, and must start with a letter or digit".into())
    }
}

/// Creates a machine. Downloads the VM image on first use, so this can take minutes.
///
/// # Errors
///
/// Returns [`Error::Command`] if the spec fails [`MachineSpec::validate`]; otherwise an error if
/// the `podman` executable cannot be found or started, or `podman machine init` fails (the error
/// carries its stderr).
pub fn create_machine(spec: &MachineSpec) -> Result<()> {
    spec.validate().map_err(|stderr| Error::Command {
        command: "podman machine init".into(),
        stderr,
    })?;
    podman(&spec.init_args()).map(|_| ())
}

/// Deletes a machine (stopping it first if needed) together with its disk.
///
/// # Errors
///
/// Returns an error if the `podman` executable cannot be found or started, or the command exits
/// with a failure status (the error carries its stderr).
pub fn remove_machine(name: &str) -> Result<()> {
    podman(&["machine", "rm", "--force", name]).map(|_| ())
}

/// Changes CPUs / memory / disk / rootful of a stopped machine.
///
/// # Errors
///
/// Returns [`Error::Command`] if `res` fails [`MachineResources::validate`]; otherwise an error if
/// the `podman` executable cannot be found or started, or `podman machine set` fails (the error
/// carries its stderr).
pub fn set_machine_resources(name: &str, res: &MachineResources) -> Result<()> {
    res.validate().map_err(|stderr| Error::Command {
        command: "podman machine set".into(),
        stderr,
    })?;
    podman(&res.set_args(name)).map(|_| ())
}

/// The `podman system connection` that points at a machine: rootful machines use `<name>-root`.
#[must_use]
pub fn connection_name(machine: &str, rootful: bool) -> String {
    if rootful {
        format!("{machine}-root")
    } else {
        machine.to_owned()
    }
}

/// Makes a machine the default target of the `podman` CLI.
///
/// # Errors
///
/// Returns an error if the `podman` executable cannot be found or started, or the command exits
/// with a failure status (the error carries its stderr).
pub fn set_default_connection(name: &str, rootful: bool) -> Result<()> {
    podman(&[
        "system".to_owned(),
        "connection".into(),
        "default".into(),
        connection_name(name, rootful),
    ])
    .map(|_| ())
}

/// Where the Podman API socket should be on this host, best guess first.
/// Native Linux uses the rootless/rootful systemd socket; macOS uses the machine's forwarded socket.
#[must_use]
pub fn socket_candidates(machines: &[Machine]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(host) = env::var("CONTAINER_HOST")
        .ok()
        .filter(|h| h.starts_with("unix://") || h.starts_with("npipe:"))
        .and_then(|h| crate::transport::parse_endpoint(&h))
    {
        out.push(host);
    }
    out.extend(default_machine(machines).and_then(|m| m.socket.clone()));
    // There is no native engine on Windows: only the machine's pipe is a candidate.
    if !cfg!(windows) {
        if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
            out.push(Path::new(&dir).join("podman/podman.sock"));
        }
        out.push(PathBuf::from("/run/podman/podman.sock"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_machine_list_with_stringly_sizes() {
        let json = r#"[{"Name":"podman-machine-default*","Default":true,"Running":false,"Starting":false,
            "VMType":"applehv","CPUs":5,"Memory":"4000000000","DiskSize":50000000000}]"#;
        let ms: Vec<Machine> = serde_json::from_str(json).unwrap();
        assert_eq!(ms[0].cpus, 5);
        assert_eq!(ms[0].memory, 4_000_000_000);
        assert_eq!(ms[0].disk_size, 50_000_000_000);
        assert!(!ms[0].running);
    }

    #[cfg(unix)]
    #[test]
    fn slow_commands_are_stopped() {
        let sh = |script: &str, limit| {
            output_within(Command::new("sh").args(["-c", script]), limit).unwrap()
        };
        let started = Instant::now();
        assert!(sh("sleep 30", Duration::from_millis(100)).is_none());
        assert!(started.elapsed() < Duration::from_secs(10));

        // More output than a pipe holds.
        let script = "head -c 300000 /dev/zero; echo oops >&2; exit 3";
        let out = sh(script, Duration::from_secs(20)).unwrap();
        assert_eq!(out.stdout.len(), 300_000);
        assert_eq!(out.stderr, b"oops\n");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn init_args_full() {
        let spec = MachineSpec {
            name: "skie-test".into(),
            cpus: 2,
            memory_mib: 2048,
            disk_gib: 20,
            rootful: true,
            start_now: true,
            image: Some("docker://quay.io/podman/machine-os:5.8".into()),
            user_mode_networking: true,
        };
        assert_eq!(
            spec.init_args(),
            [
                "machine",
                "init",
                "--cpus=2",
                "--memory=2048",
                "--disk-size=20",
                "--rootful",
                "--now",
                "--image=docker://quay.io/podman/machine-os:5.8",
                "--user-mode-networking",
                "skie-test"
            ]
        );
    }

    #[test]
    fn init_args_minimal() {
        let spec = MachineSpec {
            rootful: false,
            start_now: false,
            ..MachineSpec::default()
        };
        let args = spec.init_args();
        assert!(!args.contains(&"--rootful".to_owned()));
        assert!(!args.contains(&"--now".to_owned()));
        assert!(!args.iter().any(|arg| arg.starts_with("--image")));
        assert!(!args.contains(&"--user-mode-networking".to_owned()));
        assert_eq!(args.last().unwrap(), "podman-machine-default");
    }

    #[test]
    fn a_machine_image_is_a_file_a_url_or_in_a_registry() {
        let image = |text: &str| machine_image(text).unwrap().unwrap();
        assert_eq!(machine_image("  "), Ok(None));
        for url in [
            "https://example.com/os.raw.zst",
            "docker://quay.io/podman/machine-os:5.8",
        ] {
            assert_eq!(image(url), url);
        }
        assert_eq!(
            image(" quay.io/podman/machine-os:5.8 "),
            "docker://quay.io/podman/machine-os:5.8"
        );
        assert_eq!(image("localhost:5000/os"), "docker://localhost:5000/os");

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("os.raw");
        let file = file.to_str().unwrap();
        assert!(machine_image(file).unwrap_err().contains("no file"));
        std::fs::write(file, "").unwrap();
        assert_eq!(image(file), file);
        assert!(machine_image(dir.path().to_str().unwrap()).is_err());

        for wrong in ["machine-os", "podman/machine-os", "ftp://a/b", "https://"] {
            assert!(machine_image(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn set_args_pass_explicit_rootful_value() {
        let res = MachineResources {
            cpus: 3,
            memory_mib: 3000,
            disk_gib: 60,
            rootful: false,
        };
        assert_eq!(
            res.set_args("m"),
            [
                "machine",
                "set",
                "--cpus=3",
                "--memory=3000",
                "--disk-size=60",
                "--rootful=false",
                "m"
            ]
        );
    }

    #[test]
    fn validation() {
        assert!(MachineSpec::default().validate().is_ok());
        let bad = |f: fn(&mut MachineSpec)| {
            let mut s = MachineSpec::default();
            f(&mut s);
            s.validate().is_err()
        };
        assert!(bad(|s| s.name = String::new()));
        assert!(bad(|s| s.name = "has space".into()));
        assert!(bad(|s| s.name = "-lead".into()));
        assert!(bad(|s| s.cpus = 0));
        assert!(bad(|s| s.memory_mib = 100));
        assert!(bad(|s| s.disk_gib = 0));
        assert!(validate_name("skie-test_1.a").is_ok());
    }

    #[test]
    fn connection_names() {
        assert_eq!(connection_name("m", false), "m");
        assert_eq!(connection_name("m", true), "m-root");
    }

    #[test]
    fn parses_inspect() {
        let json = r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"/tmp/a.sock"}},"Rootful":true}]"#;
        let (socket, rootful) = parse_inspect(json).unwrap();
        assert_eq!(socket, Some(PathBuf::from("/tmp/a.sock")));
        assert!(rootful);
        assert_eq!(parse_inspect("[{}]").unwrap(), (None, false));
        // A machine that reports a named pipe (Windows) is reached through it.
        let json = r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"C:\\a.sock"},"PodmanPipe":{"Path":"\\\\.\\pipe\\m"}}}]"#;
        let (socket, _) = parse_inspect(json).unwrap();
        assert_eq!(socket, Some(PathBuf::from(r"\\.\pipe\m")));
        assert!(parse_inspect("nope").is_none());
    }

    /// Real-podman lifecycle check on a throwaway machine. Run explicitly with
    /// `cargo test -p skie-podman -- --ignored machine_lifecycle`. Never starts the machine
    /// (only one can run at a time) and never touches other machines.
    #[test]
    #[ignore = "needs a Podman machine; run explicitly"]
    fn machine_lifecycle() {
        const NAME: &str = "skie-test";
        let find = || {
            list_machines()
                .unwrap()
                .into_iter()
                .find(|m| m.name == NAME)
        };
        assert!(find().is_none(), "{NAME} already exists; remove it first");
        let default_before = list_machines()
            .unwrap()
            .into_iter()
            .find(|m| m.default)
            .map(|m| (m.name, m.rootful));

        let spec = MachineSpec {
            name: NAME.into(),
            cpus: 1,
            memory_mib: 1024,
            disk_gib: 10,
            rootful: false,
            start_now: false,
            ..MachineSpec::default()
        };
        let result = (|| -> Result<()> {
            create_machine(&spec)?;
            let m = find().expect("machine listed after create");
            assert_eq!(m.cpus, 1);
            assert!(!m.running);
            set_machine_resources(
                NAME,
                &MachineResources {
                    cpus: 2,
                    memory_mib: 2048,
                    disk_gib: 12,
                    rootful: true,
                },
            )?;
            let m = find().unwrap();
            assert_eq!((m.cpus, m.memory, m.rootful), (2, 2048 * 1024 * 1024, true));
            Ok(())
        })();
        // Always clean up, then restore the previous default connection if creation changed it.
        let removed = remove_machine(NAME);
        if let Some((name, rootful)) = default_before {
            set_default_connection(&name, rootful).unwrap();
        }
        result.unwrap();
        removed.unwrap();
        assert!(find().is_none());
    }
}
