//! The `/libpod/events` stream: an incremental HTTP reader, the parsed [`Event`] model, and a
//! reconnecting [`watch`] loop.
//!
//! Podman answers `GET /libpod/events?stream=true` with a never-ending `Transfer-Encoding:
//! chunked` body containing one JSON object per line. The request/response client in `http.rs`
//! reads to EOF, so streaming gets its own small reader here. It is self-contained on purpose:
//! it only needs the socket path and talks HTTP/1.1 with `httparse`.

use std::{
    collections::HashMap,
    io::{ErrorKind, Read as _, Write as _},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use serde::Deserialize;

use crate::{
    client::{API_PREFIX, Client},
    error::{Error, Result},
    models::nullable,
    transport::{self, Conn},
};

/// How long a blocking read waits before reporting [`Next::Idle`], so callers can poll a stop flag.
const IDLE_TICK: Duration = Duration::from_secs(2);
const MIN_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(10);
/// A connection that lived this long is considered healthy and resets the backoff.
const HEALTHY_AFTER: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Actor {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(
        rename = "Attributes",
        alias = "attributes",
        deserialize_with = "nullable"
    )]
    pub attributes: HashMap<String, String>,
}

/// The kind of object an event is about (`Type` in the API).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventKind {
    Container,
    Image,
    Pod,
    Volume,
    Network,
    System,
    Other(String),
}

/// One entry from the event stream, e.g. a container `start` or an image `pull`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Event {
    #[serde(rename = "Type", alias = "type")]
    pub kind: String,
    #[serde(rename = "Action", alias = "action")]
    pub action: String,
    #[serde(rename = "Actor", alias = "actor")]
    pub actor: Actor,
    /// Legacy duplicate of `action` that Podman still sends.
    pub status: String,
    pub scope: String,
    /// Unix seconds.
    pub time: i64,
    #[serde(rename = "timeNano")]
    pub time_nano: i64,
}

impl Event {
    /// Parses one line of the stream. Returns `None` for blank or malformed lines.
    #[must_use]
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let ev: Self = serde_json::from_str(line).ok()?;
        // Not an event at all (e.g. an in-band error object).
        (!ev.kind.is_empty() || !ev.action.is_empty() || !ev.status.is_empty()).then_some(ev)
    }

    #[must_use]
    pub fn event_kind(&self) -> EventKind {
        match self.kind.as_str() {
            "container" => EventKind::Container,
            "image" => EventKind::Image,
            "pod" => EventKind::Pod,
            "volume" => EventKind::Volume,
            "network" => EventKind::Network,
            "system" => EventKind::System,
            other => EventKind::Other(other.to_owned()),
        }
    }

    /// The action, falling back to the legacy `status` field.
    #[must_use]
    pub fn action(&self) -> &str {
        if self.action.is_empty() {
            &self.status
        } else {
            &self.action
        }
    }

    /// The object's `name` attribute when present (containers, volumes, networks, pods).
    pub fn name(&self) -> Option<&str> {
        self.actor
            .attributes
            .get("name")
            .map(String::as_str)
            .filter(|n| !n.is_empty())
    }

    /// Whether this event can change anything the list pages show. Exec sessions, attach and
    /// mount bookkeeping fire often and never alter the lists.
    #[must_use]
    pub fn affects_lists(&self) -> bool {
        match self.event_kind() {
            EventKind::System => self.action() == "refresh",
            EventKind::Other(_) => false,
            _ => !matches!(
                self.action(),
                "exec" | "exec_died" | "attach" | "mount" | "unmount" | "sync"
            ),
        }
    }
}

/// Result of waiting on the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    Event(Event),
    /// Nothing arrived within `IDLE_TICK`; the stream is still open.
    Idle,
}

/// A connected, streaming events request.
pub struct EventStream {
    stream: Conn,
    decoder: BodyDecoder,
    ready: std::collections::VecDeque<Event>,
}

impl Client {
    /// Opens the event stream (all objects, from now on).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, the request cannot be written, the
    /// response headers are malformed or cut short, or Podman answers with a non-2xx status.
    pub fn events(&self) -> Result<EventStream> {
        if self.is_remote() {
            return Err(Error::Protocol(
                "event streams are unavailable for read-only SSH engines".into(),
            ));
        }
        EventStream::open(
            self.socket(),
            &format!("{API_PREFIX}/libpod/events?stream=true"),
        )
    }
}

impl EventStream {
    fn open(socket: &std::path::Path, target: &str) -> Result<Self> {
        let mut stream = transport::connect(socket).map_err(|source| Error::Connect {
            path: socket.to_path_buf(),
            source,
        })?;
        // Best effort: macOS rejects these with EINVAL once the peer has already hung up, and the
        // read below then reports the real state (data or EOF) anyway.
        stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
        stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
        let req = format!(
            "GET {target} HTTP/1.1\r\nHost: d\r\nUser-Agent: skie\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes())?;
        stream.flush()?;

        // Read until the header block is complete.
        let mut raw = Vec::new();
        let mut chunk = [0_u8; 4096];
        let (status, chunked, head_len) = loop {
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return Err(Error::Protocol(
                    "stream closed before response headers".into(),
                ));
            }
            raw.extend_from_slice(chunk.get(..n).unwrap_or_default());
            if let Some(head) = parse_head(&raw)? {
                break head;
            }
        };
        if !(200..300).contains(&status) {
            // Error bodies are small and the server closes the connection afterwards.
            let mut body = raw.get(head_len..).unwrap_or_default().to_vec();
            stream.read_to_end(&mut body).ok();
            let body = if chunked {
                let mut d = BodyDecoder::new(true);
                d.feed(&body).ok();
                d.take_text()
            } else {
                String::from_utf8_lossy(&body).into_owned()
            };
            let message = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned))
                .unwrap_or(body);
            return Err(Error::Api { status, message });
        }

        stream.set_read_timeout(Some(IDLE_TICK)).ok();
        let mut this = Self {
            stream,
            decoder: BodyDecoder::new(chunked),
            ready: std::collections::VecDeque::default(),
        };
        this.ingest(raw.get(head_len..).unwrap_or_default())?;
        Ok(this)
    }

    fn ingest(&mut self, bytes: &[u8]) -> Result<()> {
        for line in self.decoder.feed(bytes)? {
            if let Some(ev) = Event::parse(&line) {
                self.ready.push_back(ev);
            }
        }
        Ok(())
    }

    /// Blocks up to `IDLE_TICK` for the next event. `Err` means the stream is over.
    ///
    /// # Errors
    ///
    /// Returns an error once the stream is over: Podman closed it or ended the chunked body, the
    /// connection failed, or the event data is malformed.
    pub fn next_event(&mut self) -> Result<Next> {
        let mut buf = [0_u8; 8192];
        loop {
            if let Some(ev) = self.ready.pop_front() {
                return Ok(Next::Event(ev));
            }
            if self.decoder.finished() {
                return Err(Error::Protocol("event stream ended".into()));
            }
            match self.stream.read(&mut buf) {
                Ok(0) => return Err(Error::Protocol("event stream closed by Podman".into())),
                Ok(n) => self.ingest(buf.get(..n).unwrap_or_default())?,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Ok(Next::Idle);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// `(status, chunked, header_len)` once the header block is complete.
fn parse_head(raw: &[u8]) -> Result<Option<(u16, bool, usize)>> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Response::new(&mut headers);
    match parsed
        .parse(raw)
        .map_err(|e| Error::Protocol(e.to_string()))?
    {
        httparse::Status::Partial => Ok(None),
        httparse::Status::Complete(n) => {
            let status = parsed
                .code
                .ok_or_else(|| Error::Protocol("missing status code".into()))?;
            let chunked = parsed.headers.iter().any(|h| {
                h.name.eq_ignore_ascii_case("transfer-encoding")
                    && std::str::from_utf8(h.value)
                        .is_ok_and(|v| v.to_ascii_lowercase().contains("chunked"))
            });
            Ok(Some((status, chunked, n)))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChunkState {
    Size,
    Data(usize),
    DataEnd,
    Done,
}

/// Turns a (possibly chunked) response body, fed in arbitrary slices, into complete text lines.
struct BodyDecoder {
    chunked: bool,
    state: ChunkState,
    /// Undecoded input waiting for more bytes (chunked mode only).
    raw: Vec<u8>,
    /// Decoded bytes not yet terminated by a newline.
    line: Vec<u8>,
}

impl BodyDecoder {
    const fn new(chunked: bool) -> Self {
        Self {
            chunked,
            state: ChunkState::Size,
            raw: Vec::new(),
            line: Vec::new(),
        }
    }

    fn finished(&self) -> bool {
        self.chunked && self.state == ChunkState::Done
    }

    /// Everything decoded so far, as text (used for error bodies).
    fn take_text(&mut self) -> String {
        String::from_utf8_lossy(&std::mem::take(&mut self.line)).into_owned()
    }

    fn feed(&mut self, input: &[u8]) -> Result<Vec<String>> {
        if self.chunked {
            self.raw.extend_from_slice(input);
            self.dechunk()?;
        } else {
            self.line.extend_from_slice(input);
        }
        Ok(self.drain_lines())
    }

    fn dechunk(&mut self) -> Result<()> {
        loop {
            match self.state {
                ChunkState::Size => {
                    let Some(end) = self.raw.windows(2).position(|w| w == b"\r\n") else {
                        return Ok(());
                    };
                    let size_line = std::str::from_utf8(self.raw.get(..end).unwrap_or_default())
                        .map_err(|_err| Error::Protocol("non-utf8 chunk size".into()))?;
                    let size_str = size_line.split(';').next().unwrap_or("").trim();
                    let size = usize::from_str_radix(size_str, 16)
                        .map_err(|_err| Error::Protocol(format!("bad chunk size {size_str:?}")))?;
                    self.raw.drain(..end + 2);
                    self.state = if size == 0 {
                        ChunkState::Done
                    } else {
                        ChunkState::Data(size)
                    };
                }
                ChunkState::Data(n) => {
                    if self.raw.is_empty() {
                        return Ok(());
                    }
                    let take = n.min(self.raw.len());
                    self.line.extend(self.raw.drain(..take));
                    self.state = if take == n {
                        ChunkState::DataEnd
                    } else {
                        ChunkState::Data(n - take)
                    };
                }
                ChunkState::DataEnd => {
                    if self.raw.len() < 2 {
                        return Ok(());
                    }
                    self.raw.drain(..2);
                    self.state = ChunkState::Size;
                }
                ChunkState::Done => return Ok(()),
            }
        }
    }

    fn drain_lines(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Some(i) = self.line.iter().position(|b| *b == b'\n') {
            let rest = self.line.split_off(i + 1);
            let line = std::mem::replace(&mut self.line, rest);
            out.push(String::from_utf8_lossy(&line).trim_end().to_owned());
        }
        out
    }
}

/// Exponential reconnect delay: 0.5 s doubling to 10 s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    current: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            current: MIN_BACKOFF,
        }
    }
}

impl Backoff {
    /// The delay to wait now; the following call waits longer (up to the cap).
    pub fn next_delay(&mut self) -> Duration {
        let d = self.current;
        self.current = (self.current * 2).min(MAX_BACKOFF);
        d
    }

    pub const fn reset(&mut self) {
        self.current = MIN_BACKOFF;
    }
}

/// What [`watch`] reports to its callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// The stream (re)connected. Anything may have changed while it was down: do a full refresh.
    Connected,
    Event(Event),
    /// The stream dropped or could not be opened. Reported once per outage.
    Disconnected(String),
}

/// Blocking loop: keeps an event stream open until `stop` is set, reconnecting with backoff.
///
/// `client` is asked for the current connection before every attempt (it may be `None` while the
/// engine is down). Run it on a dedicated thread.
pub fn watch(
    client: impl Fn() -> Option<Client>,
    stop: &AtomicBool,
    mut on_update: impl FnMut(Update),
) {
    let mut backoff = Backoff::default();
    let mut reported_down = false;
    while !stop.load(Ordering::Relaxed) {
        let Some(client) = client() else {
            // No engine yet: look again soon, without growing the backoff.
            if !reported_down {
                on_update(Update::Disconnected("Podman is not connected".into()));
                reported_down = true;
            }
            sleep_unless_stopped(MIN_BACKOFF, stop);
            continue;
        };
        if client.is_remote() {
            // SSH snapshots use the worker's ordinary polling timer, not a local-only stream.
            sleep_unless_stopped(MIN_BACKOFF, stop);
            continue;
        }
        match client.events() {
            Ok(mut stream) => {
                on_update(Update::Connected);
                let connected_at = Instant::now();
                let outcome = loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    match stream.next_event() {
                        Ok(Next::Event(ev)) => on_update(Update::Event(ev)),
                        Ok(Next::Idle) => {}
                        Err(e) => break e,
                    }
                };
                if connected_at.elapsed() >= HEALTHY_AFTER {
                    backoff.reset();
                }
                on_update(Update::Disconnected(outcome.to_string()));
                reported_down = true;
            }
            Err(e) => {
                if !reported_down {
                    on_update(Update::Disconnected(e.to_string()));
                    reported_down = true;
                }
            }
        }
        sleep_unless_stopped(backoff.next_delay(), stop);
    }
}

fn sleep_unless_stopped(total: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + total;
    while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::{Arc, Mutex, atomic::AtomicUsize},
    };

    use super::*;

    const CREATE: &str = r#"{"status":"create","Type":"volume","Action":"create","Actor":{"ID":"","Attributes":{"image":"","name":"skie-ev-test","podId":""}},"scope":"local","time":1795775210,"timeNano":1795775210970090442}"#;
    const START: &str = r#"{"status":"start","Type":"container","Action":"start","Actor":{"ID":"abc123","Attributes":{"image":"docker.io/library/nginx:latest","name":"web","podId":""}},"scope":"local","time":1795775300,"timeNano":1795775300000000001}"#;

    #[test]
    fn parses_a_real_event_line() {
        let ev = Event::parse(CREATE).unwrap();
        assert_eq!(ev.event_kind(), EventKind::Volume);
        assert_eq!(ev.action(), "create");
        assert_eq!(ev.name(), Some("skie-ev-test"));
        assert_eq!(ev.time, 1_795_775_210);
        assert_eq!(ev.time_nano, 1_795_775_210_970_090_442);
        assert!(ev.affects_lists());

        let c = Event::parse(START).unwrap();
        assert_eq!(c.event_kind(), EventKind::Container);
        assert_eq!(c.actor.id, "abc123");
        assert_eq!(
            c.actor.attributes["image"],
            "docker.io/library/nginx:latest"
        );
    }

    #[test]
    fn tolerates_missing_and_null_fields() {
        let ev =
            Event::parse(r#"{"Type":"pod","Action":"stop","Actor":{"ID":"p","Attributes":null}}"#)
                .unwrap();
        assert_eq!(ev.event_kind(), EventKind::Pod);
        assert!(ev.actor.attributes.is_empty());
        assert_eq!(ev.name(), None);
        // The legacy `status` field is used when `Action` is absent.
        let old = Event::parse(r#"{"status":"pull","Type":"image"}"#).unwrap();
        assert_eq!(old.action(), "pull");
        // Unknown extra fields are ignored.
        assert!(Event::parse(r#"{"Type":"network","Action":"remove","new":1}"#).is_some());
    }

    #[test]
    fn rejects_blank_and_non_event_lines() {
        assert!(Event::parse("").is_none());
        assert!(Event::parse("   \r\n").is_none());
        assert!(Event::parse("not json").is_none());
        assert!(Event::parse(r#"{"cause":"boom"}"#).is_none());
    }

    #[test]
    fn exec_and_unknown_types_do_not_trigger_refreshes() {
        let mk = |kind: &str, action: &str| Event {
            kind: kind.into(),
            action: action.into(),
            ..Default::default()
        };
        assert!(mk("container", "start").affects_lists());
        assert!(mk("image", "pull").affects_lists());
        assert!(!mk("container", "exec_died").affects_lists());
        assert!(!mk("container", "attach").affects_lists());
        assert!(!mk("something-new", "start").affects_lists());
        assert!(mk("system", "refresh").affects_lists());
        assert!(!mk("system", "init").affects_lists());
    }

    fn chunked(parts: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for p in parts {
            out.extend_from_slice(format!("{:x}\r\n{p}\r\n", p.len()).as_bytes());
        }
        out
    }

    #[test]
    fn decodes_chunked_bodies_split_at_every_byte() {
        let body = format!("{CREATE}\n{START}\n");
        // Chunk boundaries deliberately fall in the middle of JSON objects.
        let mut wire = chunked(&[&body[..40], &body[40..]]);
        wire.extend_from_slice(b"0\r\n\r\n");

        for step in [1, 2, 3, 7, 64, wire.len()] {
            let mut d = BodyDecoder::new(true);
            let mut lines = Vec::new();
            for piece in wire.chunks(step) {
                lines.extend(d.feed(piece).unwrap());
            }
            assert_eq!(
                lines,
                vec![CREATE.to_owned(), START.to_owned()],
                "step {step}"
            );
            assert!(d.finished());
        }
    }

    #[test]
    fn decodes_unframed_bodies_and_rejects_bad_chunk_sizes() {
        let mut d = BodyDecoder::new(false);
        assert_eq!(d.feed(b"a\nb").unwrap(), vec!["a"]);
        assert_eq!(d.feed(b"c\n").unwrap(), vec!["bc"]);
        assert!(!d.finished());
        assert!(BodyDecoder::new(true).feed(b"zz\r\nhi\r\n").is_err());
    }

    #[test]
    fn backoff_doubles_then_caps_and_resets() {
        let mut b = Backoff::default();
        let delays: Vec<_> = std::iter::repeat_with(|| b.next_delay().as_millis())
            .take(7)
            .collect();
        assert_eq!(delays, vec![500, 1000, 2000, 4000, 8000, 10_000, 10_000]);
        b.reset();
        assert_eq!(b.next_delay(), MIN_BACKOFF);
    }

    /// A fake Podman: serves each scripted response body to successive connections.
    fn fake_podman(responses: Vec<Vec<u8>>) -> (PathBuf, Arc<AtomicUsize>) {
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = transport::test_endpoint(&format!("ev{}", N.fetch_add(1, Ordering::Relaxed)));
        let listener = transport::Listener::bind(&path).unwrap();
        let served = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&served);
        std::thread::spawn(move || {
            for resp in responses {
                let Ok((mut conn, _)) = listener.accept() else {
                    return;
                };
                let mut req = [0_u8; 1024];
                let n = conn.read(&mut req).unwrap_or(0);
                assert!(
                    String::from_utf8_lossy(&req[..n])
                        .starts_with("GET /v5.0.0/libpod/events?stream=true HTTP/1.1")
                );
                conn.write_all(&resp).ok();
                counter.fetch_add(1, Ordering::Relaxed);
                // Dropping the connection simulates the stream ending.
            }
        });
        (path, served)
    }

    fn http_ok(body: &[u8]) -> Vec<u8> {
        let mut r = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        r.extend_from_slice(body);
        r
    }

    #[test]
    fn watch_streams_events_and_reconnects() {
        let first = http_ok(&chunked(&[&format!("{CREATE}\n")]));
        let second = http_ok(&chunked(&[&format!("{START}\n")]));
        let (path, served) = fake_podman(vec![first, second]);

        let stop = AtomicBool::new(false);
        let log = Mutex::new(Vec::new());
        let client = Client::new(path.clone());
        watch(
            || Some(client.clone()),
            &stop,
            |u| {
                let mut log = log.lock().unwrap();
                log.push(u);
                // After the second event arrives we have seen a full reconnect.
                if log.iter().filter(|u| matches!(u, Update::Event(_))).count() == 2 {
                    stop.store(true, Ordering::Relaxed);
                }
            },
        );
        std::fs::remove_file(&path).ok();

        let log = log.into_inner().unwrap();
        let shape: Vec<&str> = log
            .iter()
            .map(|u| match u {
                Update::Connected => "connected",
                Update::Event(e) if e.kind == "volume" => "volume-event",
                Update::Event(_) => "container-event",
                Update::Disconnected(_) => "disconnected",
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                "connected",
                "volume-event",
                "disconnected",
                "connected",
                "container-event"
            ]
        );
        assert_eq!(served.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn open_reports_api_errors() {
        let body = br#"{"cause":"x","message":"events are broken","response":500}"#;
        let resp = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            String::from_utf8_lossy(body)
        )
        .into_bytes();
        let (path, _) = fake_podman(vec![resp]);
        let err = Client::new(path.clone()).events().err().unwrap();
        std::fs::remove_file(&path).ok();
        match err {
            Error::Api { status, message } => {
                assert_eq!(status, 500);
                assert_eq!(message, "events are broken");
            }
            other => panic!("unexpected error {other:?}"),
        }
    }

    #[test]
    fn watch_without_a_client_keeps_retrying_until_stopped() {
        let stop = AtomicBool::new(false);
        let updates = Mutex::new(Vec::new());
        let calls = AtomicUsize::new(0);
        watch(
            || {
                if calls.fetch_add(1, Ordering::Relaxed) >= 2 {
                    stop.store(true, Ordering::Relaxed);
                }
                None
            },
            &stop,
            |u| updates.lock().unwrap().push(u),
        );
        // The outage is reported once, not on every retry.
        assert_eq!(updates.lock().unwrap().len(), 1);
        assert!(matches!(
            updates.lock().unwrap()[0],
            Update::Disconnected(_)
        ));
    }
}
