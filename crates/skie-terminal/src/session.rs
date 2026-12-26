//! A live session inside a container: a shell of its own, or the main process.
//!
//! It is a hijacked libpod connection plus the threads that pump bytes in and out of it. A program
//! on this computer, such as `kubectl exec`, gets a pseudo-terminal instead of the connection.
//! Everything here is blocking-thread based and GPUI-free.

use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::Duration,
};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use skie_podman::{CancelHandle, Client, ExecSpec, LogOptions};

/// Starts bash when the image has it, plain `sh` otherwise.
pub const SHELL_SCRIPT: &str =
    "if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Bytes the process wrote to the TTY.
    Output(Vec<u8>),
    /// Bytes it wrote before this session. A question to the terminal in them is long over, so an
    /// answer would only be typed into the process.
    Replay(Vec<u8>),
    /// The process exited (`Some(code)`) or the connection was lost (`None`).
    Closed(Option<i32>),
}

/// How much of what the main process wrote before is shown when attaching to it.
const REPLAY_LINES: u32 = 200;
/// How often, and how long apart, to look for the exit code of a main process that hung up. Podman
/// takes a moment to notice that it ended.
const EXIT_CHECKS: usize = 10;
const EXIT_CHECK_EVERY: Duration = Duration::from_millis(100);

/// A program on this computer that wants a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<String>,
}

/// Our end of a program's terminal; `None` once the program has ended.
type Master = Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>;

/// What a session talks to.
#[derive(Clone)]
enum Target {
    /// A shell of its own, by the id of its exec.
    Shell(Client, String),
    /// The main process of the container with this id.
    Main(Client, String),
    /// A program on this computer.
    Program(Master),
}

/// What ends the session.
enum Cancel {
    Connection(CancelHandle),
    Program(Box<dyn ChildKiller + Send + Sync>),
}

impl Cancel {
    fn cancel(&mut self) {
        match self {
            Self::Connection(handle) => handle.cancel(),
            // An error means that it has ended already.
            Self::Program(program) => drop(program.kill()),
        }
    }
}

impl Target {
    /// A size that cannot be set is not worth more than a wrongly wrapped line.
    fn resize(&self, cols: u16, rows: u16) {
        match self {
            Self::Shell(client, exec) => drop(client.exec_resize(exec, cols, rows)),
            Self::Main(client, container) => drop(client.container_resize(container, cols, rows)),
            Self::Program(master) => {
                let master = master.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(master) = master.as_ref() {
                    drop(master.resize(pty_size(cols, rows)));
                }
            }
        }
    }

    /// How the process ended, or `None` if only the connection did.
    fn exit_code(&self) -> Option<i32> {
        match self {
            Self::Shell(client, exec) => client
                .exec_inspect(exec)
                .ok()
                .filter(|state| !state.running)
                .map(|state| state.exit_code),
            Self::Main(client, container) => (0..EXIT_CHECKS).find_map(|check| {
                if check > 0 {
                    thread::sleep(EXIT_CHECK_EVERY);
                }
                client.container_exit_code(container).ok().flatten()
            }),
            // The thread that waits for the program says it.
            Self::Program(_) => None,
        }
    }
}

const fn pty_size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Handle to a running session. Dropping it closes the connection. That hangs up a shell, and
/// leaves a container's main process running.
pub struct Session {
    target: Target,
    input: mpsc::Sender<Vec<u8>>,
    /// Taken when the session is closed.
    cancel: Mutex<Option<Cancel>>,
}

impl Session {
    /// Creates the exec and attaches to it. Blocks on the engine, so call it off the UI thread.
    /// Output and the closing notice arrive on the returned receiver.
    ///
    /// # Errors
    ///
    /// Fails if the engine refuses to create the exec (for example, the container is not
    /// running) or the attach request to start it fails.
    pub fn start(
        client: &Client,
        container: &str,
        cols: u16,
        rows: u16,
    ) -> skie_podman::Result<(Self, UnboundedReceiver<SessionEvent>)> {
        let spec = ExecSpec {
            cmd: vec!["/bin/sh".into(), "-c".into(), SHELL_SCRIPT.into()],
            env: vec!["TERM=xterm-256color".into(), "COLORTERM=truecolor".into()],
            tty: true,
        };
        let exec_id = client.exec_create(container, &spec)?;
        let conn = client.exec_start(&exec_id, cols, rows)?;
        let (events, receiver) = unbounded();
        let target = Target::Shell(client.clone(), exec_id);
        let exit = target.clone();
        let input = pump(conn.reader, conn.writer, events, move || exit.exit_code());
        Ok((
            Self::new(target, input, Cancel::Connection(conn.cancel)),
            receiver,
        ))
    }

    /// Attaches to the container's main process, which must have a TTY. The end of its log comes
    /// first, as [`SessionEvent::Replay`]. Blocks on the engine like [`Session::start`].
    ///
    /// # Errors
    ///
    /// Fails if the engine refuses, for example because the container is not running.
    pub fn attach(
        client: &Client,
        container: &str,
        cols: u16,
        rows: u16,
    ) -> skie_podman::Result<(Self, UnboundedReceiver<SessionEvent>)> {
        let target = Target::Main(client.clone(), container.to_owned());
        // Before reading the log, so that nothing written in between is lost.
        let conn = client.attach(container)?;
        let (events, receiver) = unbounded();
        let options = LogOptions {
            tail: Some(REPLAY_LINES),
            ..LogOptions::default()
        };
        // A container may keep no log at all, which is no reason not to attach.
        if let Ok(mut log) = client.stream_logs(container, &options) {
            while let Ok(Some(bytes)) = log.read_chunk() {
                let _ = events.unbounded_send(SessionEvent::Replay(bytes));
            }
        }
        // Full-screen programs draw themselves again when the size changes.
        target.resize(cols, rows);
        let exit = target.clone();
        let input = pump(conn.reader, conn.writer, events, move || exit.exit_code());
        Ok((
            Self::new(target, input, Cancel::Connection(conn.cancel)),
            receiver,
        ))
    }

    /// Starts a program on this computer in a terminal of its own.
    ///
    /// # Errors
    ///
    /// Fails if there is no terminal to be had, or the program does not start.
    pub fn program(
        program: &Program,
        cols: u16,
        rows: u16,
    ) -> Result<(Self, UnboundedReceiver<SessionEvent>), String> {
        let pty = native_pty_system()
            .openpty(pty_size(cols, rows))
            .map_err(|e| e.to_string())?;
        let mut command = CommandBuilder::new(&program.path);
        command.args(&program.args);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        let mut child = pty
            .slave
            .spawn_command(command)
            .map_err(|e| e.to_string())?;
        // Reading ends once nobody has the other end any more.
        drop(pty.slave);
        let killer = child.clone_killer();
        let ends = pty
            .master
            .try_clone_reader()
            .and_then(|reader| Ok((reader, pty.master.take_writer()?)));
        let (reader, writer) = match ends {
            Ok(ends) => ends,
            Err(e) => {
                drop(child.kill());
                drop(child.wait());
                return Err(e.to_string());
            }
        };
        let master: Master = Arc::new(Mutex::new(Some(pty.master)));
        let (code, exit) = mpsc::channel();
        let ended = Arc::clone(&master);
        thread::spawn(move || {
            let status = child.wait();
            // On Windows, this is what ends the output.
            drop(ended.lock().unwrap_or_else(PoisonError::into_inner).take());
            let _ = code.send(
                status
                    .ok()
                    .and_then(|status| i32::try_from(status.exit_code()).ok()),
            );
        });
        let (events, receiver) = unbounded();
        let input = pump(reader, writer, events, move || exit.recv().ok().flatten());
        Ok((
            Self::new(Target::Program(master), input, Cancel::Program(killer)),
            receiver,
        ))
    }

    const fn new(target: Target, input: mpsc::Sender<Vec<u8>>, cancel: Cancel) -> Self {
        Self {
            target,
            input,
            cancel: Mutex::new(Some(cancel)),
        }
    }

    pub fn write(&self, bytes: Vec<u8>) {
        let _ = self.input.send(bytes);
    }

    /// Tells the container's TTY about the new window size (asynchronously).
    pub fn resize(&self, cols: u16, rows: u16) {
        let target = self.target.clone();
        thread::spawn(move || target.resize(cols, rows));
    }

    /// Hangs up. Podman keeps an exec's shell alive after its connection drops, so first ask
    /// the shell to leave (Ctrl-C to interrupt anything running, Ctrl-D for end-of-input) and
    /// only then cut the connection, after the bytes had a moment to go out. A container's main
    /// process must go on, so nothing is typed into that one.
    pub fn close(&self) {
        let cancel = self
            .cancel
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(mut cancel) = cancel else {
            return;
        };
        if matches!(self.target, Target::Main(..)) {
            cancel.cancel();
            return;
        }
        let _ = self.input.send(b"\x03\x04".to_vec());
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        });
    }
}

/// Starts the threads that pump bytes between a process and the two channels: `events`, and the
/// one that is returned. `exit_code` is asked once the output has ended.
#[allow(
    clippy::indexing_slicing,
    reason = "`n` is the byte count the read just returned, so it is within the buffer"
)]
fn pump(
    mut reader: impl Read + Send + 'static,
    mut writer: impl Write + Send + 'static,
    events: UnboundedSender<SessionEvent>,
    exit_code: impl FnOnce() -> Option<i32> + Send + 'static,
) -> mpsc::Sender<Vec<u8>> {
    let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for bytes in input_rx {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });
    thread::spawn(move || {
        let mut buf = [0_u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if events
                        .unbounded_send(SessionEvent::Output(buf[..n].to_vec()))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
        if events.is_closed() {
            return;
        }
        let _ = events.unbounded_send(SessionEvent::Closed(exit_code()));
    });
    input_tx
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{StreamExt as _, executor::block_on};
    use skie_podman::transport::{Conn as UnixStream, Listener as UnixListener, test_endpoint};

    fn read_request(conn: &mut UnixStream) -> String {
        let mut buf = Vec::new();
        let mut byte = [0_u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            conn.read_exact(&mut byte).unwrap();
            buf.push(byte[0]);
        }
        let head = String::from_utf8(buf).unwrap();
        let len = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0_u8; len];
        conn.read_exact(&mut body).unwrap();
        head + &String::from_utf8(body).unwrap()
    }

    fn reply(conn: &mut UnixStream, status: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        conn.write_all(resp.as_bytes()).unwrap();
    }

    /// Plays the engine side of a whole session: create, start (hijack), resize, inspect.
    fn fake_engine(name: &str) -> (Client, thread::JoinHandle<Vec<String>>) {
        let path = test_endpoint(name);
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let client = Client::new(&path);
        let handle = thread::spawn(move || {
            let mut seen = Vec::new();
            // 1. create
            let (mut c, _) = listener.accept().unwrap();
            let req = read_request(&mut c);
            assert!(req.contains(r#""Tty":true"#) && req.contains("TERM=xterm-256color"));
            assert!(req.contains(SHELL_SCRIPT));
            seen.push(req.lines().next().unwrap().to_owned());
            reply(&mut c, "201 Created", r#"{"Id":"e1"}"#);
            drop(c); // the client's plain requests read until EOF
            // 2. start: hijack, greet, echo one line, then exit the "shell".
            let (mut c, _) = listener.accept().unwrap();
            let req = read_request(&mut c);
            seen.push(req.lines().next().unwrap().to_owned());
            c.write_all(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n$ ")
                .unwrap();
            let mut buf = [0_u8; 16];
            let n = c.read(&mut buf).unwrap();
            c.write_all(&buf[..n]).unwrap();
            // 3. the client asks for a resize while the session is open.
            let (mut r, _) = listener.accept().unwrap();
            let req = read_request(&mut r);
            seen.push(req.lines().next().unwrap().to_owned());
            reply(&mut r, "201 Created", "");
            drop(r);
            drop(c);
            // 4. after the hangup the client inspects the exec for its exit code.
            let (mut i, _) = listener.accept().unwrap();
            let req = read_request(&mut i);
            seen.push(req.lines().next().unwrap().to_owned());
            reply(&mut i, "200 OK", r#"{"Running":false,"ExitCode":7}"#);
            drop(i);
            let _ = std::fs::remove_file(&path);
            seen
        });
        (client, handle)
    }

    #[test]
    fn session_round_trip() {
        let (client, engine) = fake_engine("session");
        let (session, mut events) = Session::start(&client, "web", 80, 24).unwrap();
        let mut output = Vec::new();
        let mut closed = None;
        session.write(b"ls\r".to_vec());
        session.resize(100, 30);
        while let Some(ev) = block_on(events.next()) {
            match ev {
                SessionEvent::Output(b) | SessionEvent::Replay(b) => output.extend(b),
                SessionEvent::Closed(code) => {
                    closed = Some(code);
                    break;
                }
            }
        }
        assert_eq!(output, b"$ ls\r");
        assert_eq!(closed, Some(Some(7)));
        let seen = engine.join().unwrap();
        assert!(seen[0].starts_with("POST /v5.0.0/libpod/containers/web/exec"));
        assert!(seen[1].starts_with("POST /v5.0.0/libpod/exec/e1/start"));
        assert!(seen[2].starts_with("POST /v5.0.0/libpod/exec/e1/resize?h=30&w=100"));
        assert!(seen[3].starts_with("GET /v5.0.0/libpod/exec/e1/json"));
    }

    #[test]
    fn dropping_a_session_asks_the_shell_to_exit() {
        let path = test_endpoint("sess-drop");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let client = Client::new(&path);
        let server = thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            read_request(&mut c);
            reply(&mut c, "201 Created", r#"{"Id":"e1"}"#);
            drop(c);
            let (mut c, _) = listener.accept().unwrap();
            read_request(&mut c);
            c.write_all(b"HTTP/1.1 101 UPGRADED\r\nUpgrade: tcp\r\n\r\n")
                .unwrap();
            // Everything the client sends until it hangs up.
            let mut got = Vec::new();
            c.read_to_end(&mut got).unwrap();
            let _ = std::fs::remove_file(&path);
            got
        });
        let (session, _events) = Session::start(&client, "web", 80, 24).unwrap();
        drop(session);
        assert_eq!(server.join().unwrap(), b"\x03\x04");
    }

    #[test]
    fn attaching_replays_the_log_and_leaves_the_process_alone() {
        let path = test_endpoint("sess-attach");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let client = Client::new(&path);
        let server = thread::spawn(move || {
            let mut seen = Vec::new();
            let (mut main, _) = listener.accept().unwrap();
            seen.push(read_request(&mut main));
            main.write_all(b"HTTP/1.1 101 UPGRADED\r\nUpgrade: tcp\r\n\r\nnow")
                .unwrap();
            let (mut c, _) = listener.accept().unwrap();
            seen.push(read_request(&mut c));
            reply(&mut c, "200 OK", "\u{1}\0\0\0\0\0\0\u{5}then\n");
            drop(c);
            let (mut c, _) = listener.accept().unwrap();
            seen.push(read_request(&mut c));
            reply(&mut c, "200 OK", "");
            drop(c);
            // Everything the client types until it hangs up.
            let mut typed = Vec::new();
            main.read_to_end(&mut typed).unwrap();
            let _ = std::fs::remove_file(&path);
            (seen, typed)
        });
        let (session, mut events) = Session::attach(&client, "web", 80, 24).unwrap();
        assert_eq!(
            block_on(events.next()),
            Some(SessionEvent::Replay(b"then\n".to_vec()))
        );
        assert_eq!(
            block_on(events.next()),
            Some(SessionEvent::Output(b"now".to_vec()))
        );
        drop((session, events));
        let (seen, typed) = server.join().unwrap();
        assert!(seen[0].starts_with("POST /v5.0.0/libpod/containers/web/attach?stdin=true"));
        assert!(seen[1].contains("/libpod/containers/web/logs?") && seen[1].contains("tail=200"));
        assert!(seen[2].starts_with("POST /v5.0.0/libpod/containers/web/resize?h=24&w=80"));
        assert!(typed.is_empty(), "{typed:?}");
    }

    /// Reads until the output contains `text` or the session ends, which is returned too.
    #[cfg(unix)]
    fn read_until(
        events: &mut UnboundedReceiver<SessionEvent>,
        text: &str,
    ) -> (String, Option<SessionEvent>) {
        let mut output = String::new();
        while !output.contains(text) {
            match block_on(events.next()) {
                Some(SessionEvent::Output(b) | SessionEvent::Replay(b)) => {
                    output += &String::from_utf8_lossy(&b);
                }
                end => return (output, end),
            }
        }
        (output, None)
    }

    #[cfg(unix)]
    fn script(script: &str) -> Program {
        Program {
            path: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_program_gets_a_terminal_with_a_size() {
        let program = script("echo $TERM; stty size; read line; stty size; exit 4");
        let (session, mut events) = Session::program(&program, 91, 33).unwrap();
        let (output, _) = read_until(&mut events, "33 91");
        assert!(output.contains("xterm-256color"), "{output}");
        session.target.resize(70, 20);
        session.write(b"go\r".to_vec());
        let (output, closed) = read_until(&mut events, "nothing says this");
        assert!(output.contains("20 70"), "{output}");
        assert_eq!(closed, Some(SessionEvent::Closed(Some(4))));
    }

    #[cfg(unix)]
    #[test]
    fn closing_ends_a_program_that_ignores_the_keys() {
        let program = script("trap '' INT; stty -echo; echo ready; while :; do sleep 0.1; done");
        let (session, mut events) = Session::program(&program, 80, 24).unwrap();
        read_until(&mut events, "ready");
        drop(session);
        let (_, closed) = read_until(&mut events, "nothing says this");
        assert!(matches!(closed, Some(SessionEvent::Closed(_))));
    }

    #[test]
    fn a_program_that_is_not_there_is_an_error() {
        let program = Program {
            path: "/no/such/program".into(),
            args: Vec::new(),
        };
        assert!(Session::program(&program, 80, 24).is_err());
    }

    #[test]
    fn start_reports_engine_errors() {
        let path = test_endpoint("sess-err");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let client = Client::new(&path);
        let server = thread::spawn(move || {
            let (mut c, _) = listener.accept().unwrap();
            read_request(&mut c);
            reply(
                &mut c,
                "409 Conflict",
                r#"{"message":"container state improper"}"#,
            );
            let _ = std::fs::remove_file(&path);
        });
        match Session::start(&client, "web", 80, 24) {
            Err(skie_podman::Error::Api {
                status: 409,
                message,
            }) => assert_eq!(message, "container state improper"),
            Err(e) => panic!("unexpected error: {e}"),
            Ok(_) => panic!("expected an error"),
        }
        server.join().unwrap();
    }
}
