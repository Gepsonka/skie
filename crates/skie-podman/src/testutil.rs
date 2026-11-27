//! Fake Podman socket for client unit tests.

use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    thread,
};

use crate::Client;

pub fn ok(body: &str) -> String {
    reply(200, "OK", body)
}

pub fn reply(status: u16, reason: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Serves `responses` in order, one per connection (the client opens a connection per request),
/// on a fresh unix socket. The handle yields every raw request the server saw, head and body.
pub fn serve(name: &str, responses: Vec<String>) -> (Client, thread::JoinHandle<Vec<String>>) {
    // Unix socket paths are limited to ~104 bytes on macOS, so keep this short.
    let path = std::env::temp_dir().join(format!("skie-t-{name}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let client = Client::new(&path);
    let handle = thread::spawn(move || {
        let mut seen = Vec::new();
        for response in responses {
            let (mut conn, _) = listener.accept().unwrap();
            seen.push(read_request(&mut conn));
            conn.write_all(response.as_bytes()).unwrap();
        }
        let _ = std::fs::remove_file(&path);
        seen
    });
    (client, handle)
}

fn read_request(conn: &mut impl Read) -> String {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = conn.read(&mut buf).unwrap();
        raw.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&raw);
        if let Some(head_end) = text.find("\r\n\r\n") {
            let len = text[..head_end]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if raw.len() >= head_end + 4 + len {
                break;
            }
        }
        if n == 0 {
            break;
        }
    }
    String::from_utf8_lossy(&raw).into_owned()
}
