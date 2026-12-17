//! Quadlet operations, expressed as shell scripts run through a [`Shell`].

use crate::{
    Error, Result,
    model::{self, Quadlet, extract_unit, generator_errors, validate_name},
    shell::{Shell, SystemShell, quote},
};

/// Where user quadlets live (the same on the host and inside a machine).
const DIR: &str = "${XDG_CONFIG_HOME:-$HOME/.config}/containers/systemd";

/// Finds Podman's quadlet generator on the usual distro layouts.
const GENERATOR: &str = "for g in /usr/lib/systemd/system-generators/podman-system-generator \
/usr/libexec/podman/quadlet /usr/lib/podman/quadlet; do [ -x \"$g\" ] && break; done";

pub struct Quadlets<S = SystemShell> {
    shell: S,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnitAction {
    Start,
    Stop,
    Restart,
}

impl UnitAction {
    const fn verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

impl<S: Shell> Quadlets<S> {
    pub const fn new(shell: S) -> Self {
        Self { shell }
    }

    fn file(name: &str) -> Result<String> {
        validate_name(name)?;
        Ok(format!("\"{DIR}\"/{}", quote(name)))
    }

    fn unit(unit: &str) -> Result<String> {
        let ok = !unit.is_empty()
            && unit
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '@' | ':'));
        if ok {
            Ok(quote(unit))
        } else {
            Err(Error::Invalid(format!("“{unit}” is not a valid unit name")))
        }
    }

    /// Every installed quadlet with its current state.
    ///
    /// # Errors
    ///
    /// Fails if the shell cannot be started, `podman quadlet list` fails, or its JSON cannot be
    /// parsed.
    pub fn list(&self) -> Result<Vec<Quadlet>> {
        let out = self
            .shell
            .sh("podman quadlet list --format json", None)?
            .into_result()?;
        model::parse_list(&out)
    }

    /// The quadlet file's text.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad file name; otherwise fails if the shell cannot be started or
    /// the file cannot be read (e.g. it does not exist).
    pub fn read(&self, name: &str) -> Result<String> {
        self.shell
            .sh(&format!("cat {}", Self::file(name)?), None)?
            .into_result()
    }

    /// Writes (creating or replacing) a quadlet and reloads systemd so it takes effect.
    /// With `create_only`, refuses to overwrite an existing file.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad file name; otherwise fails if the shell cannot be started, the
    /// file exists and `create_only` is set, or writing it or reloading systemd fails.
    pub fn save(&self, name: &str, content: &str, create_only: bool) -> Result<()> {
        let file = Self::file(name)?;
        let guard = if create_only {
            format!(
                "[ ! -e {file} ] || {{ echo {} >&2; exit 1; }}; ",
                quote(&format!("{name} already exists"))
            )
        } else {
            String::new()
        };
        let mut text = content.replace("\r\n", "\n");
        if !text.ends_with('\n') {
            text.push('\n');
        }
        self.shell
            .sh(
                &format!(
                    "{guard}mkdir -p \"{DIR}\" && cat > {file} && systemctl --user daemon-reload"
                ),
                Some(&text),
            )?
            .into_result()
            .map(drop)
    }

    /// Stops the quadlet's unit (best effort), deletes the file and reloads systemd.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad file or unit name; otherwise fails if the shell cannot be
    /// started, or deleting the file or reloading systemd fails.
    pub fn remove(&self, name: &str, unit: &str) -> Result<()> {
        let file = Self::file(name)?;
        let unit = Self::unit(unit)?;
        self.shell
            .sh(
                &format!(
                    "systemctl --user stop {unit} 2>/dev/null; rm -f {file} && systemctl --user daemon-reload"
                ),
                None,
            )?
            .into_result()
            .map(drop)
    }

    /// Starts, stops or restarts the unit.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad unit name; otherwise fails if the shell cannot be started or
    /// `systemctl` exits non-zero (e.g. the unit failed to start).
    pub fn act(&self, unit: &str, action: UnitAction) -> Result<()> {
        self.shell
            .sh(
                &format!("systemctl --user {} {}", action.verb(), Self::unit(unit)?),
                None,
            )?
            .into_result()
            .map(drop)
    }

    /// `systemctl status`, which exits non-zero for inactive units; the text is what matters.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad unit name, or if the shell cannot be started.
    pub fn status(&self, unit: &str) -> Result<String> {
        let out = self.shell.sh(
            &format!(
                "systemctl --user status {} --no-pager --full 2>&1; true",
                Self::unit(unit)?
            ),
            None,
        )?;
        Ok(out.stdout)
    }

    /// The last `lines` lines of the unit's journal.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad unit name, or if the shell cannot be started.
    pub fn logs(&self, unit: &str, lines: u32) -> Result<String> {
        let out = self.shell.sh(
            &format!(
                "journalctl --user -u {} -n {lines} --no-pager 2>&1; true",
                Self::unit(unit)?
            ),
            None,
        )?;
        Ok(out.stdout)
    }

    fn dry_run(&self) -> Result<String> {
        let out = self.shell.sh(
            &format!("{GENERATOR}; \"$g\" --user --dryrun 2>&1; true"),
            None,
        )?;
        Ok(out.stdout)
    }

    /// The systemd unit Podman generates from the quadlet (what actually runs).
    ///
    /// # Errors
    ///
    /// Fails if the shell cannot be started, or [`Error::Failed`] with the generator's complaint
    /// when it produced no such unit.
    pub fn generated_unit(&self, unit: &str) -> Result<String> {
        let out = self.dry_run()?;
        extract_unit(&out, unit).ok_or_else(|| {
            Error::Failed(
                generator_errors(&out, unit.split('.').next().unwrap_or(unit))
                    .first()
                    .cloned()
                    .unwrap_or_else(|| format!("Podman generated no unit named {unit}")),
            )
        })
    }

    /// Problems Podman's own generator reports for `name`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for a bad file name, or if the shell cannot be started.
    pub fn diagnostics(&self, name: &str) -> Result<Vec<String>> {
        validate_name(name)?;
        Ok(generator_errors(&self.dry_run()?, name))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::shell::Output;

    /// Records scripts and answers with canned output.
    struct Fake {
        calls: Mutex<Vec<(String, Option<String>)>>,
        reply: Mutex<Output>,
    }

    impl Fake {
        fn new(stdout: &str) -> Self {
            Self {
                calls: Mutex::default(),
                reply: Mutex::new(Output {
                    ok: true,
                    stdout: stdout.into(),
                    stderr: String::new(),
                }),
            }
        }
        fn failing(stderr: &str) -> Self {
            let f = Self::new("");
            *f.reply.lock().unwrap() = Output {
                ok: false,
                stdout: String::new(),
                stderr: stderr.into(),
            };
            f
        }
        fn last(&self) -> (String, Option<String>) {
            self.calls.lock().unwrap().last().cloned().unwrap()
        }
    }

    impl Shell for &Fake {
        fn sh(&self, script: &str, stdin: Option<&str>) -> Result<Output> {
            self.calls
                .lock()
                .unwrap()
                .push((script.to_owned(), stdin.map(str::to_owned)));
            Ok(self.reply.lock().unwrap().clone())
        }
    }

    #[test]
    fn list_runs_podman_quadlet_and_parses() {
        let fake = Fake::new(
            r#"[{"Name":"a.container","UnitName":"a.service","Status":"active/running"}]"#,
        );
        let q = Quadlets::new(&fake).list().unwrap();
        assert_eq!(fake.last().0, "podman quadlet list --format json");
        assert_eq!(q[0].unit_name, "a.service");
        assert!(q[0].is_active());
    }

    #[test]
    fn save_writes_through_stdin_then_reloads() {
        let fake = Fake::new("");
        Quadlets::new(&fake)
            .save("web.container", "[Container]\r\nImage=x", false)
            .unwrap();
        let (script, stdin) = fake.last();
        assert!(script.starts_with("mkdir -p"));
        assert!(script.contains(
            "cat > \"${XDG_CONFIG_HOME:-$HOME/.config}/containers/systemd\"/'web.container'"
        ));
        assert!(script.ends_with("systemctl --user daemon-reload"));
        // CRLF is normalised and a trailing newline added.
        assert_eq!(stdin.as_deref(), Some("[Container]\nImage=x\n"));

        Quadlets::new(&fake)
            .save("web.container", "x", true)
            .unwrap();
        assert!(fake.last().0.starts_with("[ ! -e "));
        assert!(fake.last().0.contains("web.container already exists"));
    }

    #[test]
    fn dangerous_names_never_reach_the_shell() {
        let fake = Fake::new("");
        let q = Quadlets::new(&fake);
        for bad in ["../x.container", "a;rm -rf.container", "x", "a b.volume"] {
            assert!(q.read(bad).is_err(), "{bad}");
            assert!(q.save(bad, "x", false).is_err(), "{bad}");
        }
        assert!(q.act("a.service; reboot", UnitAction::Start).is_err());
        assert!(q.logs("$(x).service", 5).is_err());
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn remove_stops_then_deletes_then_reloads() {
        let fake = Fake::new("");
        Quadlets::new(&fake)
            .remove("web.container", "web.service")
            .unwrap();
        let s = fake.last().0;
        let stop = s.find("stop 'web.service'").unwrap();
        let rm = s.find("rm -f").unwrap();
        let reload = s.find("daemon-reload").unwrap();
        assert!(stop < rm && rm < reload);
    }

    #[test]
    fn unit_actions_use_systemctl_user() {
        let fake = Fake::new("");
        let q = Quadlets::new(&fake);
        q.act("web.service", UnitAction::Restart).unwrap();
        assert_eq!(fake.last().0, "systemctl --user restart 'web.service'");
        q.act("web.service", UnitAction::Stop).unwrap();
        assert_eq!(fake.last().0, "systemctl --user stop 'web.service'");
    }

    #[test]
    fn failures_surface_stderr() {
        let fake = Fake::failing("Unit web.service not found.");
        let err = Quadlets::new(&fake)
            .act("web.service", UnitAction::Start)
            .unwrap_err();
        assert_eq!(err.to_string(), "Unit web.service not found.");
    }

    #[test]
    fn generated_unit_comes_from_the_dry_run() {
        let fake = Fake::new("noise\n---web.service---\n[Service]\nRestart=always\n");
        let q = Quadlets::new(&fake);
        assert_eq!(
            q.generated_unit("web.service").unwrap(),
            "[Service]\nRestart=always"
        );
        assert!(fake.last().0.contains("--user --dryrun"));
        // A missing unit reports the generator's complaint when there is one.
        let fake =
            Fake::new("gen[1]: converting \"bad.container\": no Image key specified, error\n");
        assert_eq!(
            Quadlets::new(&fake)
                .generated_unit("bad.service")
                .unwrap_err()
                .to_string(),
            "converting \"bad.container\": no Image key specified, error"
        );
    }
}
