use std::{
    path::{Path, PathBuf},
    time::Duration,
};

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

    /// Last `tail` log lines of a container (stdout and stderr interleaved).
    pub fn container_logs(&self, id: &str, tail: u32) -> Result<String> {
        let resp = self.send(
            "GET",
            &format!("/libpod/containers/{id}/logs?stdout=true&stderr=true&tail={tail}"),
            None,
        )?;
        Ok(demux_logs(&resp.body))
    }

    /// Pretty-printed `podman inspect` JSON for a container.
    pub fn inspect_container(&self, id: &str) -> Result<String> {
        let value: serde_json::Value = self.get_json(&format!("/libpod/containers/{id}/json"))?;
        Ok(serde_json::to_string_pretty(&value)?)
    }

    /// Pulls an image, blocking until the pull finishes (can take minutes).
    pub fn pull_image(&self, reference: &str) -> Result<()> {
        let reference = qualify_image_ref(reference);
        let resp = self.send_with_timeout(
            "POST",
            &format!(
                "/libpod/images/pull?reference={}&quiet=false",
                url_encode(&reference)
            ),
            None,
            Duration::from_secs(600),
        )?;
        // The body is a stream of JSON objects; failures arrive in-band as {"error": "..."}.
        let text = String::from_utf8_lossy(&resp.body);
        for line in text.lines() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line)
                && let Some(err) = v.get("error").and_then(|e| e.as_str())
                && !err.is_empty()
            {
                return Err(Error::Api {
                    status: 500,
                    message: err.to_owned(),
                });
            }
        }
        Ok(())
    }

    /// Creates a container from `spec`, optionally starting it. Returns the new container id.
    pub fn run_container(&self, spec: &RunSpec, start: bool) -> Result<String> {
        let body = serde_json::to_vec(&spec.to_json())?;
        let resp = self.send("POST", "/libpod/containers/create", Some(&body))?;
        let created: serde_json::Value = serde_json::from_slice(&resp.body)?;
        let id = created
            .get("Id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Protocol("create response had no Id".into()))?
            .to_owned();
        if start {
            self.start_container(&id)?;
        }
        Ok(id)
    }

    pub(crate) fn get_json<T: DeserializeOwned>(&self, target: &str) -> Result<T> {
        let resp = self.send("GET", target, None)?;
        Ok(serde_json::from_slice(&resp.body)?)
    }

    pub(crate) fn send(
        &self,
        method: &str,
        target: &str,
        body: Option<&[u8]>,
    ) -> Result<http::Response> {
        self.send_with_timeout(method, target, body, http::DEFAULT_TIMEOUT)
    }

    pub(crate) fn send_with_timeout(
        &self,
        method: &str,
        target: &str,
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<http::Response> {
        let target = format!("{API_PREFIX}{target}");
        let resp = http::request(&self.socket, method, &target, body, timeout)?;
        Self::check(resp)
    }

    /// Like `send_with_timeout`, with an explicit `Content-Type` for the request body.
    pub(crate) fn send_typed(
        &self,
        method: &str,
        target: &str,
        body: Option<&[u8]>,
        content_type: &str,
        timeout: Duration,
    ) -> Result<http::Response> {
        let target = format!("{API_PREFIX}{target}");
        let resp = http::request_typed(&self.socket, method, &target, body, content_type, timeout)?;
        Self::check(resp)
    }

    fn check(resp: http::Response) -> Result<http::Response> {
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

/// What to run: the subset of Podman's SpecGenerator that the "Run image" form edits.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunSpec {
    pub image: String,
    pub name: String,
    /// `(host_port, container_port)` pairs, published over TCP.
    pub ports: Vec<(u16, u16)>,
    pub env: Vec<(String, String)>,
    /// Overrides the image's command when non-empty.
    pub command: Vec<String>,
    pub remove_on_exit: bool,
}

impl RunSpec {
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::{Map, Value, json};
        let mut m = Map::new();
        m.insert("image".into(), json!(qualify_image_ref(&self.image)));
        if !self.name.is_empty() {
            m.insert("name".into(), json!(self.name));
        }
        if !self.ports.is_empty() {
            let ports: Vec<Value> = self
                .ports
                .iter()
                .map(|(h, c)| json!({"host_port": h, "container_port": c, "protocol": "tcp"}))
                .collect();
            m.insert("portmappings".into(), Value::Array(ports));
        }
        if !self.env.is_empty() {
            let env: Map<String, Value> = self
                .env
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            m.insert("env".into(), Value::Object(env));
        }
        if !self.command.is_empty() {
            m.insert("command".into(), json!(self.command));
        }
        if self.remove_on_exit {
            m.insert("remove".into(), json!(true));
        }
        Value::Object(m)
    }
}

/// `nginx` -> `docker.io/library/nginx`, `me/app` -> `docker.io/me/app`; fully qualified refs pass through.
pub fn qualify_image_ref(reference: &str) -> String {
    let r = reference.trim();
    match r.split_once('/') {
        None => format!("docker.io/library/{r}"),
        Some((first, _)) if first.contains('.') || first.contains(':') || first == "localhost" => {
            r.to_owned()
        }
        Some(_) => format!("docker.io/{r}"),
    }
}

pub(crate) fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Podman multiplexes stdout/stderr with 8-byte frame headers (`[stream,0,0,0,len_be32]`) unless
/// the container has a TTY, in which case the log is raw. Handle both.
pub(crate) fn demux_logs(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut rest = raw;
    while rest.len() >= 8 && rest[0] <= 2 && rest[1..4] == [0, 0, 0] {
        let len = u32::from_be_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
        let end = (8 + len).min(rest.len());
        out.extend_from_slice(&rest[8..end]);
        rest = &rest[end..];
    }
    if out.is_empty() && !raw.is_empty() {
        return String::from_utf8_lossy(raw).into_owned();
    }
    String::from_utf8_lossy(&out).into_owned()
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
    fn demuxes_framed_and_raw_logs() {
        let mut framed = vec![1, 0, 0, 0, 0, 0, 0, 3];
        framed.extend_from_slice(b"hi\n");
        framed.extend_from_slice(&[2, 0, 0, 0, 0, 0, 0, 4]);
        framed.extend_from_slice(b"err\n");
        assert_eq!(demux_logs(&framed), "hi\nerr\n");
        assert_eq!(demux_logs(b"plain tty output\n"), "plain tty output\n");
        assert_eq!(demux_logs(b""), "");
    }

    #[test]
    fn qualifies_image_refs() {
        assert_eq!(qualify_image_ref("nginx"), "docker.io/library/nginx");
        assert_eq!(
            qualify_image_ref(" nginx:alpine "),
            "docker.io/library/nginx:alpine"
        );
        assert_eq!(qualify_image_ref("me/app:1"), "docker.io/me/app:1");
        assert_eq!(qualify_image_ref("quay.io/x/y"), "quay.io/x/y");
        assert_eq!(
            qualify_image_ref("localhost:5000/app"),
            "localhost:5000/app"
        );
    }

    #[test]
    fn run_spec_json() {
        let spec = RunSpec {
            image: "nginx".into(),
            name: "web".into(),
            ports: vec![(8080, 80)],
            env: vec![("A".into(), "b".into())],
            command: vec![],
            remove_on_exit: false,
        };
        let v = spec.to_json();
        assert_eq!(v["image"], "docker.io/library/nginx");
        assert_eq!(v["portmappings"][0]["host_port"], 8080);
        assert_eq!(v["env"]["A"], "b");
        assert!(v.get("command").is_none() && v.get("remove").is_none());
    }

    #[test]
    fn missing_socket_is_unreachable() {
        let err = Client::new("/nonexistent/skie.sock").ping().unwrap_err();
        assert!(err.is_unreachable());
    }
}
