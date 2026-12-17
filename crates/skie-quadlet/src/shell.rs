//! Where quadlet commands run.

use std::{
    io::Write as _,
    process::{Command, Stdio},
};

use crate::{Error, Result};

/// What a script printed and whether it succeeded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// stdout on success, else the most useful error text.
    ///
    /// # Errors
    ///
    /// [`Error::Failed`] with stderr (or stdout, if stderr is blank) when the script failed.
    pub fn into_result(self) -> Result<String> {
        if self.ok {
            Ok(self.stdout)
        } else {
            let msg = if self.stderr.trim().is_empty() {
                self.stdout
            } else {
                self.stderr
            };
            Err(Error::Failed(msg.trim().to_owned()))
        }
    }
}

/// Runs a POSIX shell script, optionally feeding it `stdin`.
pub trait Shell: Send + Sync {
    /// Runs `script`. A script that runs but exits non-zero is still `Ok`, with `ok: false`.
    ///
    /// # Errors
    ///
    /// Fails if the shell cannot be started ([`Error::Spawn`], or [`Error::PodmanNotFound`] for a machine).
    fn sh(&self, script: &str, stdin: Option<&str>) -> Result<Output>;
}

/// Where the quadlets live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// This computer's own systemd (Linux).
    Local,
    /// Inside the named Podman machine, over `podman machine ssh`.
    Machine(String),
}

impl Backend {
    /// The backend for the platform: a running machine where Podman is remote, else local.
    #[must_use]
    pub fn detect(running_machine: Option<&str>) -> Option<Self> {
        match running_machine {
            Some(name) => Some(Self::Machine(name.to_owned())),
            None if cfg!(target_os = "linux") => Some(Self::Local),
            None => None,
        }
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Local => "this computer".into(),
            Self::Machine(n) => format!("machine {n}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SystemShell {
    pub backend: Backend,
}

impl SystemShell {
    #[must_use]
    pub const fn new(backend: Backend) -> Self {
        Self { backend }
    }
}

impl Shell for SystemShell {
    fn sh(&self, script: &str, stdin: Option<&str>) -> Result<Output> {
        let mut cmd = match &self.backend {
            Backend::Local => {
                let mut c = Command::new("sh");
                c.args(["-c", script]);
                c
            }
            Backend::Machine(name) => {
                let podman = skie_podman::machine::find_podman().ok_or(Error::PodmanNotFound)?;
                let mut c = Command::new(podman);
                skie_podman::process::no_console(&mut c);
                // ssh joins its arguments and hands them to the VM's login shell, so the whole
                // script travels as one argument.
                c.args(["machine", "ssh", name, "--", script]);
                // On Windows, `podman machine ssh` makes OpenSSH write its known-hosts file to a
                // literal `NUL` file in the working directory, so run it somewhere disposable.
                #[cfg(windows)]
                c.current_dir(std::env::temp_dir());
                c
            }
        };
        cmd.stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let what = cmd.get_program().to_string_lossy().into_owned();
        let mut child = cmd
            .spawn()
            .map_err(|source| Error::Spawn { what, source })?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            pipe.write_all(input.as_bytes()).ok();
        }
        let out = child.wait_with_output().map_err(|source| Error::Spawn {
            what: "the shell".into(),
            source,
        })?;
        Ok(Output {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// Single-quotes `s` for a POSIX shell.
#[must_use]
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_the_shell() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        let out = SystemShell::new(Backend::Local)
            .sh(&format!("printf %s {}", quote("it's $HOME `x`")), None)
            .unwrap();
        assert_eq!(out.stdout, "it's $HOME `x`");
    }

    #[test]
    fn local_shell_feeds_stdin_and_reports_failure() {
        let sh = SystemShell::new(Backend::Local);
        assert_eq!(sh.sh("cat", Some("hello")).unwrap().stdout, "hello");
        let bad = sh.sh("echo oops >&2; exit 3", None).unwrap();
        assert!(!bad.ok);
        assert_eq!(bad.into_result().unwrap_err().to_string(), "oops");
    }

    #[test]
    fn backend_detection() {
        assert_eq!(
            Backend::detect(Some("m")),
            Some(Backend::Machine("m".into()))
        );
        assert_eq!(Backend::detect(None).is_some(), cfg!(target_os = "linux"));
    }
}
