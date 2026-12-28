//! The extension side of the engine bridge: owns the extension host, passes on what extensions
//! say, and carries out requests about them.
//!
//! Extensions run on the host's own thread, one at a time, so every request here is made from a
//! thread that may wait.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use serde_json::Value;
use skie_extensions::{EngineProvider, ExtensionHost, HostEvent};
use skie_podman::registry::RegistryAuth;

use crate::engine::{Msg, Reporter};
use crate::ops::Hidden;

/// A request about extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtCommand {
    /// Stop them all, and read and start what is installed now.
    Reload,
    /// Copy an extension from a folder and start it.
    InstallFolder(PathBuf),
    /// Pull an image that carries an extension, and install that.
    InstallImage(String),
    /// Start or stop an extension, now and at every start.
    SetEnabled {
        /// The extension's id.
        id: String,
        /// Whether it runs.
        enabled: bool,
    },
    /// Stop an extension and delete it.
    Uninstall {
        /// The extension's id.
        id: String,
    },
    /// Run one of an extension's commands.
    Run {
        /// The extension's id.
        extension: String,
        /// The command's id.
        command: String,
        /// What the user knows it as.
        title: String,
        /// What it is about: the container or image it was chosen for.
        args: Vec<Value>,
    },
    /// Save a setting; null puts the default back.
    SetConfig {
        /// The setting's name.
        key: String,
        /// Its new value.
        value: Value,
    },
    /// Log in to a registry, and leave the login to an extension.
    LogIn {
        /// What the extension calls itself as a keeper of logins.
        provider: String,
        /// The registry.
        registry: String,
        /// The account.
        username: String,
        /// Its password or token.
        password: Hidden,
    },
    /// Sign in to a service through the extension that knows how.
    SignIn {
        /// What the extension registered it as.
        provider: String,
        /// The service's name.
        label: String,
        /// What for.
        scopes: Vec<String>,
    },
    /// End a session.
    SignOut {
        /// What the extension registered the service as.
        provider: String,
        /// The service's name.
        label: String,
        /// The session's id.
        session: String,
        /// Whose it is.
        account: String,
    },
    /// Start or stop what an extension provides.
    Provider {
        /// The extension's id.
        extension: String,
        /// The provider's id.
        provider: String,
        /// The provider's display name.
        name: String,
        /// Start it, rather than stop it.
        start: bool,
    },
}

impl ExtCommand {
    /// What is happening while it runs.
    pub(crate) fn doing(&self) -> String {
        match self {
            Self::Reload => "Reading the extensions again".to_owned(),
            Self::InstallFolder(path) => format!("Installing {}", path.display()),
            Self::InstallImage(reference) => format!("Installing {reference}"),
            Self::SetEnabled { id, enabled: true } => format!("Enabling {id}"),
            Self::SetEnabled { id, enabled: false } => format!("Disabling {id}"),
            Self::Uninstall { id } => format!("Uninstalling {id}"),
            Self::Run { title, .. } => format!("Running {title}"),
            Self::SetConfig { key, .. } => format!("Saving {key}"),
            Self::LogIn { registry, .. } => format!("Logging in to {registry}"),
            Self::SignIn { label, .. } => format!("Signing in to {label}"),
            Self::SignOut { label, account, .. } => format!("Signing {account} out of {label}"),
            Self::Provider { name, start, .. } => {
                format!("{} {name}", if *start { "Starting" } else { "Stopping" })
            }
        }
    }

    /// What nothing else may be done to meanwhile.
    pub(crate) fn target(&self) -> Option<String> {
        match self {
            Self::Reload | Self::InstallFolder(_) | Self::InstallImage(_) => None,
            Self::SetEnabled { id, .. } | Self::Uninstall { id } => Some(format!("extension {id}")),
            Self::Run {
                extension, command, ..
            } => Some(format!("command {extension} {command}")),
            Self::SetConfig { key, .. } => Some(format!("setting {key}")),
            Self::LogIn { registry, .. } => Some(format!("login {registry}")),
            Self::SignIn { provider, .. } | Self::SignOut { provider, .. } => {
                Some(format!("sign-in {provider}"))
            }
            Self::Provider {
                extension,
                provider,
                ..
            } => Some(format!("provider {extension} {provider}")),
        }
    }

    /// Whether it is usually over in seconds.
    pub(crate) const fn is_brief(&self) -> bool {
        !matches!(self, Self::InstallImage(_))
    }

    /// Carry it out, and say what came of it. Nothing is said when a command worked: whatever
    /// the extension itself had to say matters more.
    pub(crate) fn run(self, host: &ExtensionHost) -> Result<String, String> {
        let failed = |what: String| move |error: String| format!("Could not {what}: {error}");
        match self {
            Self::Reload => {
                host.reload();
                Ok("Read the extensions again".to_owned())
            }
            Self::InstallFolder(path) => host
                .install_folder(&path)
                .map(|id| format!("Installed {id}"))
                .map_err(failed(format!("install {}", path.display()))),
            Self::InstallImage(reference) => host
                .install_oci(&reference)
                .map(|id| format!("Installed {id}"))
                .map_err(failed(format!("install {reference}"))),
            Self::SetEnabled { id, enabled } => {
                let (done, verb) = if enabled {
                    ("Enabled", "enable")
                } else {
                    ("Disabled", "disable")
                };
                host.set_enabled(&id, enabled)
                    .map(|()| format!("{done} {id}"))
                    .map_err(failed(format!("{verb} {id}")))
            }
            Self::Uninstall { id } => host
                .uninstall(&id)
                .map(|()| format!("Uninstalled {id}"))
                .map_err(failed(format!("uninstall {id}"))),
            Self::Run {
                extension,
                command,
                title,
                args,
            } => host
                .execute_with(&extension, &command, args)
                .map(|()| String::new())
                .map_err(failed(format!("run {title}"))),
            Self::SetConfig { key, value } => {
                let done = if value.is_null() {
                    format!("{key} is back to its default")
                } else {
                    format!("Saved {key}")
                };
                host.set_config(&key, value)
                    .map(|()| done)
                    .map_err(failed(format!("save {key}")))
            }
            Self::LogIn {
                provider,
                registry,
                username,
                password: Hidden(password),
            } => {
                let login = RegistryAuth {
                    registry,
                    username,
                    password,
                };
                host.log_in(&provider, &login)
                    .map(|()| format!("{provider} keeps the login for {}", login.registry))
                    .map_err(failed(format!("log in to {}", login.registry)))
            }
            Self::SignIn {
                provider,
                label,
                scopes,
            } => host
                .sign_in(&provider, &scopes)
                .map(|done| {
                    if done {
                        format!("Signed in to {label}")
                    } else {
                        format!("{label} has not finished signing you in yet")
                    }
                })
                .map_err(failed(format!("sign in to {label}"))),
            Self::SignOut {
                provider,
                label,
                session,
                account,
            } => host
                .sign_out(&provider, &session)
                .map(|done| {
                    if done {
                        format!("Signed {account} out of {label}")
                    } else {
                        format!("{label} has not finished signing {account} out yet")
                    }
                })
                .map_err(failed(format!("sign {account} out of {label}"))),
            Self::Provider {
                extension,
                provider,
                name,
                start,
            } => {
                let (action, done) = if start {
                    ("start", "Started")
                } else {
                    ("stop", "Stopped")
                };
                host.provider_lifecycle(&extension, &provider, action)
                    .map(|()| format!("{done} {name}"))
                    .map_err(failed(format!("{action} {name}")))
            }
        }
    }
}

/// Start the extensions installed in `dir`, and report what they say and which there are until
/// the UI is gone.
pub(crate) fn start(dir: PathBuf, engine: EngineProvider, send: Arc<Reporter>) -> ExtensionHost {
    let (host, events) = ExtensionHost::start(dir, engine);
    let asker = host.clone();
    thread::spawn(move || {
        while let Ok(first) = events.recv() {
            let mut changed = false;
            for event in std::iter::once(first).chain(events.try_iter()) {
                if event == HostEvent::Changed {
                    changed = true;
                } else if !send(Msg::ExtensionEvent(event)) {
                    return;
                }
            }
            if changed && !send(Msg::Extensions(asker.list())) {
                return;
            }
        }
    });
    host
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver};
    use std::time::Duration;

    use skie_extensions::{ExtState, ExtensionHost, HostEvent};

    use super::{ExtCommand, start};
    use crate::engine::Msg;
    use crate::ops::Hidden;

    /// The extension host's own example.
    fn example() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../skie-extensions/tests/fixtures/hello")
    }

    fn started(dir: &Path) -> (ExtensionHost, Receiver<Msg>) {
        let (reports, inbox) = mpsc::channel();
        let host = start(
            dir.to_path_buf(),
            Arc::new(|| None),
            Arc::new(move |msg| reports.send(msg).is_ok()),
        );
        (host, inbox)
    }

    /// The first report `pick` likes.
    fn wait<T>(inbox: &Receiver<Msg>, pick: impl Fn(Msg) -> Option<T>) -> T {
        loop {
            let msg = inbox
                .recv_timeout(Duration::from_secs(10))
                .expect("a report");
            if let Some(found) = pick(msg) {
                return found;
            }
        }
    }

    fn run(command: &str) -> ExtCommand {
        ExtCommand::Run {
            extension: "skie.hello".to_owned(),
            command: command.to_owned(),
            title: command.to_owned(),
            args: Vec::new(),
        }
    }

    #[test]
    fn an_extension_is_installed_run_disabled_and_uninstalled() {
        let folder = tempfile::tempdir().expect("temp dir");
        let (host, inbox) = started(folder.path());
        wait(&inbox, |msg| match msg {
            Msg::Extensions(list) => list.is_empty().then_some(()),
            _ => None,
        });

        assert_eq!(
            ExtCommand::InstallFolder(example()).run(&host),
            Ok("Installed skie.hello".to_owned())
        );
        let hello = wait(&inbox, |msg| match msg {
            Msg::Extensions(list) => list.into_iter().next(),
            _ => None,
        });
        assert_eq!(hello.state, ExtState::Active);

        assert_eq!(run("hello.say").run(&host), Ok(String::new()));
        let said = wait(&inbox, |msg| match msg {
            Msg::ExtensionEvent(HostEvent::Message { text, .. }) => Some(text),
            _ => None,
        });
        assert_eq!(said, "Hello from the extension!");
        let failed = run("hello.count").run(&host).expect_err("no engine");
        assert!(
            failed.starts_with("Could not run hello.count: "),
            "{failed}"
        );

        let set = |enabled| ExtCommand::SetEnabled {
            id: "skie.hello".to_owned(),
            enabled,
        };
        assert_eq!(set(false).run(&host), Ok("Disabled skie.hello".to_owned()));
        assert!(run("hello.say").run(&host).is_err(), "it is off");
        assert_eq!(set(true).run(&host), Ok("Enabled skie.hello".to_owned()));
        assert_eq!(
            ExtCommand::Reload.run(&host),
            Ok("Read the extensions again".to_owned())
        );
        assert_eq!(
            ExtCommand::Uninstall {
                id: "skie.hello".to_owned()
            }
            .run(&host),
            Ok("Uninstalled skie.hello".to_owned())
        );
        assert!(host.list().is_empty());
        assert!(example().is_dir(), "where it came from is left alone");
    }

    #[test]
    fn a_login_can_be_left_to_an_extension() {
        let folder = tempfile::tempdir().expect("temp dir");
        let (host, _inbox) = started(folder.path());
        ExtCommand::InstallFolder(example())
            .run(&host)
            .expect("installed");
        let log_in = |password: &str| ExtCommand::LogIn {
            provider: "Hello Vault".to_owned(),
            registry: "ghcr.io".to_owned(),
            username: "eve".to_owned(),
            password: Hidden(password.to_owned()),
        };
        assert!(
            !format!("{:?}", log_in("hunter2")).contains("hunter2"),
            "passwords stay out of logs"
        );
        let error = log_in("wrong").run(&host).expect_err("refused");
        assert!(error.contains("refused the password"), "{error}");
        assert_eq!(
            log_in("hunter2").run(&host),
            Ok("Hello Vault keeps the login for ghcr.io".to_owned())
        );
        let kept = host.registry_logins().auth_for("ghcr.io").expect("a login");
        assert_eq!(
            (kept.username.as_str(), kept.password.as_str()),
            ("eve", "hunter2")
        );
    }

    #[test]
    fn what_cannot_be_done_says_so() {
        let folder = tempfile::tempdir().expect("temp dir");
        let (host, _inbox) = started(folder.path());
        for (command, start) in [
            (
                ExtCommand::InstallFolder(folder.path().join("nothing")),
                "Could not install ",
            ),
            (
                ExtCommand::InstallImage("example.invalid/x".to_owned()),
                "Could not install example.invalid/x: ",
            ),
            (
                ExtCommand::Provider {
                    extension: "a.b".to_owned(),
                    provider: "c".to_owned(),
                    name: "C".to_owned(),
                    start: true,
                },
                "Could not start C: ",
            ),
        ] {
            assert!(!command.doing().is_empty());
            let error = command.run(&host).expect_err("nothing there");
            assert!(error.starts_with(start), "{error}");
        }
    }
}
