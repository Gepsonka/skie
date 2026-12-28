//! Makes a remote Podman answer on a private local socket, through the system's OpenSSH.
//!
//! Everything else in Skie talks to that socket as it does to a local engine, so logs, events,
//! shells, builds and Compose need nothing of their own to work over SSH. Each connection to the
//! socket becomes a `podman system dial-stdio` on the server. On macOS and Linux they all share one
//! login (an OpenSSH control master); OpenSSH for Windows cannot do that, so there each one logs in.
//!
//! For a read-only engine the socket itself refuses everything but `GET` and `HEAD`, which holds
//! for every program that uses it.

use std::{
    collections::HashMap,
    fmt,
    io::{self, Read, Write as _},
    net::Shutdown,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    askpass::{Answers, Askpass},
    process,
    ssh::{self, Programs, SshAuth, SshConnection, SshProblem},
    transport::{self, Conn, Listener},
};

/// How long logging in may take, including a security key waiting for a touch.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a folder must be left alone before it can count as one of a Skie that was killed.
#[cfg(unix)]
const SETTLED: Duration = Duration::from_secs(60);
/// How long to wait for the rest of an error message once OpenSSH has ended.
const STDERR_TIMEOUT: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(20);
/// The longest request head a read-only engine looks at.
const MAX_HEAD: usize = 64 * 1024;
const REMOTE_COMMAND: &str = "podman system dial-stdio";

/// What the user has told Skie for logging in.
#[derive(Clone, Default)]
pub struct Login {
    /// The password, or the key's passphrase.
    pub secret: Option<String>,
    /// The fingerprint of an unknown server the user agreed to.
    pub trusted: Option<String>,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("secret", &self.secret.as_ref().map(|_| "<redacted>"))
            .field("trusted", &self.trusted)
            .finish()
    }
}

/// What the names of the folders with the sockets start with.
const DIR_PREFIX: &str = "skie-ssh-";

/// A connection to a remote engine. It ends when the last clone of its [`crate::Client`] goes.
pub struct Tunnel {
    inner: Arc<Inner>,
}

struct Inner {
    connection: SshConnection,
    programs: Programs,
    askpass: Askpass,
    endpoint: PathBuf,
    stop: AtomicBool,
    /// The OpenSSH that holds the shared login.
    master: Mutex<Option<Child>>,
    /// The OpenSSH behind each open connection, so that all of them end with the tunnel.
    channels: Mutex<HashMap<u64, Child>>,
    next_channel: AtomicU64,
    /// Set once logging in again needs the user. Nothing is tried after that.
    blocked: Mutex<Option<SshProblem>>,
    /// Holds the sockets, readable by this user only. Removed with the tunnel.
    dir: tempfile::TempDir,
}

impl fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tunnel")
            .field("connection", &self.inner.connection)
            .field("endpoint", &self.inner.endpoint)
            .finish_non_exhaustive()
    }
}

impl Tunnel {
    /// Logs in, checks that Podman answers there, and starts listening. Blocks meanwhile.
    pub fn open(
        connection: SshConnection,
        login: Login,
        programs: Programs,
    ) -> Result<Self, SshProblem> {
        connection.validate().map_err(failed)?;
        // `/tmp`, not the long per-user directory of macOS: socket paths may have 104 bytes.
        let mut builder = tempfile::Builder::new();
        builder.prefix(DIR_PREFIX);
        #[cfg(unix)]
        sweep(Path::new("/tmp"), SETTLED);
        #[cfg(unix)]
        let dir = {
            use std::os::unix::fs::PermissionsExt as _;
            builder
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")
        };
        #[cfg(not(unix))]
        let dir = builder.tempdir();
        let dir = dir.map_err(failed)?;
        let password = connection.auth == SshAuth::Password;
        let answers = Answers {
            password,
            secret: login.secret,
            accounts: if password {
                ssh::accounts(&connection, &resolve(&programs, &connection))
            } else {
                Vec::new()
            },
            trusted: login.trusted,
        };
        let askpass = Askpass::start(
            transport::private_endpoint(dir.path(), "ask").map_err(failed)?,
            programs.askpass.clone(),
            answers,
        )
        .map_err(failed)?;
        let endpoint = transport::private_endpoint(dir.path(), "podman").map_err(failed)?;
        let listener = Listener::bind(&endpoint).map_err(failed)?;
        let tunnel = Self {
            inner: Arc::new(Inner {
                connection,
                programs,
                askpass,
                endpoint,
                stop: AtomicBool::new(false),
                master: Mutex::new(None),
                channels: Mutex::default(),
                next_channel: AtomicU64::new(0),
                blocked: Mutex::new(None),
                dir,
            }),
        };
        tunnel.inner.log_in()?;
        tunnel.inner.probe()?;
        let inner = Arc::clone(&tunnel.inner);
        thread::Builder::new()
            .name("skie-ssh".into())
            .spawn(move || inner.accept(&listener))
            .map_err(failed)?;
        Ok(tunnel)
    }

    pub fn endpoint(&self) -> &Path {
        &self.inner.endpoint
    }

    pub fn connection(&self) -> &SshConnection {
        &self.inner.connection
    }
}

/// Removes what a Skie that was killed left in `parent`: folders whose socket nobody listens on.
/// Those of other users cannot be opened, so they stay. So do those changed less than `settled` ago:
/// a socket that is only being made refuses connections too, for an instant.
#[cfg(unix)]
fn sweep(parent: &Path, settled: Duration) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(DIR_PREFIX)
            && entry.file_type().is_ok_and(|kind| kind.is_dir());
        let old = || {
            let changed = entry.metadata().and_then(|folder| folder.modified());
            changed.is_ok_and(|at| at.elapsed().is_ok_and(|age| age >= settled))
        };
        let dead = || {
            transport::private_endpoint(&entry.path(), "ask")
                .and_then(|socket| transport::connect(&socket).map(drop))
                .is_err_and(|error| error.kind() == io::ErrorKind::ConnectionRefused)
        };
        if ours && old() && dead() {
            // Not worth more than another try next time.
            drop(std::fs::remove_dir_all(entry.path()));
        }
    }
}

impl Tunnel {
    /// Ends the connection now, whoever still uses it, and waits until it has.
    pub fn close(&self) {
        if self.inner.stop.swap(true, Ordering::Relaxed) {
            return;
        }
        // Wakes the listening thread, which then sees that it is over.
        drop(transport::connect(&self.inner.endpoint));
        for (_, mut child) in lock(&self.inner.channels).drain() {
            end(&mut child);
        }
        let master = lock(&self.inner.master).take();
        if let Some(mut master) = master {
            end(&mut master);
        }
        drop(std::fs::remove_dir_all(self.inner.dir.path()));
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.close();
    }
}

impl Inner {
    fn accept(self: &Arc<Self>, listener: &Listener) {
        loop {
            let accepted = listener.accept();
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok((conn, _)) = accepted else {
                thread::sleep(POLL);
                continue;
            };
            let inner = Arc::clone(self);
            // Without a thread or a channel the connection closes, which the client reports.
            drop(
                thread::Builder::new()
                    .name("skie-ssh-channel".into())
                    .spawn(move || drop(inner.serve(conn))),
            );
        }
    }

    fn control_path(&self) -> PathBuf {
        self.dir.path().join("ctl")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.programs.ssh);
        command
            .args(self.connection.options())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if cfg!(unix) {
            command.arg("-S").arg(self.control_path());
        }
        self.askpass.prepare(&mut command);
        process::no_console(&mut command);
        command
    }

    fn problem(&self, stderr: &str) -> SshProblem {
        self.askpass.problem().unwrap_or_else(|| {
            SshProblem::from_stderr(stderr, self.connection.auth, self.askpass.secret_used())
        })
    }

    /// Makes sure the shared login is there, logging in again if it has ended.
    fn log_in(&self) -> Result<(), SshProblem> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(closed());
        }
        let blocked = lock(&self.blocked).clone();
        if let Some(problem) = blocked {
            return Err(problem);
        }
        if !cfg!(unix) {
            return Ok(());
        }
        let mut master = lock(&self.master);
        if let Some(child) = master.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                return Ok(());
            }
            *master = None;
        }
        let result = self.start_master();
        match result {
            Ok(child) => {
                *master = Some(child);
                drop(master);
                Ok(())
            }
            Err(problem) => {
                drop(master);
                if problem.needs_user() {
                    *lock(&self.blocked) = Some(problem.clone());
                }
                Err(problem)
            }
        }
    }

    fn start_master(&self) -> Result<Child, SshProblem> {
        self.askpass.reset();
        let control = self.control_path();
        drop(std::fs::remove_file(&control));
        // `cat` ends when Skie does, however that happens, and the login ends with it.
        let mut child = self
            .command()
            .args(["-o", "ControlMaster=yes", "--"])
            .arg(self.connection.destination())
            .arg("cat")
            .stdout(Stdio::null())
            .spawn()
            .map_err(|e| no_ssh(&e))?;
        let stderr = child.stderr.take().map(collect);
        let started = Instant::now();
        loop {
            // OpenSSH makes the control socket right after logging in.
            if control.exists() {
                return Ok(child);
            }
            if self.stop.load(Ordering::Relaxed) {
                end(&mut child);
                return Err(closed());
            }
            match child.try_wait() {
                Ok(None) if started.elapsed() < LOGIN_TIMEOUT => thread::sleep(POLL),
                Ok(None) => {
                    end(&mut child);
                    return Err(self.askpass.problem().unwrap_or_else(|| {
                        SshProblem::Failed("the server took too long to answer".into())
                    }));
                }
                Ok(Some(_)) => {
                    return Err(self.problem(&stderr.map(received).unwrap_or_default()));
                }
                Err(e) => {
                    end(&mut child);
                    return Err(failed(e));
                }
            }
        }
    }

    /// Runs the remote command once and expects Podman's answer to a ping. Tells apart a server
    /// that works from one without Podman, or one whose Podman does not listen.
    fn probe(&self) -> Result<(), SshProblem> {
        self.askpass.reset();
        let mut child = self.channel()?;
        let stderr = child.stderr.take().map(collect);
        let answer = child.stdout.take().map(collect);
        let mut stdin = child.stdin.take();
        if let Some(stdin) = &mut stdin {
            // If this fails, OpenSSH has ended, and says why.
            drop(stdin.write_all(b"GET /_ping HTTP/1.1\r\nHost: d\r\nConnection: close\r\n\r\n"));
        }
        let answer = answer.and_then(|answer| answer.recv_timeout(LOGIN_TIMEOUT).ok());
        drop(stdin);
        end(&mut child);
        let Some(answer) = answer else {
            return Err(self.askpass.problem().unwrap_or_else(|| {
                SshProblem::Failed("Podman on the server did not answer in time".into())
            }));
        };
        let status = answer
            .strip_prefix("HTTP/1.")
            .and_then(|rest| rest.split(' ').nth(1));
        if status == Some("200") {
            return Ok(());
        }
        let stderr = stderr.map(received).unwrap_or_default();
        // The shared login is already there, so this is about Podman, not about OpenSSH.
        if cfg!(unix) {
            return Err(SshProblem::Failed(format!(
                "the server is there, but its Podman does not answer: {}",
                match SshProblem::from_stderr(&stderr, SshAuth::Key, false) {
                    SshProblem::Failed(said) | SshProblem::KeyRejected(said) => said,
                    other => other.to_string(),
                }
            )));
        }
        Err(self.problem(&stderr))
    }

    /// A new `podman system dial-stdio` on the server.
    fn channel(&self) -> Result<Child, SshProblem> {
        self.log_in()?;
        self.command()
            .args(["-o", "ControlMaster=no", "--"])
            .arg(self.connection.destination())
            .arg(REMOTE_COMMAND)
            .spawn()
            .map_err(|e| no_ssh(&e))
    }

    fn serve(&self, mut conn: Conn) -> io::Result<()> {
        let head = if self.connection.read_only {
            match read_only_head(&mut conn)? {
                Ok(head) => Some(head),
                Err(refusal) => return conn.write_all(refusal.as_bytes()),
            }
        } else {
            None
        };
        let mut child = match self.channel() {
            Ok(child) => child,
            Err(problem) => {
                let message = format!("SSH engine {}: {problem}", self.connection.name);
                return conn.write_all(answer("502 Bad Gateway", &message).as_bytes());
            }
        };
        let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        // Read, so that OpenSSH never waits for someone to take its messages.
        let _stderr = child.stderr.take().map(collect);
        let number = self.next_channel.fetch_add(1, Ordering::Relaxed);
        lock(&self.channels).insert(number, child);
        // The tunnel may have closed all channels just before this one was listed.
        if self.stop.load(Ordering::Relaxed) {
            self.finish(number);
            return Ok(());
        }
        let result = (|| {
            let mut requests = conn.try_clone()?;
            let only_head = head.is_some();
            if let Some(head) = head {
                stdin.write_all(&head)?;
                stdin.flush()?;
            }
            thread::Builder::new()
                .name("skie-ssh-send".into())
                .spawn(move || {
                    // Either side going away ends this, and dropping `stdin` tells the server.
                    if only_head {
                        // A second request on the same connection never reaches the server.
                        drop(io::copy(&mut requests, &mut io::sink()));
                        drop(stdin);
                    } else {
                        drop(pass_on(&mut requests, &mut stdin));
                    }
                })?;
            pass_on(&mut stdout, &mut conn)
        })();
        drop(conn.shutdown(Shutdown::Both));
        self.finish(number);
        result
    }

    fn finish(&self, number: u64) {
        let child = lock(&self.channels).remove(&number);
        if let Some(mut child) = child {
            end(&mut child);
        }
    }
}

/// Copies as the bytes arrive, so that a followed log is not held back.
///
/// Not `io::copy`: from a socket to a pipe, that is `splice` on Linux, which keeps the pipe locked
/// while it waits for more. OpenSSH could then not read what is in the pipe already.
fn pass_on(from: &mut impl Read, to: &mut impl io::Write) -> io::Result<()> {
    let mut buffer = vec![0_u8; 32 * 1024];
    loop {
        let count = match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(count) => count,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        to.write_all(buffer.get(..count).unwrap_or_default())?;
    }
}

/// Reads one request head and makes it the only one of its connection, or says why it is refused.
fn read_only_head(conn: &mut impl Read) -> io::Result<Result<Vec<u8>, String>> {
    let mut raw = Vec::new();
    let mut buffer = [0_u8; 4096];
    let end = loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if raw.len() > MAX_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let count = conn.read(&mut buffer)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        raw.extend_from_slice(buffer.get(..count).unwrap_or_default());
    };
    let Ok(head) = std::str::from_utf8(raw.get(..end).unwrap_or_default()) else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let mut lines = head.split("\r\n");
    let request = lines.next().unwrap_or_default();
    if !(request.starts_with("GET /") || request.starts_with("HEAD /")) {
        return Ok(Err(answer(
            "403 Forbidden",
            "This SSH engine is read-only. Allow changes in its connection settings.",
        )));
    }
    let mut only = format!("{request}\r\n");
    for line in lines {
        let name = line.split(':').next().unwrap_or_default().trim();
        // Without these, no body, second request or other protocol can follow.
        if ![
            "connection",
            "upgrade",
            "content-length",
            "transfer-encoding",
        ]
        .iter()
        .any(|header| name.eq_ignore_ascii_case(header))
        {
            only.push_str(line);
            only.push_str("\r\n");
        }
    }
    only.push_str("Connection: close\r\n\r\n");
    Ok(Ok(only.into_bytes()))
}

/// An answer in the form Podman gives its errors.
fn answer(status: &str, message: &str) -> String {
    let body = serde_json::json!({ "message": message }).to_string();
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// What `~/.ssh/config` makes of the destination; empty if OpenSSH cannot tell.
fn resolve(programs: &Programs, connection: &SshConnection) -> String {
    let mut command = Command::new(&programs.ssh);
    command
        .arg("-G")
        .args(connection.options())
        .arg("--")
        .arg(connection.destination())
        .stdin(Stdio::null());
    process::no_console(&mut command);
    command
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default()
}

/// Reads everything on its own thread, so that waiting for it can be given up.
fn collect(mut from: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        drop(from.read_to_end(&mut bytes));
        drop(send.send(String::from_utf8_lossy(&bytes).into_owned()));
    });
    receive
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "nothing is left to receive afterwards"
)]
fn received(from: mpsc::Receiver<String>) -> String {
    from.recv_timeout(STDERR_TIMEOUT).unwrap_or_default()
}

/// Ends a child and collects it, so that none is left behind.
fn end(child: &mut Child) {
    drop(child.kill());
    drop(child.wait());
}

fn closed() -> SshProblem {
    SshProblem::Failed("the connection was closed".into())
}

fn failed(error: impl fmt::Display) -> SshProblem {
    SshProblem::Failed(error.to_string())
}

fn no_ssh(error: &io::Error) -> SshProblem {
    if error.kind() == io::ErrorKind::NotFound {
        SshProblem::Failed("the OpenSSH client (ssh) is not installed".into())
    } else {
        failed(error)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::{Client, Error, ssh::tests::connection};

    /// Stands in for OpenSSH: logs in if `$login` allows it, and answers each request on a channel
    /// with `[]`. Whatever is sent is kept in `requests`.
    const FAKE: &str = r#"#!/bin/sh
dir=$(dirname "$0")
case " $* " in
  *" -G "*) echo "hostname 10.0.0.7"; exit 0 ;;
esac
echo "$*" >> "$dir/calls"
while [ $# -gt 0 ]; do
  case "$1" in
    -S) control=$2; shift ;;
    ControlMaster=yes) master=1 ;;
  esac
  shift
done
if [ -n "$master" ]; then
  . "$dir/login"
  : > "$control"
  exec cat
fi
cr=$(printf '\r')
while IFS= read -r line; do
  echo "$line" >> "$dir/requests"
  [ "$line" = "$cr" ] && break
done
. "$dir/channel"
"#;

    struct Fake(tempfile::TempDir);

    impl Fake {
        fn new(login: &str, channel: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let ssh = dir.path().join("ssh");
            std::fs::write(&ssh, FAKE).unwrap();
            std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(dir.path().join("login"), login).unwrap();
            std::fs::write(dir.path().join("channel"), channel).unwrap();
            Self(dir)
        }

        fn working() -> Self {
            Self::new("", ANSWER)
        }

        fn open(&self, connection: SshConnection) -> Result<Tunnel, SshProblem> {
            Tunnel::open(
                connection,
                Login::default(),
                Programs {
                    ssh: self.0.path().join("ssh"),
                    askpass: PathBuf::from("/nonexistent"),
                },
            )
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.0.path().join(name)).unwrap_or_default()
        }
    }

    const ANSWER: &str = "printf 'HTTP/1.1 200 OK\\r\\nContent-Length: 2\\r\\n\\r\\n[]'\n";

    #[test]
    fn requests_share_one_login_and_reach_the_server() {
        let fake = Fake::working();
        let client = Client::through(fake.open(connection()).unwrap());
        assert!(client.containers().unwrap().is_empty());
        assert!(client.images().unwrap().is_empty());
        assert_eq!(client.remote().unwrap().name, "build box");
        assert_eq!(fake.read("calls").matches("ControlMaster=yes").count(), 1);
        assert!(fake.read("requests").contains("/libpod/containers/json"));
    }

    #[test]
    fn a_read_only_engine_never_sees_a_change() {
        let fake = Fake::working();
        let client = Client::through(
            fake.open(SshConnection {
                read_only: true,
                ..connection()
            })
            .unwrap(),
        );
        assert!(client.containers().unwrap().is_empty());
        for refused in [
            client.start_container("web").unwrap_err(),
            client.exec_start("exec", 80, 24).map(drop).unwrap_err(),
        ] {
            let Error::Api { status, message } = refused else {
                panic!("expected a refusal, got {refused:?}");
            };
            assert_eq!(status, 403);
            assert!(message.contains("read-only"), "{message}");
        }
        assert!(!fake.read("requests").contains("POST"));
    }

    #[test]
    fn nothing_can_follow_a_read_only_request() {
        let raw = b"GET /a HTTP/1.1\r\nHost: d\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\
            Content-Length: 40\r\n\r\nPOST /containers/x/stop HTTP/1.1\r\n\r\n";
        let head = read_only_head(&mut raw.as_slice()).unwrap().unwrap();
        assert_eq!(
            String::from_utf8(head).unwrap(),
            "GET /a HTTP/1.1\r\nHost: d\r\nConnection: close\r\n\r\n"
        );
        for method in ["POST", "DELETE", "PUT", "get"] {
            let raw = format!("{method} /a HTTP/1.1\r\n\r\n");
            let refusal = read_only_head(&mut raw.as_bytes()).unwrap().unwrap_err();
            assert!(refusal.starts_with("HTTP/1.1 403"), "{method}");
        }
        assert!(read_only_head(&mut b"GET /a".as_slice()).is_err());
    }

    #[test]
    fn what_a_killed_skie_left_is_removed() {
        let parent = tempfile::tempdir_in("/tmp").unwrap();
        let folder = |name: &str| {
            let folder = parent.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            folder
        };
        let bind = |folder: &Path| {
            Listener::bind(transport::private_endpoint(folder, "ask").unwrap()).unwrap()
        };
        let (dead, alive) = (folder("skie-ssh-dead"), folder("skie-ssh-alive"));
        let (new, other) = (folder("skie-ssh-new"), folder("other"));
        let _listening = bind(&alive);
        // Unlike Skie's own, this one leaves its file behind when it is dropped.
        for gone in [&dead, &other] {
            let socket = transport::private_endpoint(gone, "ask").unwrap();
            drop(std::os::unix::net::UnixListener::bind(socket).unwrap());
        }
        sweep(parent.path(), Duration::from_secs(3600));
        assert!(dead.exists(), "it may only just be starting");
        // A program that another test is starting can hold on to the socket for an instant.
        let started = Instant::now();
        while dead.exists() && started.elapsed() < Duration::from_secs(10) {
            sweep(parent.path(), Duration::ZERO);
            thread::sleep(POLL);
        }
        assert!(!dead.exists());
        assert!(alive.exists() && new.exists() && other.exists());
    }

    #[test]
    fn closing_ends_it_for_everyone() {
        let fake = Fake::working();
        let client = Client::through(fake.open(connection()).unwrap());
        let other = client.clone();
        let folder = client.socket().parent().unwrap().to_path_buf();
        assert!(other.containers().is_ok() && folder.exists());
        client.close();
        assert!(!folder.exists());
        assert!(other.containers().is_err());
        assert_eq!(fake.read("calls").matches("ControlMaster=yes").count(), 1);
    }

    #[test]
    fn a_failed_login_says_why() {
        let refused = "echo 'podman@h: Permission denied (publickey).' >&2; exit 255";
        assert!(matches!(
            Fake::new(refused, "").open(connection()),
            Err(SshProblem::KeyRejected(_))
        ));
        let unreachable = "echo 'ssh: connect to host h port 22: Connection refused' >&2; exit 255";
        assert_eq!(
            Fake::new(unreachable, "").open(connection()).unwrap_err(),
            SshProblem::Failed("ssh: connect to host h port 22: Connection refused".into())
        );
    }

    #[test]
    fn a_server_without_podman_is_told_apart() {
        let fake = Fake::new("", "echo 'sh: podman: command not found' >&2; exit 127");
        let problem = fake.open(connection()).unwrap_err().to_string();
        assert!(problem.contains("its Podman does not answer"), "{problem}");
        assert!(problem.contains("command not found"), "{problem}");
    }

    #[test]
    fn closing_removes_the_sockets_and_ends_a_running_stream() {
        let stream = "printf 'HTTP/1.1 200 OK\\r\\n\\r\\n{}\\n'\ngrep -q _ping \"$dir/requests\" && : > \"$dir/requests\" && exit 0\nexec sleep 60\n";
        let fake = Fake::new("", stream);
        let tunnel = fake.open(connection()).unwrap();
        let dir = tunnel.inner.dir.path().to_path_buf();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "only this user may reach the socket");
        let mut conn = transport::connect(tunnel.endpoint()).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        conn.write_all(b"GET /events HTTP/1.1\r\n\r\n").unwrap();
        let mut first = [0_u8; 15];
        conn.read_exact(&mut first).unwrap();
        assert_eq!(&first, b"HTTP/1.1 200 OK");

        let started = Instant::now();
        drop(tunnel);
        conn.read_to_end(&mut Vec::new()).unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        while dir.exists() && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(POLL);
        }
        assert!(!dir.exists());
    }

    #[test]
    fn a_lost_login_is_made_again() {
        let fake = Fake::working();
        let tunnel = fake.open(connection()).unwrap();
        if let Some(master) = lock(&tunnel.inner.master).as_mut() {
            end(master);
        }
        let client = Client::through(tunnel);
        assert!(client.containers().unwrap().is_empty());
        assert_eq!(fake.read("calls").matches("ControlMaster=yes").count(), 2);
    }
}
