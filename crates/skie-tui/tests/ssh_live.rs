//! SSH engines against a real OpenSSH server: a throwaway container that passes the local Podman
//! on. Uses its own `known_hosts`, never the user's. Run with:
//! `cargo test -p skie-tui --test ssh_live -- --ignored`
//!
//! It lives here because OpenSSH runs the `skie-tui` program to ask for passwords.

#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::tests_outside_test_module,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]

use std::{
    fs,
    io::Read as _,
    net::TcpStream,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant},
};

use skie_podman::{
    Client, Error, LogOptions, Programs, Remote, SshAuth, SshConnection, SshProblem,
    events::Next,
    machine,
    registry::{MemoryStore, SecretStore as _},
};

const SETUP: &str = "apk add -q openssh-server openssh-sftp-server socat >/dev/null \
    && ssh-keygen -A >/dev/null && adduser -D pod && echo 'pod:s3cret \"word' | chpasswd \
    && mkdir -p /home/pod/.ssh && cat /keys/*.pub > /home/pod/.ssh/authorized_keys \
    && chown -R pod /home/pod/.ssh && chmod 700 /home/pod/.ssh && chmod 600 /home/pod/.ssh/authorized_keys \
    && printf '#!/bin/sh\\nexec socat -t 0.01 - UNIX-CONNECT:/podman.sock\\n' > /usr/bin/podman \
    && chmod 755 /usr/bin/podman && chmod 666 /podman.sock; exec /usr/sbin/sshd -D -o PerSourcePenalties=no";

fn podman(args: &[&str]) -> String {
    let out = Command::new(machine::find_podman().expect("podman"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "podman {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn unique(tag: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    format!("skie-live-{tag}-{}-{count}", std::process::id())
}

/// An `ssh` that keeps its known servers in `dir` and reads no user configuration.
fn isolated_ssh(dir: &Path) -> Programs {
    let ssh = dir.join("ssh");
    fs::write(
        &ssh,
        format!(
            "#!/bin/sh\nexec ssh -F /dev/null -o UserKnownHostsFile='{}' \"$@\"\n",
            dir.join("known_hosts").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    Programs {
        ssh,
        askpass: PathBuf::from(env!("CARGO_BIN_EXE_skie-tui")),
    }
}

struct Server {
    name: String,
    dir: tempfile::TempDir,
    port: u16,
}

impl Server {
    fn start() -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        for (key, passphrase) in [("plain", ""), ("locked", "open sesame")] {
            let status = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", passphrase, "-f"])
                .arg(dir.path().join(key))
                .status()
                .unwrap();
            assert!(status.success(), "ssh-keygen failed");
        }
        let keys: String = ["plain", "locked"]
            .iter()
            .map(|key| fs::read_to_string(dir.path().join(format!("{key}.pub"))).unwrap())
            .collect();
        let name = unique("sshd");
        let socket = podman(&["info", "--format", "{{.Host.RemoteSocket.Path}}"]);
        let socket = socket.trim_start_matches("unix://");
        podman(&[
            "run",
            "-d",
            "--name",
            &name,
            "--security-opt",
            "label=disable",
            "-p",
            "127.0.0.1::22",
            "-v",
            &format!("{socket}:/podman.sock"),
            "-e",
            &format!("KEYS={keys}"),
            "docker.io/library/alpine:latest",
            "sh",
            "-c",
            &format!("mkdir /keys && echo \"$KEYS\" > /keys/all.pub && {SETUP}"),
        ]);
        let port = podman(&["port", &name, "22"]);
        let port = port.rsplit(':').next().unwrap().parse().unwrap();
        let server = Self { name, dir, port };
        let started = Instant::now();
        while !greets(server.port) {
            assert!(started.elapsed() < Duration::from_secs(40), "no sshd");
            sleep(Duration::from_millis(300));
        }
        server
    }

    fn programs(&self) -> Programs {
        isolated_ssh(self.dir.path())
    }

    fn remote(&self, auth: SshAuth, key: Option<&str>, store: &Arc<MemoryStore>) -> Remote {
        let store = Arc::<MemoryStore>::clone(store);
        Remote::new(
            SshConnection {
                name: "live".into(),
                host: "127.0.0.1".into(),
                user: "pod".into(),
                port: self.port,
                auth,
                identity_file: key.map(|key| self.dir.path().join(key)),
                read_only: false,
            },
            store,
            self.programs(),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        podman(&["rm", "-f", "-t", "0", &self.name]);
    }
}

struct Container(String);

impl Drop for Container {
    fn drop(&mut self) {
        podman(&["rm", "-f", "-i", "-t", "0", &self.0]);
    }
}

fn greets(port: u16) -> bool {
    let Ok(mut conn) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let mut banner = [0_u8; 4];
    conn.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    conn.read_exact(&mut banner).is_ok() && &banner == b"SSH-"
}

fn problem(result: Result<Client, Error>) -> SshProblem {
    match result {
        Err(Error::Ssh { problem, .. }) => problem,
        other => panic!("expected an SSH problem, got {other:?}"),
    }
}

/// OpenSSH processes that use the sockets of this client.
fn processes(directory: &Path) -> usize {
    let out = Command::new("ps").args(["-axww", "-o", "args="]).output();
    String::from_utf8_lossy(&out.unwrap().stdout)
        .lines()
        .filter(|line| line.contains(directory.to_str().unwrap()))
        .count()
}

#[test]
#[ignore = "needs a running Podman and the network"]
fn every_way_to_log_in_and_everything_live() {
    let server = Server::start();
    let store = Arc::new(MemoryStore::default());

    // An unknown server is trusted by its fingerprint, once for all logins.
    let mut key = server.remote(SshAuth::Key, Some("plain"), &store);
    let SshProblem::UnknownHost { host, fingerprint } = problem(key.connect()) else {
        panic!("the server should be unknown");
    };
    assert!(host.contains("127.0.0.1"), "{host}");
    assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
    key.trust(fingerprint);
    let client = key.connect().unwrap();
    client.ping().unwrap();

    // A key with a passphrase.
    let mut locked = server.remote(SshAuth::Key, Some("locked"), &store);
    assert_eq!(problem(locked.connect()), SshProblem::PassphraseNeeded);
    locked.answer("wrong".into(), true);
    assert_eq!(problem(locked.connect()), SshProblem::PassphraseRejected);
    locked.answer("open sesame".into(), false);
    locked.connect().unwrap().ping().unwrap();

    // A password, remembered after it has worked.
    let mut password = server.remote(SshAuth::Password, None, &store);
    let account = password.connection().keychain_account();
    assert_eq!(problem(password.connect()), SshProblem::PasswordNeeded);
    password.answer("wrong".into(), true);
    assert_eq!(problem(password.connect()), SshProblem::PasswordRejected);
    assert_eq!(store.get(&account).unwrap(), None);
    password.answer("s3cret \"word".into(), true);
    password.connect().unwrap().ping().unwrap();
    let mut again = server.remote(SshAuth::Password, None, &store);
    again.connect().unwrap().ping().unwrap();

    live_streams(&client);
    leaves_nothing(client);
}

/// The Podman machine has a server and a real `podman system dial-stdio`.
#[test]
#[ignore = "needs a running Podman machine"]
fn a_podman_machine_works_as_an_ssh_engine() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let about = podman(&[
        "machine",
        "inspect",
        "--format",
        "{{.SSHConfig.Port}} {{.SSHConfig.RemoteUsername}} {{.SSHConfig.IdentityPath}}",
    ]);
    let mut about = about.splitn(3, ' ');
    let mut next = || about.next().unwrap().to_owned();
    let mut remote = Remote::new(
        SshConnection {
            name: "machine".into(),
            host: "127.0.0.1".into(),
            port: next().parse().unwrap(),
            user: next(),
            auth: SshAuth::Key,
            identity_file: Some(next().into()),
            read_only: false,
        },
        Arc::new(MemoryStore::default()),
        isolated_ssh(dir.path()),
    );
    let SshProblem::UnknownHost { fingerprint, .. } = problem(remote.connect()) else {
        panic!("the server should be unknown");
    };
    remote.trust(fingerprint);
    let client = remote.connect().unwrap();
    live_streams(&client);
    leaves_nothing(client);
}

fn leaves_nothing(client: Client) {
    let directory = client.socket().parent().unwrap().to_path_buf();
    assert!(processes(&directory) >= 1, "the login is shared");
    drop(client);
    let dropped = Instant::now();
    while processes(&directory) > 0 || directory.exists() {
        assert!(
            dropped.elapsed() < Duration::from_secs(10),
            "left behind: {} processes",
            processes(&directory)
        );
        sleep(Duration::from_millis(100));
    }
}

/// Events, followed logs and a shell, all at once, and nothing left running when they are closed.
fn live_streams(client: &Client) {
    let directory = client.socket().parent().unwrap().to_path_buf();
    let idle = processes(&directory);
    let mut events = client.events().unwrap();
    let name = unique("ssh");
    let _container = Container(name.clone());
    podman(&[
        "run",
        "-d",
        "--name",
        &name,
        "docker.io/library/alpine:latest",
        "sh",
        "-c",
        "while true; do echo tick; sleep 0.2; done",
    ]);
    let started = Instant::now();
    loop {
        assert!(started.elapsed() < Duration::from_secs(20), "no event");
        if let Next::Event(event) = events.next_event().unwrap()
            && format!("{event:?}").contains(&name)
        {
            break;
        }
    }
    let mut logs = client
        .stream_logs(
            &name,
            &LogOptions {
                follow: true,
                ..LogOptions::default()
            },
        )
        .unwrap();
    let mut seen = String::new();
    while seen.matches("tick").count() < 5 {
        let chunk = logs.read_chunk().unwrap().expect("the log ended");
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    let round_trip = Instant::now();
    for _ in 0..10 {
        client.ping().unwrap();
    }
    assert!(
        round_trip.elapsed() < Duration::from_secs(5),
        "each request logs in again: {:?}",
        round_trip.elapsed()
    );
    drop(logs);
    drop(events);
    let closed = Instant::now();
    while processes(&directory) > idle {
        assert!(
            closed.elapsed() < Duration::from_secs(15),
            "closed streams keep {} processes",
            processes(&directory) - idle
        );
        sleep(Duration::from_millis(100));
    }
    client.remove_container(&name, true).unwrap();
}
