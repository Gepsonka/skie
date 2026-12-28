//! Saved SSH engines: where they are, how to log in, and what can go wrong while connecting.
//!
//! [`crate::tunnel`] makes the connection, with the system's OpenSSH client.

use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Seconds to wait for the server to pick up.
const CONNECT_TIMEOUT: u8 = 10;

/// How to log in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SshAuth {
    /// A key: the identity file, or the SSH agent and OpenSSH's default keys.
    #[default]
    Key,
    /// The account's password, asked for or read from the system keychain. Never in this file.
    Password,
}

/// A saved SSH endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConnection {
    pub name: String,
    pub host: String,
    pub user: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub auth: SshAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<PathBuf>,
    /// Refuse everything that would change the engine. On unless it was turned off.
    #[serde(default = "default_read_only")]
    pub read_only: bool,
}

const fn default_port() -> u16 {
    22
}

const fn default_read_only() -> bool {
    true
}

impl SshConnection {
    /// Validates fields that could otherwise be interpreted as SSH options.
    ///
    /// # Errors
    ///
    /// Returns an error when the name, host or user is empty, the port is zero, the host or user
    /// contains whitespace, or the host or user starts with `-`.
    pub fn validate(&self) -> Result<()> {
        for (field, value) in [
            ("name", &self.name),
            ("host", &self.host),
            ("user", &self.user),
        ] {
            if value.trim().is_empty() {
                return Err(Error::Invalid(format!("SSH {field} cannot be empty")));
            }
        }
        if self.port == 0 {
            return Err(Error::Invalid("SSH port cannot be zero".into()));
        }
        if self.host.starts_with('-') || self.user.starts_with('-') {
            return Err(Error::Invalid(
                "SSH host and user cannot start with '-'".into(),
            ));
        }
        if [&self.host, &self.user]
            .into_iter()
            .any(|value| value.chars().any(|c| c.is_whitespace() || c.is_control()))
        {
            return Err(Error::Invalid(
                "SSH host and user cannot contain whitespace".into(),
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn destination(&self) -> String {
        format!("{}@{}", self.user, self.host)
    }

    #[must_use]
    pub fn display_url(&self) -> String {
        format!("ssh://{}:{}", self.destination(), self.port)
    }

    /// The name under which the system keychain holds this login's password or passphrase.
    #[must_use]
    pub fn keychain_account(&self) -> String {
        match (self.auth, &self.identity_file) {
            (SshAuth::Password, _) => self.display_url(),
            (SshAuth::Key, Some(key)) => format!("key:{}", key.display()),
            (SshAuth::Key, None) => format!("key:{}", self.display_url()),
        }
    }

    /// The OpenSSH options every connection uses, without the destination.
    pub(crate) fn options(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        // No terminal, no agent or X11 forwarding, whatever ~/.ssh/config says.
        args.extend(["-T", "-a", "-x"].map(OsString::from));
        let timeout = format!("ConnectTimeout={CONNECT_TIMEOUT}");
        let mut options = vec![
            "ConnectionAttempts=1",
            timeout.as_str(),
            "ClearAllForwardings=yes",
            "RemoteCommand=none",
            "PermitLocalCommand=no",
            "ControlPersist=no",
            // Notices a server that went away within a minute.
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
            "LogLevel=INFO",
            // A wrong password is asked for again by Skie, not by OpenSSH.
            "NumberOfPasswordPrompts=1",
        ];
        match self.auth {
            SshAuth::Password => options.extend([
                "PubkeyAuthentication=no",
                "PreferredAuthentications=password,keyboard-interactive",
            ]),
            SshAuth::Key => {
                options.push("PreferredAuthentications=gssapi-with-mic,hostbased,publickey");
                if self.identity_file.is_some() {
                    // An agent full of other keys would use up the server's tries first.
                    options.push("IdentitiesOnly=yes");
                }
            }
        }
        for option in options {
            args.extend([OsString::from("-o"), OsString::from(option)]);
        }
        args.extend([OsString::from("-p"), OsString::from(self.port.to_string())]);
        if self.auth == SshAuth::Key
            && let Some(identity) = &self.identity_file
        {
            args.extend([OsString::from("-i"), identity.into()]);
        }
        args
    }
}

/// Why there is no connection to an SSH engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshProblem {
    /// The server's key is not in `known_hosts`, so the user has to agree to it.
    UnknownHost {
        host: String,
        fingerprint: String,
    },
    /// The server's key is not the one in `known_hosts`.
    ChangedHost,
    PasswordNeeded,
    PasswordRejected,
    PassphraseNeeded,
    /// The key did not work after its passphrase was given.
    PassphraseRejected,
    /// The server takes none of the keys on offer. Holds what OpenSSH said.
    KeyRejected(String),
    /// The server asked something Skie has no answer to, such as a one-time code.
    Unsupported(String),
    /// Anything else, such as a server that cannot be reached. Trying again may help.
    Failed(String),
}

impl SshProblem {
    /// Whether trying again is pointless until the user does something. Trying anyway could lock
    /// the account.
    #[must_use]
    pub const fn needs_user(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }

    /// What to ask the user for, if a secret solves it.
    #[must_use]
    pub const fn wanted_secret(&self) -> Option<&'static str> {
        match self {
            Self::PasswordNeeded | Self::PasswordRejected => Some("Password"),
            Self::PassphraseNeeded | Self::PassphraseRejected => Some("Key passphrase"),
            _ => None,
        }
    }

    /// What OpenSSH's messages mean. `secret_used` tells whether it had asked for the secret.
    pub(crate) fn from_stderr(stderr: &str, auth: SshAuth, secret_used: bool) -> Self {
        let stderr = stderr.trim();
        let said = last_lines(stderr);
        if stderr.contains("IDENTIFICATION HAS CHANGED") {
            Self::ChangedHost
        } else if stderr.contains("Permission denied (")
            || stderr.contains("Too many authentication failures")
        {
            match (auth, secret_used) {
                (SshAuth::Password, true) => Self::PasswordRejected,
                (SshAuth::Password, false) => {
                    Self::Unsupported("The server does not take passwords.".into())
                }
                (SshAuth::Key, true) => Self::PassphraseRejected,
                (SshAuth::Key, false) => Self::KeyRejected(said),
            }
        } else if ["Connection closed by", "Connection reset by"]
            .iter()
            .any(|closed| stderr.contains(closed))
        {
            Self::Failed(format!(
                "the server closed the connection. It may do so for a while after several failed logins ({said})"
            ))
        } else if said.is_empty() {
            Self::Failed("the connection closed without a reason".into())
        } else {
            Self::Failed(said)
        }
    }
}

/// The end of what OpenSSH said, where the reason is, on one line.
fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with("@@") && !line.starts_with("Warning: Permanently")
        })
        .collect();
    let from = lines.len().saturating_sub(3);
    lines.get(from..).unwrap_or_default().join(" · ")
}

impl fmt::Display for SshProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownHost { host, fingerprint } => write!(
                f,
                "the server {host} is new here, and its key {fingerprint} has not been trusted yet"
            ),
            Self::ChangedHost => f.write_str(
                "the server's key is not the one it had before. Someone may be posing as the server. If the server was really reinstalled, remove its old key with ssh-keygen -R",
            ),
            Self::PasswordNeeded => f.write_str("the password is needed"),
            Self::PasswordRejected => f.write_str("the server did not accept the password"),
            Self::PassphraseNeeded => f.write_str("the key's passphrase is needed"),
            Self::PassphraseRejected => {
                f.write_str("the passphrase is wrong, or the server does not accept the key")
            }
            Self::KeyRejected(said) => write!(f, "the server accepted no key: {said}"),
            Self::Unsupported(what) => write!(f, "Skie cannot answer the server: {what}"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// The names under which OpenSSH may ask for this account's password: the host as saved, and what
/// `~/.ssh/config` makes of it.
pub fn accounts(connection: &SshConnection, resolved: &str) -> Vec<String> {
    // OpenSSH cuts long names in the question.
    let account = |host: &str| {
        let user: String = connection.user.chars().take(30).collect();
        let host: String = host.chars().take(128).collect();
        [
            format!("{user}@{host}"),
            format!("{}@{host}", connection.user),
        ]
    };
    let mut accounts: Vec<String> = account(&connection.host).into();
    for line in resolved.lines() {
        if let Some((key, value)) = line.split_once(' ')
            && ["hostname", "hostkeyalias"].contains(&key)
        {
            accounts.extend(account(value.trim()));
        }
    }
    accounts.sort();
    accounts.dedup();
    accounts
}

/// The OpenSSH client and what it runs to ask for a password.
#[derive(Debug, Clone)]
pub struct Programs {
    pub ssh: PathBuf,
    pub askpass: PathBuf,
}

impl Programs {
    /// The system's `ssh`, asking the running program (see [`crate::run_askpass`]).
    #[must_use]
    pub fn system() -> Self {
        Self {
            ssh: Path::new("ssh").into(),
            askpass: std::env::current_exe().unwrap_or_default(),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn connection() -> SshConnection {
        SshConnection {
            name: "build box".into(),
            host: "builder.example".into(),
            user: "podman".into(),
            port: 2222,
            auth: SshAuth::Key,
            identity_file: Some(PathBuf::from("/tmp/id_ed25519")),
            read_only: false,
        }
    }

    fn args(connection: &SshConnection) -> Vec<String> {
        connection
            .options()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn validates_connections() {
        let connection = connection();
        connection.validate().unwrap();
        assert_eq!(connection.destination(), "podman@builder.example");
        assert_eq!(
            connection.display_url(),
            "ssh://podman@builder.example:2222"
        );
        for host in ["", "-oProxyCommand=bad", "a b", "a\u{7}"] {
            let invalid = SshConnection {
                host: host.into(),
                ..connection.clone()
            };
            assert!(invalid.validate().is_err(), "{host:?}");
        }
    }

    #[test]
    fn a_chosen_key_is_the_only_one_offered() {
        let mut connection = connection();
        let with_key = args(&connection);
        assert!(with_key.windows(2).any(|a| a == ["-i", "/tmp/id_ed25519"]));
        assert!(with_key.contains(&"IdentitiesOnly=yes".into()));
        assert!(with_key.windows(2).any(|a| a == ["-p", "2222"]));
        assert!(!with_key.iter().any(|a| a.contains("password")));

        connection.identity_file = None;
        let with_agent = args(&connection);
        assert!(!with_agent.contains(&"IdentitiesOnly=yes".into()));
    }

    #[test]
    fn a_password_login_offers_no_key() {
        let connection = SshConnection {
            auth: SshAuth::Password,
            ..connection()
        };
        let args = args(&connection);
        assert!(!args.contains(&"-i".into()));
        assert!(args.contains(&"PubkeyAuthentication=no".into()));
        assert!(args.contains(&"PreferredAuthentications=password,keyboard-interactive".into()));
    }

    #[test]
    fn connections_saved_before_passwords_existed_still_load() {
        let old: SshConnection =
            serde_json::from_str(r#"{"name":"a","host":"h","user":"u","port":22}"#).unwrap();
        assert_eq!(old.auth, SshAuth::Key);
        assert!(old.read_only, "they were read-only, and stay so");
    }

    #[test]
    fn messages_from_openssh_become_problems() {
        let denied = "podman@h: Permission denied (publickey,password).";
        for (stderr, auth, used, expected) in [
            (
                denied,
                SshAuth::Password,
                true,
                SshProblem::PasswordRejected,
            ),
            (denied, SshAuth::Key, true, SshProblem::PassphraseRejected),
            (
                denied,
                SshAuth::Key,
                false,
                SshProblem::KeyRejected(denied.into()),
            ),
            (
                "@@@@@\n@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.",
                SshAuth::Key,
                false,
                SshProblem::ChangedHost,
            ),
            (
                "ssh: connect to host h port 22: Connection refused\n",
                SshAuth::Key,
                false,
                SshProblem::Failed("ssh: connect to host h port 22: Connection refused".into()),
            ),
        ] {
            assert_eq!(SshProblem::from_stderr(stderr, auth, used), expected);
        }
        assert!(matches!(
            SshProblem::from_stderr(denied, SshAuth::Password, false),
            SshProblem::Unsupported(_)
        ));
        assert!(!SshProblem::Failed(String::new()).needs_user());
        assert!(SshProblem::PasswordRejected.needs_user());
    }

    #[test]
    fn the_password_question_may_name_the_host_as_the_ssh_config_does() {
        let accounts = accounts(&connection(), "user podman\nhostname 10.1.2.3\nport 22\n");
        assert_eq!(accounts, ["podman@10.1.2.3", "podman@builder.example"]);
    }
}
