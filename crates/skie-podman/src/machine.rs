//! `podman machine` integration (macOS / Windows) and socket discovery.
//!
//! We shell out to the `podman` CLI for VM lifecycle, as Podman Desktop does; everything
//! container-related goes through the REST API instead.

use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
    sync::RwLock,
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
    let extras = [
        "/opt/podman/bin",
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
    ]
    .map(PathBuf::from);
    from_path
        .into_iter()
        .chain(extras)
        .map(|dir| dir.join("podman"))
        .find(|p| p.is_file())
}

fn podman(args: &[&str]) -> Result<String> {
    let bin = find_podman().ok_or(Error::PodmanNotInstalled)?;
    let proxy_env = OVERRIDES
        .read()
        .map(|o| o.proxy_env.clone())
        .unwrap_or_default();
    let out = Command::new(bin).args(args).envs(proxy_env).output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(Error::Command {
            command: args.join(" "),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
        })
    }
}

pub fn podman_version() -> Result<String> {
    let out = podman(&["--version"])?;
    Ok(out.trim().trim_start_matches("podman version ").to_owned())
}

/// Lists machines and resolves each machine's host-side API socket.
pub fn list_machines() -> Result<Vec<Machine>> {
    let mut machines: Vec<Machine> =
        serde_json::from_str(&podman(&["machine", "list", "--format", "json"])?)?;
    for m in &mut machines {
        m.name = m.name.trim_end_matches('*').to_owned();
        m.socket = machine_socket(&m.name);
    }
    Ok(machines)
}

fn machine_socket(name: &str) -> Option<PathBuf> {
    let json = podman(&["machine", "inspect", name]).ok()?;
    let v: serde_json::Value = serde_json::from_str(&json).ok()?;
    v.pointer("/0/ConnectionInfo/PodmanSocket/Path")
        .and_then(|p| p.as_str())
        .map(PathBuf::from)
}

pub fn start_machine(name: &str) -> Result<()> {
    podman(&["machine", "start", name]).map(|_| ())
}

pub fn stop_machine(name: &str) -> Result<()> {
    podman(&["machine", "stop", name]).map(|_| ())
}

/// Where the Podman API socket should be on this host, best guess first.
/// Native Linux uses the rootless/rootful systemd socket; macOS uses the machine's forwarded socket.
pub fn socket_candidates(machines: &[Machine]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(host) = env::var("CONTAINER_HOST")
        .ok()
        .and_then(|h| h.strip_prefix("unix://").map(PathBuf::from))
    {
        out.push(host);
    }
    let default = machines
        .iter()
        .find(|m| m.default)
        .or_else(|| machines.first());
    out.extend(default.and_then(|m| m.socket.clone()));
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
        out.push(Path::new(&dir).join("podman/podman.sock"));
    }
    out.push(PathBuf::from("/run/podman/podman.sock"));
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
}
