//! Incremental HTTP/1.1 reader for long-running endpoints whose body is a stream of JSON lines
//! (image pull/push, build). The request/response client in `http.rs` buffers until EOF; this one
//! hands body bytes to a callback as they arrive and can upload a request body straight from a file.
//!
//! This module is intentionally self-contained so it does not depend on `http.rs` internals.

use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Read as _, Write as _},
    path::Path,
    time::Duration,
};

use crate::{
    error::{Error, Result},
    transport,
};

/// The request body of a streaming call.
pub enum Payload {
    Empty,
    /// A `application/x-tar` body read from the start of a file (`len` bytes).
    Tar(File, u64),
}

pub struct StreamRequest<'a> {
    pub method: &'a str,
    /// Request target including the API version prefix and query string.
    pub target: &'a str,
    pub headers: &'a [(&'a str, String)],
    pub payload: Payload,
    /// Maximum silence between two reads (a quiet `RUN` step in a build can last minutes).
    pub idle_timeout: Duration,
}

/// Sends the request and feeds the *decoded* body of a 2xx response to `on_body` as it arrives.
/// A non-2xx response is read to the end and returned as [`Error::Api`]; a body that stops before
/// its announced end is an [`Error::Protocol`].
pub fn stream(socket: &Path, req: StreamRequest<'_>, on_body: &mut dyn FnMut(&[u8])) -> Result<()> {
    try_stream(socket, req, &mut |chunk| {
        on_body(chunk);
        Ok(())
    })
}

/// Like [`stream`], but an error from `on_body` ends the call (and the connection).
pub fn try_stream(
    socket: &Path,
    mut req: StreamRequest<'_>,
    on_body: &mut dyn FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let mut conn = transport::connect(socket).map_err(|source| Error::Connect {
        path: socket.to_path_buf(),
        source,
    })?;
    conn.set_read_timeout(Some(req.idle_timeout))?;
    conn.set_write_timeout(Some(req.idle_timeout))?;

    // A failed write usually means the server already answered (and hung up); read that answer.
    let write_result = send_request(&mut conn, &mut req);

    let mut reader = ResponseReader::default();
    let mut buf = [0_u8; 16 * 1024];
    let mut error_body: Vec<u8> = Vec::new();
    let complete = loop {
        let n = match conn.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset && reader.status.is_some() => 0,
            Err(e) => return Err(Error::Io(e)),
        };
        if n == 0 {
            break reader.ends_with_connection();
        }
        let mut decoded = Vec::new();
        let finished = reader.feed(buf.get(..n).unwrap_or_default(), &mut decoded)?;
        match reader.status {
            Some(s) if (200..300).contains(&s) => {
                if !decoded.is_empty() {
                    on_body(&decoded)?;
                }
            }
            Some(_) => error_body.extend_from_slice(&decoded),
            None => {}
        }
        if finished {
            break true;
        }
    };

    match reader.status {
        Some(s) if (200..300).contains(&s) && !complete => Err(Error::Protocol(
            "the connection closed before the response was complete".into(),
        )),
        Some(s) if (200..300).contains(&s) => Ok(()),
        Some(status) => Err(Error::Api {
            status,
            message: crate::client::api_message(&error_body),
        }),
        None => match write_result {
            Err(e) => Err(Error::Io(e)),
            Ok(()) => Err(Error::Protocol(
                "connection closed before a response".into(),
            )),
        },
    }
}

fn send_request(conn: &mut transport::Conn, req: &mut StreamRequest<'_>) -> io::Result<()> {
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: d\r\nUser-Agent: skie\r\nAccept: application/json\r\nConnection: close\r\n",
        req.method, req.target
    );
    for (name, value) in req.headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    match &req.payload {
        Payload::Empty => head.push_str("Content-Length: 0\r\n\r\n"),
        Payload::Tar(_, len) => {
            let _ = write!(
                head,
                "Content-Type: application/x-tar\r\nContent-Length: {len}\r\n\r\n"
            );
        }
    }
    conn.write_all(head.as_bytes())?;
    if let Payload::Tar(file, len) = &mut req.payload {
        io::copy(&mut file.take(*len), conn)?;
    }
    conn.flush()
}

/// Parses the status line + headers, then decodes the body according to its framing.
#[derive(Default)]
pub struct ResponseReader {
    head: Vec<u8>,
    pub status: Option<u16>,
    body: Option<BodyDecoder>,
}

enum BodyDecoder {
    Chunked(ChunkedDecoder),
    Length(usize),
    UntilEof,
}

impl ResponseReader {
    /// Whether the body has no announced end, so that the end of the connection completes it.
    const fn ends_with_connection(&self) -> bool {
        matches!(self.body, Some(BodyDecoder::UntilEof))
    }

    /// Consumes `data`, appending decoded body bytes to `out`. Returns true when the body is complete.
    pub fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        if self.body.is_none() {
            self.head.extend_from_slice(data);
            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut parsed = httparse::Response::new(&mut headers);
            let head_len = match parsed
                .parse(&self.head)
                .map_err(|e| Error::Protocol(e.to_string()))?
            {
                httparse::Status::Complete(n) => n,
                httparse::Status::Partial => return Ok(false),
            };
            self.status = parsed.code;
            let header = |name: &str| {
                parsed
                    .headers
                    .iter()
                    .find(|h| h.name.eq_ignore_ascii_case(name))
                    .and_then(|h| std::str::from_utf8(h.value).ok())
            };
            self.body = Some(
                if header("transfer-encoding")
                    .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
                {
                    BodyDecoder::Chunked(ChunkedDecoder::default())
                } else if let Some(len) =
                    header("content-length").and_then(|v| v.trim().parse::<usize>().ok())
                {
                    BodyDecoder::Length(len)
                } else {
                    BodyDecoder::UntilEof
                },
            );
            let rest = self.head.split_off(head_len);
            self.head.clear();
            return self.feed_body(&rest, out);
        }
        self.feed_body(data, out)
    }

    fn feed_body(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        match self.body.as_mut() {
            Some(BodyDecoder::Chunked(c)) => c.feed(data, out),
            Some(BodyDecoder::Length(remaining)) => {
                let take = data.len().min(*remaining);
                out.extend_from_slice(data.split_at(take).0);
                *remaining -= take;
                Ok(*remaining == 0)
            }
            Some(BodyDecoder::UntilEof) => {
                out.extend_from_slice(data);
                Ok(false)
            }
            None => Ok(false),
        }
    }
}

#[derive(Default)]
pub struct ChunkedDecoder {
    state: ChunkState,
    line: Vec<u8>,
}

#[derive(Default)]
enum ChunkState {
    #[default]
    Size,
    Data(usize),
    /// Skipping the CRLF that follows chunk data.
    DataEnd,
    Done,
}

impl ChunkedDecoder {
    /// Incrementally decodes chunked framing. Returns true once the terminating chunk was seen.
    pub fn feed(&mut self, mut data: &[u8], out: &mut Vec<u8>) -> Result<bool> {
        while !data.is_empty() {
            match &mut self.state {
                ChunkState::Done => return Ok(true),
                ChunkState::Size => {
                    let Some((&byte, rest)) = data.split_first() else {
                        break;
                    };
                    data = rest;
                    if byte != b'\n' {
                        self.line.push(byte);
                        continue;
                    }
                    let line = std::mem::take(&mut self.line);
                    let text = std::str::from_utf8(&line)
                        .map_err(|_err| Error::Protocol("non-utf8 chunk size".into()))?;
                    let size_str = text.split(';').next().unwrap_or("").trim();
                    let size = usize::from_str_radix(size_str, 16)
                        .map_err(|_err| Error::Protocol(format!("bad chunk size {size_str:?}")))?;
                    // Trailers after the zero chunk are ignored.
                    self.state = if size == 0 {
                        ChunkState::Done
                    } else {
                        ChunkState::Data(size)
                    };
                }
                ChunkState::Data(remaining) => {
                    let take = data.len().min(*remaining);
                    let (chunk, rest) = data.split_at(take);
                    out.extend_from_slice(chunk);
                    data = rest;
                    *remaining -= take;
                    if *remaining == 0 {
                        self.state = ChunkState::DataEnd;
                    }
                }
                ChunkState::DataEnd => {
                    let Some((&byte, rest)) = data.split_first() else {
                        break;
                    };
                    data = rest;
                    if byte == b'\n' {
                        self.state = ChunkState::Size;
                    }
                }
            }
        }
        Ok(matches!(self.state, ChunkState::Done))
    }
}

/// Splits a byte stream into complete lines (JSON-lines framing), keeping the partial tail.
#[derive(Default)]
pub struct LineSplitter {
    buf: Vec<u8>,
}

impl LineSplitter {
    pub fn push(&mut self, data: &[u8], mut on_line: impl FnMut(&str)) {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if !text.is_empty() {
                on_line(text);
            }
        }
    }

    /// Flushes a final line that had no trailing newline.
    pub fn finish(&mut self, mut on_line: impl FnMut(&str)) {
        if !self.buf.is_empty() {
            let text = String::from_utf8_lossy(&self.buf).trim().to_owned();
            self.buf.clear();
            if !text.is_empty() {
                on_line(&text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_in_pieces(raw: &[u8], piece: usize) -> (Option<u16>, Vec<u8>, bool) {
        let mut reader = ResponseReader::default();
        let mut out = Vec::new();
        let mut finished = false;
        for part in raw.chunks(piece) {
            finished = reader.feed(part, &mut out).unwrap();
        }
        (reader.status, out, finished)
    }

    #[test]
    fn decodes_chunked_regardless_of_split_points() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nhello \r\n5;x=1\r\nworld\r\n0\r\n\r\n";
        for piece in [1, 2, 3, 7, 1000] {
            let (status, body, finished) = decode_in_pieces(raw, piece);
            assert_eq!(status, Some(200), "piece {piece}");
            assert_eq!(body, b"hello world", "piece {piece}");
            assert!(finished, "piece {piece}");
        }
    }

    #[test]
    fn decodes_content_length_and_eof_bodies() {
        let (status, body, finished) = decode_in_pieces(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\nabcdEXTRA",
            5,
        );
        assert_eq!(
            (status, body.as_slice(), finished),
            (Some(404), &b"abcd"[..], true)
        );

        let (_, body, finished) =
            decode_in_pieces(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nuntil eof", 4);
        assert_eq!(body, b"until eof");
        assert!(!finished);
    }

    #[test]
    fn rejects_bad_chunk_sizes() {
        let mut reader = ResponseReader::default();
        let mut out = Vec::new();
        assert!(
            reader
                .feed(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\nabc",
                    &mut out
                )
                .is_err()
        );
    }

    #[test]
    fn splits_lines_across_pushes() {
        let mut splitter = LineSplitter::default();
        let mut lines = Vec::new();
        splitter.push(b"{\"a\":1}\n{\"b\"", |l| lines.push(l.to_owned()));
        splitter.push(b":2}\n\n{\"c\":3}", |l| lines.push(l.to_owned()));
        splitter.finish(|l| lines.push(l.to_owned()));
        assert_eq!(lines, [r#"{"a":1}"#, r#"{"b":2}"#, r#"{"c":3}"#]);
    }
}
