//! A fake `podman` executable for tests.
//!
//! The Machines page and the engine's poll run the real `podman` CLI (`podman machine list`,
//! `podman machine start`, ...). Tests point Skie at this stand-in instead, so they never touch a
//! developer's real machines and do not depend on what is installed.
//!
//! It is one shared script per test process (the executable path is a process-wide setting): it
//! appends every invocation to a log, prints the contents of `machines.json` for
//! `machine list`, and succeeds silently for everything else. Tests that need machines write
//! `machines.json` first and look for their own names in the log.

use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
};

const INSPECT_JSON: &str =
    r#"[{"ConnectionInfo":{"PodmanSocket":{"Path":"/tmp/skie-fake.sock"}},"Rootful":false}]"#;

fn dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("skie-fake-podman-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the fake podman directory");
        std::fs::write(dir.join("machines.json"), "[]").expect("write machines.json");
        std::fs::write(dir.join("calls.log"), "").expect("write calls.log");
        std::fs::write(dir.join("inspect.json"), INSPECT_JSON).expect("write inspect.json");
        write_script(&dir);
        dir
    })
}

#[cfg(windows)]
fn write_script(dir: &Path) {
    let script = [
        "@echo off",
        "setlocal EnableDelayedExpansion",
        // Appends from processes running at once can collide: cmd then fails the redirection
        // ("being used by another process") and the call would go unlogged. A failed redirection
        // fires `||`, so retry until the line is in.
        "set tries=0",
        ":log",
        r#"(echo %* >> "%~dp0calls.log") 2>nul || (set /a tries+=1 & if not !tries! geq 200 goto log)"#,
        r#"if "%1"=="--version" (echo podman version 5.0.0& exit /b 0)"#,
        r#"if "%1"=="machine" if "%2"=="list" (type "%~dp0machines.json"& exit /b 0)"#,
        r#"if "%1"=="machine" if "%2"=="inspect" (type "%~dp0inspect.json"& exit /b 0)"#,
        "exit /b 0",
        "",
    ]
    .join("\r\n");
    std::fs::write(dir.join("podman.cmd"), script).expect("write the fake podman script");
}

#[cfg(unix)]
fn write_script(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    let script = r#"#!/bin/sh
here="$(dirname "$0")"
echo "$*" >> "$here/calls.log"
case "$1" in
  --version) echo "podman version 5.0.0" ;;
  machine)
    case "$2" in
      list) cat "$here/machines.json" ;;
      inspect) cat "$here/inspect.json" ;;
    esac
    ;;
esac
exit 0
"#;
    let path = dir.join("podman");
    std::fs::write(&path, script).expect("write the fake podman script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
        .expect("make the fake podman executable");
}

/// The fake executable, creating it on first use.
pub fn executable() -> PathBuf {
    let name = if cfg!(windows) {
        "podman.cmd"
    } else {
        "podman"
    };
    dir().join(name)
}

/// Held by a test for as long as it scripts machines: `machines.json` is one file shared by every
/// test in the process, so tests that change it must not overlap.
pub fn exclusive() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Sets what `podman machine list --format json` prints.
pub fn set_machines(json: &str) {
    std::fs::write(dir().join("machines.json"), json).expect("write machines.json");
}

/// Every invocation so far (arguments joined by spaces), oldest first. The log is shared by all
/// tests in the process, so look for your own machine names.
pub fn calls() -> Vec<String> {
    std::fs::read_to_string(dir().join("calls.log"))
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_owned())
        .collect()
}

/// Whether some call starts with `prefix` and mentions `needle`.
pub fn saw(prefix: &str, needle: &str) -> bool {
    calls()
        .iter()
        .any(|c| c.starts_with(prefix) && c.contains(needle))
}

/// Waits until some call starts with `prefix` and mentions `needle`; on a timeout, the message
/// lists the last calls the fake saw.
pub fn wait_for_call(cx: &mut gpui::TestAppContext, prefix: &str, needle: &str) {
    super::wait_until_explained(
        cx,
        &format!("podman {prefix} … {needle}"),
        |_| saw(prefix, needle),
        || {
            let calls = calls();
            let recent = calls
                .get(calls.len().saturating_sub(15)..)
                .unwrap_or_default();
            format!("last calls to the fake podman:\n  {}", recent.join("\n  "))
        },
    );
}
