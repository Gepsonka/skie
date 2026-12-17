//! A live `exec` session inside a container: a hijacked libpod connection plus the threads that
//! pump bytes in and out of it. Everything here is blocking-thread based and GPUI-free.

use std::{
    io::{Read as _, Write as _},
    sync::mpsc,
    thread,
    time::Duration,
};

use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use skie_podman::{CancelHandle, Client, ExecSpec};

/// Starts bash when the image has it, plain `sh` otherwise.
pub const SHELL_SCRIPT: &str =
    "if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// Bytes the shell wrote to the TTY.
    Output(Vec<u8>),
    /// The shell exited (`Some(code)`) or the connection was lost (`None`).
    Closed(Option<i32>),
}

/// Handle to a running session. Dropping it closes the connection, which hangs up the shell.
pub struct Session {
    client: Client,
    exec_id: String,
    input: mpsc::Sender<Vec<u8>>,
    cancel: CancelHandle,
}

impl Session {
    /// Creates the exec and attaches to it. Blocks on the engine, so call it off the UI thread.
    /// Output and the closing notice arrive on the returned receiver.
    ///
    /// # Errors
    ///
    /// Fails if the engine refuses to create the exec (for example, the container is not
    /// running) or the attach request to start it fails.
    #[allow(
        clippy::indexing_slicing,
        reason = "`n` is the byte count the read just returned, so it is within the buffer"
    )]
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
        let (events_tx, events_rx) = unbounded();
        let (input_tx, input_rx) = mpsc::channel::<Vec<u8>>();

        let mut writer = conn.writer;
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

        let mut reader = conn.reader;
        let (c, id) = (client.clone(), exec_id.clone());
        thread::spawn(move || {
            let mut buf = [0_u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if events_tx
                            .unbounded_send(SessionEvent::Output(buf[..n].to_vec()))
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            let code = c
                .exec_inspect(&id)
                .ok()
                .filter(|s| !s.running)
                .map(|s| s.exit_code);
            let _ = events_tx.unbounded_send(SessionEvent::Closed(code));
        });

        Ok((
            Self {
                client: client.clone(),
                exec_id,
                input: input_tx,
                cancel: conn.cancel,
            },
            events_rx,
        ))
    }

    pub fn write(&self, bytes: Vec<u8>) {
        let _ = self.input.send(bytes);
    }

    /// Tells the container's TTY about the new window size (asynchronously).
    pub fn resize(&self, cols: u16, rows: u16) {
        let (client, id) = (self.client.clone(), self.exec_id.clone());
        thread::spawn(move || {
            let _ = client.exec_resize(&id, cols, rows);
        });
    }

    /// Hangs up. Podman keeps an exec's shell alive after its connection drops, so first ask
    /// the shell to leave (Ctrl-C to interrupt anything running, Ctrl-D for end-of-input) and
    /// only then cut the connection, after the bytes had a moment to go out.
    pub fn close(&self) {
        let _ = self.input.send(b"\x03\x04".to_vec());
        let cancel = self.cancel.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            cancel.cancel();
        });
    }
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
                SessionEvent::Output(b) => output.extend(b),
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
