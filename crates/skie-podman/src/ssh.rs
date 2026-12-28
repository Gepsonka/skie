//! Read access to a remote Podman API through the system's OpenSSH client.

use std::{
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    http::{self, Response},
    process,
};

/// A saved SSH endpoint. Authentication uses the user's SSH agent or the optional private key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshConnection {
    pub name: String,
    pub host: String,
    pub user: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<PathBuf>,
}

const fn default_port() -> u16 {
    22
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
            .any(|value| value.chars().any(char::is_whitespace))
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

    fn command(&self, program: &Path, timeout: Duration) -> Command {
        let mut command = Command::new(program);
        command
            .arg("-T")
            .arg("-o")
            .arg("BatchMode=yes")
            .arg("-o")
            .arg("ConnectionAttempts=1")
            .arg("-o")
            .arg(format!("ConnectTimeout={}", timeout.as_secs().max(1)))
            .arg("-p")
            .arg(self.port.to_string());
        if let Some(identity) = &self.identity_file {
            command.arg("-i").arg(identity);
        }
        command
            .arg("--")
            .arg(self.destination())
            .arg("podman system dial-stdio");
        command
    }
}

pub fn request(
    connection: &SshConnection,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    content_type: &str,
    timeout: Duration,
) -> Result<Response> {
    request_using(
        Path::new("ssh"),
        connection,
        method,
        target,
        headers,
        body,
        content_type,
        timeout,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the HTTP request arguments plus the injectable test program"
)]
fn request_using(
    program: &Path,
    connection: &SshConnection,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    content_type: &str,
    timeout: Duration,
) -> Result<Response> {
    connection.validate()?;
    let mut command = connection.command(program, timeout);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    process::no_console(&mut command);
    let mut child = command
        .spawn()
        .map_err(|source| connect_error(connection, source))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::Protocol("SSH stdin was not piped".into()))?;
    let request = http::request_head(method, target, headers, body, content_type);
    stdin
        .write_all(request.as_bytes())
        .and_then(|()| {
            if let Some(body) = body {
                stdin.write_all(body)?;
            }
            stdin.flush()
        })
        .map_err(|source| connect_error(connection, source))?;
    drop(stdin);

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Protocol("SSH stdout was not piped".into()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::Protocol("SSH stderr was not piped".into()))?;
    let out = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let err = thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });

    let started = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|source| connect_error(connection, source))?
        {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            // Detach the pipe readers: a remote descendant may still hold its end open.
            drop(out);
            drop(err);
            return Err(connect_error(
                connection,
                std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("SSH request exceeded {}s", timeout.as_secs()),
                ),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let stdout = out
        .join()
        .map_err(|_panic| Error::Protocol("SSH stdout reader panicked".into()))?
        .map_err(|source| connect_error(connection, source))?;
    let stderr = err
        .join()
        .map_err(|_panic| Error::Protocol("SSH stderr reader panicked".into()))?
        .map_err(|source| connect_error(connection, source))?;
    if !status.success() {
        return Err(Error::Ssh {
            destination: connection.display_url(),
            message: String::from_utf8_lossy(&stderr).trim().to_owned(),
        });
    }
    http::parse_response(&stdout)
}

fn connect_error(connection: &SshConnection, source: std::io::Error) -> Error {
    Error::Connect {
        path: PathBuf::from(connection.display_url()),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection() -> SshConnection {
        SshConnection {
            name: "build box".into(),
            host: "builder.example".into(),
            user: "podman".into(),
            port: 2222,
            identity_file: Some(PathBuf::from("/tmp/id_ed25519")),
        }
    }

    #[test]
    fn validates_connections_and_builds_safe_arguments() {
        let connection = connection();
        connection.validate().unwrap();
        assert_eq!(connection.destination(), "podman@builder.example");
        assert_eq!(
            connection.display_url(),
            "ssh://podman@builder.example:2222"
        );
        let command = connection.command(Path::new("ssh"), Duration::from_secs(3));
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.windows(2).any(|args| args == ["-p", "2222"]));
        assert!(
            args.windows(2)
                .any(|args| args == ["-i", "/tmp/id_ed25519"])
        );
        assert_eq!(args.last().unwrap(), "podman system dial-stdio");
        assert!(args.contains(&"--".into()));

        let mut invalid = connection;
        invalid.host = "-oProxyCommand=bad".into();
        assert!(invalid.validate().is_err());
    }

    #[cfg(unix)]
    fn fake_ssh(script: &str) -> (tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fake-ssh");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o700);
        std::fs::set_permissions(&path, permissions).unwrap();
        (dir, path)
    }

    #[cfg(unix)]
    #[test]
    fn sends_http_over_ssh_and_parses_the_response() {
        let (_dir, program) = fake_ssh(
            "cat > \"$0.request\"\nprintf 'HTTP/1.1 200 OK\\r\\nContent-Length: 2\\r\\n\\r\\n[]'",
        );
        let response = request_using(
            &program,
            &connection(),
            "GET",
            "/v5.0.0/libpod/containers/json?all=true",
            &[],
            None,
            "application/json",
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(response.body, b"[]");
        let sent = std::fs::read_to_string(format!("{}.request", program.display())).unwrap();
        assert!(sent.starts_with("GET /v5.0.0/libpod/containers/json?all=true HTTP/1.1\r\n"));
        assert!(sent.contains("Connection: close\r\n"));
    }

    #[cfg(unix)]
    #[test]
    fn reports_ssh_failure_without_echoing_request_data() {
        let (_dir, program) = fake_ssh("echo 'permission denied' >&2\nexit 255");
        let error = request_using(
            &program,
            &connection(),
            "POST",
            "/private-target",
            &[("X-Registry-Auth", "secret")],
            Some(b"secret-body"),
            "application/json",
            Duration::from_secs(2),
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("permission denied"));
        assert!(!message.contains("secret"));
    }

    #[cfg(unix)]
    #[test]
    fn kills_an_ssh_request_at_its_deadline() {
        let (_dir, program) = fake_ssh("sleep 5");
        let error = request_using(
            &program,
            &connection(),
            "GET",
            "/slow",
            &[],
            None,
            "application/json",
            Duration::from_millis(40),
        )
        .unwrap_err();
        let Error::Connect { source, .. } = error else {
            panic!("expected a connection error");
        };
        assert_eq!(source.kind(), std::io::ErrorKind::TimedOut);
    }
}
