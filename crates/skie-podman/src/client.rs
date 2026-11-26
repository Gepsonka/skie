use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use crate::{
    error::{Error, Result},
    http,
    models::{Container, Image, Info, Network, Pod, Volume},
};

/// Podman only serves `/libpod/*` (other than `_ping`) under a versioned prefix.
const API_PREFIX: &str = "/v5.0.0";

/// Blocking client for the libpod REST API. Cheap to clone; run calls on a background thread.
#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn ping(&self) -> Result<()> {
        self.send("GET", "/libpod/_ping", None).map(|_| ())
    }

    pub fn info(&self) -> Result<Info> {
        self.get_json("/libpod/info")
    }

    pub fn containers(&self) -> Result<Vec<Container>> {
        self.get_json("/libpod/containers/json?all=true")
    }

    pub fn images(&self) -> Result<Vec<Image>> {
        self.get_json("/libpod/images/json")
    }

    pub fn pods(&self) -> Result<Vec<Pod>> {
        self.get_json("/libpod/pods/json")
    }

    pub fn volumes(&self) -> Result<Vec<Volume>> {
        self.get_json("/libpod/volumes/json")
    }

    pub fn networks(&self) -> Result<Vec<Network>> {
        self.get_json("/libpod/networks/json")
    }

    pub fn start_container(&self, id: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/containers/{id}/start"), None)
            .map(|_| ())
    }

    pub fn stop_container(&self, id: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/containers/{id}/stop"), None)
            .map(|_| ())
    }

    pub fn restart_container(&self, id: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/containers/{id}/restart"), None)
            .map(|_| ())
    }

    pub fn remove_container(&self, id: &str, force: bool) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/containers/{id}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    pub fn remove_image(&self, id: &str, force: bool) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/images/{id}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    pub fn remove_volume(&self, name: &str, force: bool) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/volumes/{name}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    pub fn remove_network(&self, name: &str, force: bool) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/networks/{name}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    pub fn start_pod(&self, id: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/pods/{id}/start"), None)
            .map(|_| ())
    }

    pub fn stop_pod(&self, id: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/pods/{id}/stop"), None)
            .map(|_| ())
    }

    pub fn remove_pod(&self, id: &str, force: bool) -> Result<()> {
        self.send("DELETE", &format!("/libpod/pods/{id}?force={force}"), None)
            .map(|_| ())
    }

    fn get_json<T: DeserializeOwned>(&self, target: &str) -> Result<T> {
        let resp = self.send("GET", target, None)?;
        Ok(serde_json::from_slice(&resp.body)?)
    }

    fn send(&self, method: &str, target: &str, body: Option<&[u8]>) -> Result<http::Response> {
        let target = format!("{API_PREFIX}{target}");
        let resp = http::request(&self.socket, method, &target, body)?;
        if (200..300).contains(&resp.status) {
            Ok(resp)
        } else {
            Err(Error::Api {
                status: resp.status,
                message: api_message(&resp.body),
            })
        }
    }
}

/// Podman error bodies look like `{"cause":"...","message":"...","response":404}`.
fn api_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::net::UnixListener,
        thread,
    };

    /// Serves exactly one canned HTTP response on a fresh unix socket and returns the
    /// client plus a handle yielding the raw request the server saw.
    fn serve_once(name: &str, response: &'static str) -> (Client, thread::JoinHandle<String>) {
        // Unix socket paths are limited to ~104 bytes on macOS, so keep this short.
        let path = std::env::temp_dir().join(format!("skie-{name}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(response.as_bytes()).unwrap();
            let _ = std::fs::remove_file(&path);
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let client = Client::new(
            std::env::temp_dir().join(format!("skie-{name}-{}.sock", std::process::id())),
        );
        (client, handle)
    }

    #[test]
    fn lists_containers_over_a_socket() {
        let body = r#"[{"Id":"abcdef0123456789","Names":["db"],"State":"exited"}]"#;
        let response: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (client, server) = serve_once("list", response);
        let containers = client.containers().unwrap();
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].name(), "db");
        let request = server.join().unwrap();
        assert!(request.starts_with("GET /v5.0.0/libpod/containers/json?all=true HTTP/1.1"));
    }

    #[test]
    fn surfaces_api_errors() {
        let body =
            r#"{"cause":"no such container","message":"no container with ID x","response":404}"#;
        let response: &'static str = Box::leak(
            format!(
                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (client, server) = serve_once("err", response);
        match client.start_container("x") {
            Err(Error::Api {
                status: 404,
                message,
            }) => assert_eq!(message, "no container with ID x"),
            other => panic!("unexpected: {other:?}"),
        }
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("POST /v5.0.0/libpod/containers/x/start")
        );
    }

    #[test]
    fn missing_socket_is_unreachable() {
        let err = Client::new("/nonexistent/skie.sock").ping().unwrap_err();
        assert!(err.is_unreachable());
    }
}
