//! Incremental (streaming) HTTP over the Podman unix socket.
//!
//! [`http::request`](crate::http) reads a whole response up to EOF, which is useless for
//! endpoints that never end (`logs?follow=true`) or that hijack the connection (`exec/start`).
//! This module reads the response head first and then exposes the body as a [`Read`] that yields
//! bytes as they arrive: chunked transfer-encoding is decoded on the fly, and an upgraded
//! connection is handed over raw.
//!
//! Cancellation works by shutting the socket down from another thread ([`CancelHandle`]), which
//! makes a blocked `read` return immediately.

use std::{
    fmt::Write as _,
    io::{self, BufRead as _, BufReader, Read, Write as _},
    net::Shutdown,
    path::Path,
    sync::Arc,
};

use crate::{
    error::{Error, Result},
    transport::{self, Conn},
};

/// Stops a streaming request from another thread by shutting the socket down.
#[derive(Debug, Clone)]
pub struct CancelHandle(Arc<Conn>);

impl CancelHandle {
    pub fn cancel(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// The parsed status line and headers of a response, plus any body bytes read along with them.
#[derive(Debug)]
pub struct Head {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub leftover: Vec<u8>,
}

impl Head {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Connects and sends a request, returning the stream and the parsed response head.
/// `headers` are extra `(name, value)` pairs appended to the request.
pub fn open(
    socket: &Path,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
    headers: &[(&str, &str)],
) -> Result<(Conn, Head)> {
    let mut stream = transport::connect(socket).map_err(|source| Error::Connect {
        path: socket.to_path_buf(),
        source,
    })?;
    stream.write_all(&build_request(method, target, body, headers))?;
    if let Some(b) = body {
        stream.write_all(b)?;
    }
    stream.flush()?;
    let head = read_head(&mut stream)?;
    Ok((stream, head))
}

pub fn build_request(
    method: &str,
    target: &str,
    body: Option<&[u8]>,
    headers: &[(&str, &str)],
) -> Vec<u8> {
    let mut head = format!("{method} {target} HTTP/1.1\r\nHost: d\r\nUser-Agent: skie\r\n");
    for (k, v) in headers {
        let _ = write!(head, "{k}: {v}\r\n");
    }
    match body {
        Some(b) => {
            let _ = write!(
                head,
                "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                b.len()
            );
        }
        None if matches!(method, "POST" | "PUT") => head.push_str("Content-Length: 0\r\n\r\n"),
        None => head.push_str("\r\n"),
    }
    head.into_bytes()
}

/// Reads from `r` until the response head is complete.
pub fn read_head(r: &mut impl Read) -> Result<Head> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 1024];
    loop {
        let mut raw = [httparse::EMPTY_HEADER; 64];
        let mut parsed = httparse::Response::new(&mut raw);
        match parsed
            .parse(&buf)
            .map_err(|e| Error::Protocol(e.to_string()))?
        {
            httparse::Status::Complete(n) => {
                let status = parsed
                    .code
                    .ok_or_else(|| Error::Protocol("missing status code".into()))?;
                let headers = parsed
                    .headers
                    .iter()
                    .map(|h| {
                        (
                            h.name.to_owned(),
                            String::from_utf8_lossy(h.value).trim().to_owned(),
                        )
                    })
                    .collect();
                return Ok(Head {
                    status,
                    headers,
                    leftover: buf.split_off(n),
                });
            }
            httparse::Status::Partial => {
                let n = r.read(&mut chunk)?;
                if n == 0 {
                    return Err(Error::Protocol("response ended inside the headers".into()));
                }
                buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
            }
        }
    }
}

/// Replays bytes that were read past the response head before reading from the stream.
pub struct Prefixed<R> {
    prefix: io::Cursor<Vec<u8>>,
    inner: R,
}

impl<R> Prefixed<R> {
    pub const fn new(prefix: Vec<u8>, inner: R) -> Self {
        Self {
            prefix: io::Cursor::new(prefix),
            inner,
        }
    }
}

impl<R: Read> Read for Prefixed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.prefix.read(buf)?;
        if n > 0 {
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

/// Decodes `Transfer-Encoding: chunked` incrementally: `read` returns as soon as any chunk
/// data is available instead of waiting for the whole body.
pub struct ChunkedReader<R: Read> {
    inner: BufReader<R>,
    /// Bytes left in the current chunk.
    remaining: usize,
    done: bool,
}

impl<R: Read> ChunkedReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner: BufReader::new(inner),
            remaining: 0,
            done: false,
        }
    }

    fn read_size_line(&mut self) -> io::Result<usize> {
        let mut line = String::new();
        if self.inner.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let size = line.split(';').next().unwrap_or("").trim();
        usize::from_str_radix(size, 16).map_err(|_err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bad chunk size {size:?}"),
            )
        })
    }
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let size = self.read_size_line()?;
            if size == 0 {
                self.done = true;
                return Ok(0);
            }
            self.remaining = size;
        }
        let want = buf.len().min(self.remaining);
        let n = self.inner.read(buf.split_at_mut(want).0)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.remaining -= n;
        if self.remaining == 0 {
            // Consume the CRLF that terminates the chunk data.
            let mut crlf = [0_u8; 2];
            self.inner.read_exact(&mut crlf)?;
        }
        Ok(n)
    }
}

/// Body reader for a streaming response, chosen from the response headers.
pub fn body_reader(stream: Conn, head: &mut Head) -> Box<dyn Read + Send + 'static> {
    let inner = Prefixed::new(std::mem::take(&mut head.leftover), stream);
    let chunked = head
        .header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    if chunked {
        return Box::new(ChunkedReader::new(inner));
    }
    match head
        .header("content-length")
        .and_then(|v| v.parse::<u64>().ok())
    {
        Some(len) => Box::new(inner.take(len)),
        None => Box::new(inner),
    }
}

pub fn cancel_handle(stream: &Conn) -> Result<CancelHandle> {
    Ok(CancelHandle(Arc::new(stream.try_clone()?)))
}

/// Splits Podman's multiplexed stdout/stderr stream back into payloads.
///
/// Frames look like `[stream,0,0,0,len_be32]payload` and may be split across reads. A stream
/// whose first bytes don't look like a frame header (containers with a TTY) is passed through
/// untouched.
#[derive(Debug, Default)]
pub struct Demuxer {
    mode: Option<Mode>,
    buf: Vec<u8>,
    /// Payload bytes still owed by the current frame.
    owed: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Framed,
    Raw,
}

impl Demuxer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds `data` and appends the decoded payload bytes (stdout and stderr, in order) to `out`.
    pub fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        if self.mode.is_none() {
            self.buf.extend_from_slice(data);
            // Decide as early as the bytes allow so short TTY output isn't held back.
            self.mode = decide(&self.buf);
            if self.mode.is_none() {
                return;
            }
            let pending = std::mem::take(&mut self.buf);
            return self.push_decided(&pending, out);
        }
        self.push_decided(data, out);
    }

    /// Flushes bytes that are still waiting for a mode decision (end of stream).
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if self.mode.is_none() {
            out.append(&mut self.buf);
        }
    }

    fn push_decided(&mut self, data: &[u8], out: &mut Vec<u8>) {
        if self.mode == Some(Mode::Raw) {
            out.extend_from_slice(data);
            return;
        }
        let mut data = data;
        loop {
            if self.owed > 0 {
                let take = self.owed.min(data.len());
                let (payload, rest) = data.split_at(take);
                out.extend_from_slice(payload);
                self.owed -= take;
                data = rest;
                if self.owed > 0 {
                    return;
                }
            }
            // Gather a header, possibly across pushes.
            let need = 8 - self.buf.len();
            let take = need.min(data.len());
            let (header_part, rest) = data.split_at(take);
            self.buf.extend_from_slice(header_part);
            data = rest;
            let Ok::<[u8; 8], _>([_, _, _, _, a, b, c, d]) = self.buf.as_slice().try_into() else {
                return;
            };
            self.owed = u32::from_be_bytes([a, b, c, d]) as usize;
            self.buf.clear();
            if data.is_empty() && self.owed == 0 {
                return;
            }
        }
    }
}

/// `Some(Raw)` as soon as a byte rules out a frame header, `Some(Framed)` once a whole valid
/// header is present, `None` while the bytes so far still fit a header.
fn decide(b: &[u8]) -> Option<Mode> {
    if b.first().is_some_and(|&s| s > 2) || b.iter().skip(1).take(3).any(|&x| x != 0) {
        return Some(Mode::Raw);
    }
    (b.len() >= 8).then_some(Mode::Framed)
}

/// A live `logs?follow=true` response: demuxed log bytes as they arrive, until the container's
/// log ends, the connection drops or [`CancelHandle::cancel`] is called.
pub struct LogStream {
    body: Box<dyn Read + Send + 'static>,
    demux: Demuxer,
    cancel: CancelHandle,
    finished: bool,
}

impl LogStream {
    pub(crate) fn new(body: Box<dyn Read + Send + 'static>, cancel: CancelHandle) -> Self {
        Self {
            body,
            demux: Demuxer::new(),
            cancel,
            finished: false,
        }
    }

    /// A handle that unblocks [`read_chunk`](Self::read_chunk) from any thread.
    #[must_use]
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// Blocks until more log output is available. `Ok(None)` means the stream ended
    /// (including after cancellation).
    ///
    /// # Errors
    ///
    /// Returns an error if reading the connection fails for a reason other than the peer or a
    /// cancellation closing it.
    pub fn read_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let mut raw = [0_u8; 16 * 1024];
        while !self.finished {
            let n = match self.body.read(&mut raw) {
                Ok(n) => n,
                // A shutdown socket surfaces as a reset/EOF-ish error: treat it as the end.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::BrokenPipe
                            | io::ErrorKind::NotConnected
                    ) =>
                {
                    0
                }
                Err(e) => return Err(e.into()),
            };
            let mut out = Vec::new();
            if n == 0 {
                self.finished = true;
                self.demux.finish(&mut out);
            } else {
                self.demux.push(raw.get(..n).unwrap_or_default(), &mut out);
            }
            if !out.is_empty() {
                return Ok(Some(out));
            }
        }
        Ok(None)
    }
}

impl Iterator for LogStream {
    type Item = Result<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        self.read_chunk().transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(stream: u8, payload: &[u8]) -> Vec<u8> {
        let mut f = vec![stream, 0, 0, 0];
        f.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    #[test]
    fn parses_head_and_keeps_leftover() {
        let mut raw: &[u8] =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nX-Y: z\r\n\r\n5\r\nhello\r\n";
        let head = read_head(&mut raw).unwrap();
        assert_eq!(head.status, 200);
        assert_eq!(head.header("x-y"), Some("z"));
        assert_eq!(head.leftover, b"5\r\nhello\r\n");
    }

    #[test]
    fn head_cut_short_is_an_error() {
        let mut raw: &[u8] = b"HTTP/1.1 200 OK\r\nCont";
        assert!(read_head(&mut raw).is_err());
    }

    /// Hands out the wrapped data in tiny reads to prove decoding is incremental.
    struct Trickle<'a>(&'a [u8], usize);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.1.min(buf.len()).min(self.0.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn chunked_reader_decodes_across_tiny_reads() {
        let raw = b"5\r\nhello\r\n7;ext=1\r\n, world\r\n0\r\n\r\n";
        for step in [1, 2, 3, 100] {
            let mut r = ChunkedReader::new(Trickle(raw, step));
            let mut out = String::new();
            r.read_to_string(&mut out).unwrap();
            assert_eq!(out, "hello, world", "step {step}");
        }
    }

    #[test]
    fn chunked_reader_yields_before_the_body_ends() {
        // One chunk, then the connection hangs: the first read must still return the data.
        let raw = b"4\r\nping\r\n";
        let mut r = ChunkedReader::new(&raw[..]);
        let mut buf = [0_u8; 16];
        let n = r.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"ping");
    }

    #[test]
    fn chunked_reader_rejects_garbage_sizes() {
        let mut r = ChunkedReader::new(&b"zz\r\nhello"[..]);
        assert!(r.read(&mut [0_u8; 8]).is_err());
    }

    #[test]
    fn demuxes_frames_split_anywhere() {
        let mut wire = frame(1, b"hello ");
        wire.extend(frame(2, b"world\n"));
        wire.extend(frame(1, b""));
        wire.extend(frame(1, b"done\n"));
        for step in [1, 3, 8, 9, 1000] {
            let mut d = Demuxer::new();
            let mut out = Vec::new();
            for piece in wire.chunks(step) {
                d.push(piece, &mut out);
            }
            d.finish(&mut out);
            assert_eq!(out, b"hello world\ndone\n", "step {step}");
        }
    }

    #[test]
    fn demuxer_passes_tty_output_through() {
        let mut d = Demuxer::new();
        let mut out = Vec::new();
        d.push(b"plain tty output, long enough\n", &mut out);
        d.push(b"more\n", &mut out);
        assert_eq!(out, b"plain tty output, long enough\nmore\n");
    }

    #[test]
    fn demuxer_emits_short_raw_output_immediately() {
        let mut d = Demuxer::new();
        let mut out = Vec::new();
        d.push(b"hi\n", &mut out);
        assert_eq!(out, b"hi\n");
    }

    #[test]
    fn demuxer_flushes_ambiguous_prefix_on_finish() {
        let mut d = Demuxer::new();
        let mut out = Vec::new();
        d.push(&[1, 0, 0], &mut out);
        assert!(out.is_empty());
        d.finish(&mut out);
        assert_eq!(out, [1, 0, 0]);
    }

    #[test]
    fn builds_requests() {
        let r = build_request("POST", "/x", None, &[("Connection", "Upgrade")]);
        let s = String::from_utf8(r).unwrap();
        assert!(s.starts_with("POST /x HTTP/1.1\r\n"));
        assert!(s.contains("Connection: Upgrade\r\n"));
        assert!(s.ends_with("Content-Length: 0\r\n\r\n"));
        let r = build_request("POST", "/x", Some(b"{}"), &[]);
        assert!(String::from_utf8(r).unwrap().contains("Content-Length: 2"));
    }
}
