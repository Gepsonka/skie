use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde::de::DeserializeOwned;

use crate::{
    error::{Error, Result},
    http,
    models::{Container, Image, Info, Network, Pod, Volume},
    run_spec::RunSpec,
    ssh::{self, SshConnection},
};

/// Podman only serves `/libpod/*` (other than `_ping`) under a versioned prefix.
pub const API_PREFIX: &str = "/v5.0.0";

/// Blocking client for the libpod REST API. Cheap to clone; run calls on a background thread.
#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
    ssh: Option<SshConnection>,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            ssh: None,
        }
    }

    /// Creates a client that reaches the Podman API through OpenSSH.
    ///
    /// # Errors
    ///
    /// Returns an error when the SSH connection fields are invalid.
    pub fn over_ssh(connection: SshConnection) -> Result<Self> {
        connection.validate()?;
        let socket = PathBuf::from(connection.display_url());
        Ok(Self {
            socket,
            ssh: Some(connection),
        })
    }

    #[must_use]
    pub const fn is_remote(&self) -> bool {
        self.ssh.is_some()
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Checks that the engine answers on the socket.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn ping(&self) -> Result<()> {
        self.ping_within(http::DEFAULT_TIMEOUT)
    }

    pub(crate) fn ping_within(&self, timeout: Duration) -> Result<()> {
        self.send_with_timeout("GET", "/libpod/_ping", None, timeout)
            .map(|_| ())
    }

    /// Engine and host information (`podman info`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn info(&self) -> Result<Info> {
        self.get_json("/libpod/info")
    }

    /// All containers, running or not.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn containers(&self) -> Result<Vec<Container>> {
        self.get_json("/libpod/containers/json?all=true")
    }

    /// All local images.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn images(&self) -> Result<Vec<Image>> {
        self.get_json("/libpod/images/json")
    }

    /// All pods.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn pods(&self) -> Result<Vec<Pod>> {
        self.get_json("/libpod/pods/json")
    }

    /// All volumes.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn volumes(&self) -> Result<Vec<Volume>> {
        self.get_json("/libpod/volumes/json")
    }

    /// All networks.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn networks(&self) -> Result<Vec<Network>> {
        self.get_json("/libpod/networks/json")
    }

    /// Starts a container. One that is paused goes on where it was.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn start_container(&self, id: &str) -> Result<()> {
        let started = self.container_action(id, "start");
        if started.is_err() && self.is_paused(id) {
            return self.unpause_container(id);
        }
        started
    }

    /// Stops a container, also when it is paused.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn stop_container(&self, id: &str) -> Result<()> {
        self.awake(id, "stop")
    }

    /// Restarts a container, also when it is paused.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn restart_container(&self, id: &str) -> Result<()> {
        self.awake(id, "restart")
    }

    /// Freezes all processes of a running container; they keep their memory.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status, e.g. because the container is not running.
    pub fn pause_container(&self, id: &str) -> Result<()> {
        self.container_action(id, "pause")
    }

    /// Lets a paused container go on.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status, e.g. because the container is not paused.
    pub fn unpause_container(&self, id: &str) -> Result<()> {
        self.container_action(id, "unpause")
    }

    /// Ends a running or paused container at once, without letting it clean up.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn kill_container(&self, id: &str) -> Result<()> {
        self.container_action(id, "kill")
    }

    fn container_action(&self, id: &str, action: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/containers/{id}/{action}"), None)
            .map(|_| ())
    }

    /// Podman refuses to stop or restart a paused container, so wake it if that is the reason.
    fn awake(&self, id: &str, action: &str) -> Result<()> {
        let done = self.container_action(id, action);
        if done.is_err() && self.is_paused(id) {
            self.unpause_container(id)?;
            return self.container_action(id, action);
        }
        done
    }

    fn is_paused(&self, id: &str) -> bool {
        self.get_json::<serde_json::Value>(&format!("/libpod/containers/{id}/json"))
            .is_ok_and(|c| c.pointer("/State/Status").is_some_and(|s| s == "paused"))
    }

    /// Removes a container; `force` removes it even while running.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn remove_container(&self, id: &str, force: bool) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/containers/{id}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    /// Removes an image (`force` as in `podman rmi --force`). Of a multi-platform image, that is
    /// the list; the images in it stay, without a name.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn remove_image(&self, id: &str, force: bool) -> Result<()> {
        // Asked to delete a list, the image endpoint deletes the image in it for this machine's
        // platform, even one with a name of its own.
        if self.check_multi_platform(id)? {
            return self.remove_list(id);
        }
        self.send(
            "DELETE",
            &format!("/libpod/images/{id}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    /// Removes a volume (`force` as in `podman volume rm --force`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn remove_volume(&self, name: &str, force: bool) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/volumes/{name}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    /// Removes a network (`force` as in `podman network rm --force`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn remove_network(&self, name: &str, force: bool) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/libpod/networks/{name}?force={force}"),
            None,
        )
        .map(|_| ())
    }

    /// Starts a pod.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn start_pod(&self, id: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/pods/{id}/start"), None)
            .map(|_| ())
    }

    /// Stops a pod.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn stop_pod(&self, id: &str) -> Result<()> {
        self.send("POST", &format!("/libpod/pods/{id}/stop"), None)
            .map(|_| ())
    }

    /// Removes a pod (`force` as in `podman pod rm --force`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn remove_pod(&self, id: &str, force: bool) -> Result<()> {
        self.send("DELETE", &format!("/libpod/pods/{id}?force={force}"), None)
            .map(|_| ())
    }

    /// Last `tail` log lines of a container (stdout and stderr interleaved).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn container_logs(&self, id: &str, tail: u32) -> Result<String> {
        let resp = self.send(
            "GET",
            &format!("/libpod/containers/{id}/logs?stdout=true&stderr=true&tail={tail}"),
            None,
        )?;
        Ok(demux_logs(&resp.body))
    }

    /// Pretty-printed `podman inspect` JSON for a container.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the inspect response is not valid JSON.
    pub fn inspect_container(&self, id: &str) -> Result<String> {
        let value: serde_json::Value = self.get_json(&format!("/libpod/containers/{id}/json"))?;
        Ok(serde_json::to_string_pretty(&value)?)
    }

    /// Pulls an image, blocking until the pull finishes (can take minutes).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the pull reports an in-band error (as [`Error::Api`]).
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
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman rejects the spec with a
    /// non-2xx status, the create response carries no `Id`, or (with `start`) starting the new
    /// container fails.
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
        self.send_with_headers(method, target, &[], body, timeout)
    }

    pub(crate) fn send_with_headers(
        &self,
        method: &str,
        target: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        timeout: Duration,
    ) -> Result<http::Response> {
        self.ensure_remote_read(method)?;
        let target = format!("{API_PREFIX}{target}");
        let resp = if let Some(connection) = &self.ssh {
            ssh::request(
                connection,
                method,
                &target,
                headers,
                body,
                "application/json",
                timeout,
            )?
        } else if headers.is_empty() {
            http::request(&self.socket, method, &target, body, timeout)?
        } else {
            http::request_with_headers(&self.socket, method, &target, headers, body, timeout)?
        };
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
        self.ensure_remote_read(method)?;
        let target = format!("{API_PREFIX}{target}");
        let resp = if let Some(connection) = &self.ssh {
            ssh::request(
                connection,
                method,
                &target,
                &[],
                body,
                content_type,
                timeout,
            )?
        } else {
            http::request_typed(&self.socket, method, &target, body, content_type, timeout)?
        };
        Self::check(resp)
    }

    fn ensure_remote_read(&self, method: &str) -> Result<()> {
        if self.is_remote() && !matches!(method, "GET" | "HEAD") {
            return Err(Error::Protocol(
                "SSH engines are read-only; select the local engine to make changes".into(),
            ));
        }
        Ok(())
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

/// `nginx` -> `docker.io/library/nginx`, `me/app` -> `docker.io/me/app`; fully qualified refs pass through.
#[must_use]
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

pub fn url_encode(s: &str) -> String {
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
pub fn demux_logs(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some((&[kind, 0, 0, 0, l0, l1, l2, l3], tail)) = rest.split_first_chunk::<8>()
        && kind <= 2
    {
        let len = u32::from_be_bytes([l0, l1, l2, l3]) as usize;
        let (payload, after) = tail.split_at(len.min(tail.len()));
        out.extend_from_slice(payload);
        rest = after;
    }
    if out.is_empty() && !raw.is_empty() {
        return String::from_utf8_lossy(raw).into_owned();
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Podman error bodies look like `{"cause":"...","message":"...","response":404}`.
pub fn api_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};
    use std::{
        io::{Read as _, Write as _},
        thread,
    };

    /// Serves exactly one canned HTTP response on a fresh unix socket and returns the
    /// client plus a handle yielding the raw request the server saw.
    fn serve_once(name: &str, response: &'static str) -> (Client, thread::JoinHandle<String>) {
        let path = crate::transport::test_endpoint(name);
        let listener = crate::transport::Listener::bind(&path).unwrap();
        let server_path = path.clone();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 4096];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(response.as_bytes()).unwrap();
            crate::transport::remove_test_endpoint(&server_path);
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let client = Client::new(path);
        (client, handle)
    }

    #[test]
    #[cfg(unix)]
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

    const REFUSED: &str = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 23\r\n\r\n{\"message\":\"improper\"}\n";
    const DONE: &str = "HTTP/1.1 204 No Content\r\n\r\n";

    /// The method and path of each request, without the API prefix.
    fn paths(requests: &[String]) -> Vec<String> {
        requests
            .iter()
            .filter_map(|r| r.lines().next())
            .map(|l| {
                l.replace("/v5.0.0/libpod/containers/", "")
                    .replace(" HTTP/1.1", "")
            })
            .collect()
    }

    #[test]
    fn paused_containers_are_woken_when_podman_refuses() {
        let paused = || ok(r#"{"State":{"Status":"paused"}}"#);
        let (client, server) = serve("wake-start", vec![REFUSED.into(), paused(), DONE.into()]);
        client.start_container("x").unwrap();
        assert_eq!(
            paths(&server.join().unwrap()),
            ["POST x/start", "GET x/json", "POST x/unpause"]
        );
        let (client, server) = serve(
            "wake-stop",
            vec![REFUSED.into(), paused(), DONE.into(), DONE.into()],
        );
        client.stop_container("x").unwrap();
        assert_eq!(
            paths(&server.join().unwrap()),
            ["POST x/stop", "GET x/json", "POST x/unpause", "POST x/stop"]
        );
    }

    #[test]
    fn other_refusals_are_reported_as_they_are() {
        let (client, server) = serve(
            "wake-not",
            vec![REFUSED.into(), ok(r#"{"State":{"Status":"exited"}}"#)],
        );
        let error = client.restart_container("x").unwrap_err();
        assert!(matches!(error, Error::Api { status: 500, .. }), "{error}");
        assert_eq!(
            paths(&server.join().unwrap()),
            ["POST x/restart", "GET x/json"]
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
    fn missing_socket_is_unreachable() {
        let err = Client::new("/nonexistent/skie.sock").ping().unwrap_err();
        assert!(err.is_unreachable());
    }
}
