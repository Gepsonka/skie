//! Live endpoints that don't fit request/response: followed logs, interactive exec, and attaching
//! to a container's main process.

use std::{fmt::Write as _, io::Read};

use serde_json::json;

use crate::{
    client::{API_PREFIX, Client, api_message},
    error::{Error, Result},
    stream::{self, CancelHandle, Head, LogStream, Prefixed},
    transport::Conn,
};

/// Which logs to stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogOptions {
    /// Only the last N lines of existing output; `None` for everything.
    pub tail: Option<u32>,
    /// Only output since this time (unix seconds, or RFC 3339), e.g. when re-attaching.
    pub since: Option<String>,
    /// Keep the connection open and stream new output as it is written.
    pub follow: bool,
}

impl LogOptions {
    pub(crate) fn query(&self) -> String {
        let mut q = String::from("stdout=true&stderr=true");
        if let Some(tail) = self.tail {
            let _ = write!(q, "&tail={tail}");
        }
        if let Some(since) = &self.since {
            let _ = write!(q, "&since={since}");
        }
        if self.follow {
            q.push_str("&follow=true");
        }
        q
    }
}

/// What to run in an exec session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecSpec {
    pub cmd: Vec<String>,
    pub env: Vec<String>,
    pub tty: bool,
}

impl ExecSpec {
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        json!({
            "AttachStdin": true,
            "AttachStdout": true,
            "AttachStderr": true,
            "Tty": self.tty,
            "Cmd": self.cmd,
            "Env": self.env,
        })
    }
}

/// State of an exec instance, from `GET /libpod/exec/{id}/json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ExecState {
    pub running: bool,
    pub exit_code: i32,
}

/// A hijacked connection to a process with a TTY: raw bytes both ways, no framing.
pub struct TtyConn {
    pub reader: Box<dyn Read + Send + 'static>,
    pub writer: Conn,
    pub cancel: CancelHandle,
}

impl Client {
    /// Streams a container's logs. With `follow`, the returned stream stays open and yields new
    /// output until the container's log ends or the stream is cancelled.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, the request or response headers
    /// fail, or Podman answers with a non-2xx status (e.g. no such container).
    pub fn stream_logs(&self, id: &str, opts: &LogOptions) -> Result<LogStream> {
        let target = format!("{API_PREFIX}/libpod/containers/{id}/logs?{}", opts.query());
        let (stream, mut head) = stream::open(
            self.socket(),
            "GET",
            &target,
            None,
            &[("Accept", "*/*"), ("Connection", "close")],
        )?;
        let cancel = stream::cancel_handle(&stream)?;
        ensure_success(&mut head, stream.try_clone()?)?;
        Ok(LogStream::new(
            stream::body_reader(stream, &mut head),
            cancel,
        ))
    }

    /// Creates an exec instance in a running container and returns its id.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status (e.g. the container is not running), or the response carries no exec `Id`.
    pub fn exec_create(&self, container: &str, spec: &ExecSpec) -> Result<String> {
        let body = serde_json::to_vec(&spec.to_json())?;
        let resp = self.send(
            "POST",
            &format!("/libpod/containers/{container}/exec"),
            Some(&body),
        )?;
        let v: serde_json::Value = serde_json::from_slice(&resp.body)?;
        v.get("Id")
            .and_then(|i| i.as_str())
            .map(str::to_owned)
            .ok_or_else(|| Error::Protocol("exec create response had no Id".into()))
    }

    /// Starts an exec instance with a hijacked connection. `cols`/`rows` set the initial TTY size.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, the connection cannot be cloned for
    /// reading and writing, or Podman answers with neither a 2xx status nor `101 Switching
    /// Protocols`.
    pub fn exec_start(&self, exec_id: &str, cols: u16, rows: u16) -> Result<TtyConn> {
        let body = serde_json::to_vec(&json!({
            "Detach": false,
            "Tty": true,
            "h": rows,
            "w": cols,
        }))?;
        self.hijack(&format!("/libpod/exec/{exec_id}/start"), Some(&body))
    }

    /// Attaches to the main process of a container that has a TTY. Closing the connection leaves
    /// the process running, and no key does: every one goes to the process.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, the connection cannot be cloned for
    /// reading and writing, or Podman answers with neither a 2xx status nor `101 Switching
    /// Protocols` (e.g. the container is not running).
    pub fn attach(&self, container: &str) -> Result<TtyConn> {
        self.hijack(
            &format!(
                "/libpod/containers/{container}/attach\
                 ?stdin=true&stdout=true&stderr=true&stream=true&detachKeys="
            ),
            None,
        )
    }

    /// Sends a request that turns the connection into a raw one.
    fn hijack(&self, path: &str, body: Option<&[u8]>) -> Result<TtyConn> {
        let target = format!("{API_PREFIX}{path}");
        let (stream, mut head) = stream::open(
            self.socket(),
            "POST",
            &target,
            body,
            &[
                ("Accept", "*/*"),
                ("Connection", "Upgrade"),
                ("Upgrade", "tcp"),
            ],
        )?;
        let cancel = stream::cancel_handle(&stream)?;
        ensure_success(&mut head, stream.try_clone()?)?;
        let writer = stream.try_clone()?;
        let reader = Box::new(Prefixed::new(std::mem::take(&mut head.leftover), stream));
        Ok(TtyConn {
            reader,
            writer,
            cancel,
        })
    }

    /// Tells the TTY of a container's main process about a new window size.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn container_resize(&self, container: &str, cols: u16, rows: u16) -> Result<()> {
        self.send(
            "POST",
            &format!("/libpod/containers/{container}/resize?h={rows}&w={cols}"),
            None,
        )
        .map(|_| ())
    }

    /// How a container's main process ended, or `None` while it runs.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn container_exit_code(&self, container: &str) -> Result<Option<i32>> {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Inspect {
            state: ExecState,
        }
        let resp = self.send("GET", &format!("/libpod/containers/{container}/json"), None)?;
        let Inspect { state } = serde_json::from_slice(&resp.body)?;
        Ok((!state.running).then_some(state.exit_code))
    }

    /// Tells the exec's TTY about a new window size.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn exec_resize(&self, exec_id: &str, cols: u16, rows: u16) -> Result<()> {
        self.send(
            "POST",
            &format!("/libpod/exec/{exec_id}/resize?h={rows}&w={cols}"),
            None,
        )
        .map(|_| ())
    }

    /// The state of an exec instance (running, exit code).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn exec_inspect(&self, exec_id: &str) -> Result<ExecState> {
        let resp = self.send("GET", &format!("/libpod/exec/{exec_id}/json"), None)?;
        Ok(serde_json::from_slice(&resp.body)?)
    }
}

/// Turns a non-2xx streaming response into an [`Error::Api`] by reading its (small) body.
fn ensure_success(head: &mut Head, stream: Conn) -> Result<()> {
    // 101 Switching Protocols is what a hijacked exec/attach connection answers with.
    if (200..300).contains(&head.status) || head.status == 101 {
        return Ok(());
    }
    let mut body = Vec::new();
    let mut reader = stream::body_reader(stream, head);
    let _ = (&mut reader).take(64 * 1024).read_to_end(&mut body);
    Err(Error::Api {
        status: head.status,
        message: api_message(&body),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write as _, sync::mpsc, thread, time::Duration};

    /// Runs `handler` on the first connection to a fresh unix socket and returns a client for it.
    fn fake_server<F>(name: &str, handler: F) -> (Client, thread::JoinHandle<()>)
    where
        F: FnOnce(Conn) + Send + 'static,
    {
        let path = crate::transport::test_endpoint(name);
        let listener = crate::transport::Listener::bind(&path).unwrap();
        let client = Client::new(&path);
        let handle = thread::spawn(move || {
            let (conn, _) = listener.accept().unwrap();
            handler(conn);
            let _ = std::fs::remove_file(&path);
        });
        (client, handle)
    }

    /// Reads the request head (and `Content-Length` body) and returns it as text.
    fn read_request(conn: &mut Conn) -> String {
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

    fn chunk(payload: &[u8]) -> Vec<u8> {
        let mut frame = vec![1, 0, 0, 0];
        frame.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        frame.extend_from_slice(payload);
        let mut out = format!("{:x}\r\n", frame.len()).into_bytes();
        out.extend(frame);
        out.extend_from_slice(b"\r\n");
        out
    }

    #[test]
    fn log_query_string() {
        let opts = LogOptions {
            tail: Some(500),
            since: Some("1700000000".into()),
            follow: true,
        };
        assert_eq!(
            opts.query(),
            "stdout=true&stderr=true&tail=500&since=1700000000&follow=true"
        );
        assert_eq!(LogOptions::default().query(), "stdout=true&stderr=true");
    }

    #[test]
    fn followed_logs_arrive_incrementally_and_end_cleanly() {
        let (release, wait) = mpsc::channel::<()>();
        let (client, server) = fake_server("follow", move |mut conn| {
            let req = read_request(&mut conn);
            assert!(req.starts_with("GET /v5.0.0/libpod/containers/web/logs?"));
            assert!(req.contains("follow=true"));
            conn.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap();
            conn.write_all(&chunk(b"first\n")).unwrap();
            // Hold the second chunk back until the client has proven it saw the first.
            wait.recv().unwrap();
            conn.write_all(&chunk(b"second\n")).unwrap();
            conn.write_all(b"0\r\n\r\n").unwrap();
        });
        let opts = LogOptions {
            tail: Some(10),
            follow: true,
            ..Default::default()
        };
        let mut logs = client.stream_logs("web", &opts).unwrap();
        assert_eq!(logs.read_chunk().unwrap().unwrap(), b"first\n");
        release.send(()).unwrap();
        assert_eq!(logs.read_chunk().unwrap().unwrap(), b"second\n");
        assert!(logs.read_chunk().unwrap().is_none());
        assert!(logs.read_chunk().unwrap().is_none());
        server.join().unwrap();
    }

    #[test]
    fn cancelling_unblocks_a_waiting_reader() {
        let (done, finished) = mpsc::channel::<()>();
        let (client, server) = fake_server("cancel", move |mut conn| {
            read_request(&mut conn);
            conn.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                .unwrap();
            conn.write_all(&chunk(b"only\n")).unwrap();
            // Never send anything else; keep the connection open until the test is done.
            let _ = finished.recv();
        });
        let mut logs = client.stream_logs("web", &LogOptions::default()).unwrap();
        let cancel = logs.cancel_handle();
        assert_eq!(logs.read_chunk().unwrap().unwrap(), b"only\n");
        let canceller = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        assert!(logs.read_chunk().unwrap().is_none());
        canceller.join().unwrap();
        done.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn log_stream_errors_carry_the_api_message() {
        let body = r#"{"message":"no such container","response":404}"#;
        let (client, server) = fake_server("logerr", move |mut conn| {
            read_request(&mut conn);
            let resp = format!(
                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            conn.write_all(resp.as_bytes()).unwrap();
        });
        match client.stream_logs("nope", &LogOptions::default()) {
            Err(Error::Api {
                status: 404,
                message,
            }) => assert_eq!(message, "no such container"),
            Err(e) => panic!("unexpected error {e}"),
            Ok(_) => panic!("expected an error"),
        }
        server.join().unwrap();
    }

    #[test]
    fn exec_create_posts_the_spec() {
        let (client, server) = fake_server("exec-create", |mut conn| {
            let req = read_request(&mut conn);
            assert!(req.starts_with("POST /v5.0.0/libpod/containers/web/exec HTTP/1.1"));
            assert!(req.contains(r#""Tty":true"#));
            assert!(req.contains(r#""Cmd":["/bin/sh"]"#));
            let body = r#"{"Id":"abc123"}"#;
            let resp = format!(
                "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            conn.write_all(resp.as_bytes()).unwrap();
        });
        let spec = ExecSpec {
            cmd: vec!["/bin/sh".into()],
            env: vec!["TERM=xterm-256color".into()],
            tty: true,
        };
        assert_eq!(client.exec_create("web", &spec).unwrap(), "abc123");
        server.join().unwrap();
    }

    #[test]
    fn exec_start_hijacks_the_connection() {
        let (client, server) = fake_server("exec-start", |mut conn| {
            let req = read_request(&mut conn);
            assert!(req.starts_with("POST /v5.0.0/libpod/exec/abc/start HTTP/1.1"));
            assert!(req.contains("Connection: Upgrade\r\n"));
            assert!(req.contains("Upgrade: tcp\r\n"));
            assert!(req.contains(r#""h":24"#) && req.contains(r#""w":80"#));
            // Output that races ahead of the head must not be lost, then echo input back.
            conn.write_all(
                b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n/ # ",
            )
            .unwrap();
            let mut buf = [0_u8; 64];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(&buf[..n]).unwrap();
        });
        let mut conn = client.exec_start("abc", 80, 24).unwrap();
        let mut prompt = [0_u8; 4];
        conn.reader.read_exact(&mut prompt).unwrap();
        assert_eq!(&prompt, b"/ # ");
        conn.writer.write_all(b"ls\r").unwrap();
        let mut echoed = [0_u8; 3];
        conn.reader.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ls\r");
        server.join().unwrap();
    }

    #[test]
    fn exec_resize_and_inspect() {
        let (client, server) = fake_server("exec-resize", |mut conn| {
            let req = read_request(&mut conn);
            assert!(req.starts_with("POST /v5.0.0/libpod/exec/abc/resize?h=30&w=100 HTTP/1.1"));
            conn.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        client.exec_resize("abc", 100, 30).unwrap();
        server.join().unwrap();

        let (client, server) = fake_server("exec-inspect", |mut conn| {
            let req = read_request(&mut conn);
            assert!(req.starts_with("GET /v5.0.0/libpod/exec/abc/json HTTP/1.1"));
            let body = r#"{"ID":"abc","Running":false,"ExitCode":3,"ProcessConfig":{}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            conn.write_all(resp.as_bytes()).unwrap();
        });
        let state = client.exec_inspect("abc").unwrap();
        assert_eq!(
            state,
            ExecState {
                running: false,
                exit_code: 3
            }
        );
        server.join().unwrap();
    }
}
