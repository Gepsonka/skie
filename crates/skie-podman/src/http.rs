//! A deliberately tiny blocking HTTP/1.1 client for the Podman API socket or named pipe.
//!
//! Every request sends `Connection: close`, so the response is simply everything up to EOF.
//! That keeps framing trivial (no keep-alive state machine) and is plenty for the
//! request/response style endpoints the UI uses. Streaming endpoints (logs, events, stats)
//! will get their own incremental reader later.

use std::{
    fmt::Write as _,
    io::{Read as _, Write as _},
    path::Path,
    time::Duration,
};

use crate::{
    error::{Error, Result},
    transport,
};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(found, _)| found.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub fn request(
    socket: &Path,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Response> {
    request_full(
        socket,
        method,
        target,
        &[],
        body,
        "application/json",
        timeout,
    )
}

/// Like [`request`], with an explicit `Content-Type` for the body (e.g. `application/yaml`).
pub fn request_typed(
    socket: &Path,
    method: &str,
    target: &str,
    body: Option<&[u8]>,
    content_type: &str,
    timeout: Duration,
) -> Result<Response> {
    request_full(socket, method, target, &[], body, content_type, timeout)
}

/// Like [`request`], with extra request headers (e.g. `X-Registry-Auth`). Header values are
/// never logged or included in errors.
pub fn request_with_headers(
    socket: &Path,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Response> {
    request_full(
        socket,
        method,
        target,
        headers,
        body,
        "application/json",
        timeout,
    )
}

fn request_full(
    socket: &Path,
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    content_type: &str,
    timeout: Duration,
) -> Result<Response> {
    let mut stream = transport::connect(socket).map_err(|source| Error::Connect {
        path: socket.to_path_buf(),
        source,
    })?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let head = request_head(method, target, headers, body, content_type);
    stream.write_all(head.as_bytes())?;
    if let Some(b) = body {
        stream.write_all(b)?;
    }
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    parse_response(&raw)
}

fn request_head(
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    content_type: &str,
) -> String {
    let mut head = format!(
        "{method} {target} HTTP/1.1\r\nHost: d\r\nUser-Agent: skie\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    for (name, value) in headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    match body {
        Some(b) => {
            let _ = write!(
                head,
                "Content-Type: {content_type}\r\nContent-Length: {}\r\n\r\n",
                b.len()
            );
        }
        None if matches!(method, "POST" | "PUT") => head.push_str("Content-Length: 0\r\n\r\n"),
        None => head.push_str("\r\n"),
    }
    head
}

pub fn parse_response(raw: &[u8]) -> Result<Response> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Response::new(&mut headers);
    let head_len = match parsed
        .parse(raw)
        .map_err(|e| Error::Protocol(e.to_string()))?
    {
        httparse::Status::Complete(n) => n,
        httparse::Status::Partial => {
            return Err(Error::Protocol("response ended inside the headers".into()));
        }
    };
    let status = parsed
        .code
        .ok_or_else(|| Error::Protocol("missing status code".into()))?;

    let header = |name: &str| {
        parsed
            .headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .and_then(|h| std::str::from_utf8(h.value).ok())
    };
    let rest = raw.get(head_len..).unwrap_or_default();
    let body = if header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(rest)?
    } else if let Some(len) = header("content-length").and_then(|v| v.trim().parse::<usize>().ok())
    {
        rest.split_at(len.min(rest.len())).0.to_vec()
    } else {
        rest.to_vec()
    };
    let headers = parsed
        .headers
        .iter()
        .filter_map(|h| {
            Some((
                h.name.to_owned(),
                std::str::from_utf8(h.value).ok()?.to_owned(),
            ))
        })
        .collect();
    Ok(Response {
        status,
        headers,
        body,
    })
}

pub fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end =
            find_crlf(data).ok_or_else(|| Error::Protocol("truncated chunk size line".into()))?;
        let (line_bytes, after_line) = data.split_at(line_end);
        let line = std::str::from_utf8(line_bytes)
            .map_err(|_err| Error::Protocol("non-utf8 chunk size".into()))?;
        let size_str = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_err| Error::Protocol(format!("bad chunk size {size_str:?}")))?;
        // `find_crlf` found two bytes at `line_end`, so the CRLF is always there to skip.
        data = after_line.get(2..).unwrap_or_default();
        if size == 0 {
            return Ok(out);
        }
        let Some((chunk, after_chunk)) = data.split_at_checked(size) else {
            return Err(Error::Protocol("truncated chunk body".into()));
        };
        out.extend_from_slice(chunk);
        data = after_chunk;
        data = data.strip_prefix(b"\r\n").unwrap_or(data);
    }
}

fn find_crlf(data: &[u8]) -> Option<usize> {
    data.windows(2).position(|w| w == b"\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_length_body() {
        let raw =
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\n\r\nhello-extra";
        let r = parse_response(raw).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello");
    }

    #[test]
    fn parses_chunked_body() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;ext=1\r\n world\r\n0\r\n\r\n";
        let r = parse_response(raw).unwrap();
        assert_eq!(r.body, b"hello world");
    }

    #[test]
    fn reads_to_eof_without_framing_headers() {
        let raw = b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n{\"message\":\"nope\"}";
        let r = parse_response(raw).unwrap();
        assert_eq!(r.status, 404);
        assert_eq!(r.body, b"{\"message\":\"nope\"}");
    }

    #[test]
    fn truncated_headers_are_an_error() {
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Le").is_err());
    }
}
