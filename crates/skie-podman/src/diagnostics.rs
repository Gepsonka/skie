//! Finds out why Podman cannot be reached: tries every step of the way to the engine and keeps
//! what each one said, where the ordinary connection code only needs the first that works.

use std::{
    fs::File,
    io::{self, Read as _, Seek as _, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    Client, Error,
    machine::{self, Machine},
    transport,
};

/// A healthy engine answers a ping in milliseconds, even on a busy machine.
const PING_TIMEOUT: Duration = Duration::from_secs(5);
/// How much of the end of a log to read, and how many lines of that to keep.
const LOG_BYTES: u64 = 64 * 1024;
const LOG_LINES: usize = 60;

/// What happened at one place where the Podman API could be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointState {
    /// Podman answered, after this long.
    Answers(Duration),
    /// There is no socket (or pipe) at this path.
    Missing,
    /// The socket is there, but nothing listens on it: left over from a service or a machine that
    /// has stopped.
    NotListening,
    /// This user may not open it.
    Denied,
    /// Something accepted the connection but did not reply.
    Silent,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub path: PathBuf,
    pub state: EndpointState,
}

impl Endpoint {
    #[must_use]
    pub const fn answers(&self) -> bool {
        matches!(self.state, EndpointState::Answers(_))
    }
}

/// The end of a log file. Lines may contain terminal escape sequences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTail {
    pub path: PathBuf,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Diagnosis {
    /// The `podman` program, if there is one.
    pub podman: Option<PathBuf>,
    /// What `podman --version` said; `None` without the program.
    pub version: Option<Result<String, String>>,
    /// `None` without the program, or where Podman needs no machine.
    pub machines: Option<Result<Vec<Machine>, String>>,
    /// Everywhere Skie looks for the engine, in that order.
    pub endpoints: Vec<Endpoint>,
    /// The default machine's own logs, where they are files on this computer (macOS).
    pub logs: Vec<LogTail>,
}

impl Diagnosis {
    /// The machine Skie connects to.
    #[must_use]
    pub fn machine(&self) -> Option<&Machine> {
        let machines = self.machines.as_ref()?.as_ref().ok()?;
        machine::default_machine(machines)
    }

    #[must_use]
    pub fn answers(&self) -> bool {
        self.endpoints.iter().any(Endpoint::answers)
    }
}

/// Tries everything. Blocks for as long as the slowest step takes to answer or time out.
/// `socket` is the engine address from the settings, if one is set.
#[must_use]
pub fn diagnose(socket: Option<PathBuf>) -> Diagnosis {
    let podman = machine::find_podman();
    let ask = podman.is_some();
    let version = ask.then(|| machine::podman_version().map_err(|e| e.to_string()));
    let machines = (ask && machine::machines_supported())
        .then(|| machine::list_machines().map_err(|e| e.to_string()));
    let known = match &machines {
        Some(Ok(machines)) => machines.as_slice(),
        _ => &[],
    };
    let logs = machine::default_machine(known)
        .map(machine_logs)
        .unwrap_or_default();
    let endpoints = socket
        .map_or_else(|| machine::socket_candidates(known), |path| vec![path])
        .into_iter()
        .map(|path| Endpoint {
            state: check(&path, PING_TIMEOUT),
            path,
        })
        .collect();
    Diagnosis {
        podman,
        version,
        machines,
        endpoints,
        logs,
    }
}

fn check(path: &Path, timeout: Duration) -> EndpointState {
    let started = Instant::now();
    let error = match Client::new(path).ping_within(timeout) {
        Ok(()) => return EndpointState::Answers(started.elapsed()),
        Err(e) => e,
    };
    match &error {
        Error::Connect { source, .. } => match source.kind() {
            io::ErrorKind::NotFound => EndpointState::Missing,
            io::ErrorKind::ConnectionRefused => EndpointState::NotListening,
            io::ErrorKind::PermissionDenied => EndpointState::Denied,
            _ if !transport::endpoint_exists(path) => EndpointState::Missing,
            _ => EndpointState::Failed(source.to_string()),
        },
        // What a read timeout is called depends on the platform.
        Error::Io(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            EndpointState::Silent
        }
        _ => EndpointState::Failed(error.to_string()),
    }
}

/// On macOS, the machine's console and network helper write logs next to its API socket.
fn machine_logs(machine: &Machine) -> Vec<LogTail> {
    let Some(dir) = machine.socket.as_deref().and_then(Path::parent) else {
        return Vec::new();
    };
    [format!("{}.log", machine.name), "gvproxy.log".to_owned()]
        .into_iter()
        .filter_map(|name| tail(&dir.join(name)).ok())
        .filter(|log| !log.lines.is_empty())
        .collect()
}

fn tail(path: &Path) -> io::Result<LogTail> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(LOG_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut raw = Vec::new();
    file.take(LOG_BYTES).read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let mut lines: Vec<String> = text
        .lines()
        // The first line is probably cut in half.
        .skip(usize::from(start > 0))
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect();
    lines.drain(..lines.len().saturating_sub(LOG_LINES));
    Ok(LogTail {
        path: path.to_path_buf(),
        lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, reply, serve};

    #[test]
    fn an_engine_that_answers() {
        let (client, server) = serve("diag-ok", vec![ok("OK")]);
        assert!(matches!(
            check(client.socket(), PING_TIMEOUT),
            EndpointState::Answers(_)
        ));
        assert!(server.join().unwrap()[0].contains("/libpod/_ping"));
    }

    #[test]
    fn an_engine_that_reports_an_error() {
        let body = r#"{"message":"database is locked"}"#;
        let (client, _server) = serve("diag-500", vec![reply(500, "Error", body)]);
        let EndpointState::Failed(message) = check(client.socket(), PING_TIMEOUT) else {
            panic!("expected a failure");
        };
        assert!(message.contains("database is locked"), "{message}");
    }

    #[test]
    fn nothing_at_the_path() {
        let path = transport::test_endpoint("diag-none");
        assert_eq!(check(&path, PING_TIMEOUT), EndpointState::Missing);
    }

    /// A stopped machine leaves its socket file behind.
    #[cfg(unix)]
    #[test]
    fn a_socket_nobody_listens_on() {
        let path = transport::test_endpoint("diag-stale");
        drop(transport::Listener::bind(&path).unwrap());
        assert!(path.exists());
        assert_eq!(check(&path, PING_TIMEOUT), EndpointState::NotListening);
        transport::remove_test_endpoint(&path);
    }

    #[test]
    fn an_engine_that_hangs() {
        let path = transport::test_endpoint("diag-hang");
        let listener = transport::Listener::bind(&path).unwrap();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let conn = listener.accept();
            let _ = wait.recv();
            drop(conn);
        });
        assert_eq!(
            check(&path, Duration::from_millis(200)),
            EndpointState::Silent
        );
        drop(done);
        server.join().unwrap();
        transport::remove_test_endpoint(&path);
    }

    #[test]
    fn logs_are_cut_to_their_end() {
        let dir = std::env::temp_dir().join(format!("skie-diag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = (0..20_000).fold(String::new(), |text, n| text + &format!("line {n}\n\n"));
        std::fs::write(dir.join("m.log"), text).unwrap();
        std::fs::write(dir.join("gvproxy.log"), "").unwrap();
        let machine = Machine {
            name: "m".into(),
            socket: Some(dir.join("m-api.sock")),
            ..Machine::default()
        };
        let logs = machine_logs(&machine);
        assert_eq!(logs.len(), 1, "empty logs are left out");
        assert_eq!(logs[0].lines.len(), LOG_LINES);
        assert_eq!(logs[0].lines.last().unwrap(), "line 19999");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
