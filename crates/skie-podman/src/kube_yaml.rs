//! `GET /libpod/generate/kube`: Kubernetes YAML for a pod or container, used to deploy to a cluster.

use crate::{
    client::{API_PREFIX, Client},
    error::{Error, Result},
    http::{self, DEFAULT_TIMEOUT},
};

impl Client {
    /// Kubernetes YAML for the pod or container `name` (name or id). With `service`, a matching
    /// `Service` document is included for published ports.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, or [`Error::Api`] with Podman's
    /// message if it answers with a non-2xx status (e.g. no such pod or container).
    pub fn generate_kube_yaml(&self, name: &str, service: bool) -> Result<String> {
        let target = format!(
            "{API_PREFIX}/libpod/generate/kube?names={}&service={service}",
            encode(name)
        );
        let resp = http::request(self.socket(), "GET", &target, None, DEFAULT_TIMEOUT)?;
        if (200..300).contains(&resp.status) {
            Ok(String::from_utf8_lossy(&resp.body).into_owned())
        } else {
            let body = String::from_utf8_lossy(&resp.body);
            let message = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_owned))
                .unwrap_or_else(|| body.trim().to_owned());
            Err(Error::Api {
                status: resp.status,
                message,
            })
        }
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        thread,
    };

    use super::*;

    fn serve_once(name: &str, response: String) -> (Client, thread::JoinHandle<String>) {
        let path = crate::transport::test_endpoint(name);
        let _ = std::fs::remove_file(&path);
        let listener = crate::transport::Listener::bind(&path).unwrap();
        let p = path.clone();
        let handle = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 4096];
            let n = conn.read(&mut buf).unwrap();
            conn.write_all(response.as_bytes()).unwrap();
            let _ = std::fs::remove_file(&p);
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (Client::new(path), handle)
    }

    #[test]
    fn requests_yaml_for_a_pod() {
        let yaml = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: web\n";
        let (client, server) = serve_once(
            "kubegen",
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{yaml}",
                yaml.len()
            ),
        );
        assert_eq!(client.generate_kube_yaml("my pod", true).unwrap(), yaml);
        let request = server.join().unwrap();
        assert!(
            request.starts_with(
                "GET /v5.0.0/libpod/generate/kube?names=my%20pod&service=true HTTP/1.1"
            ),
            "{request}"
        );
    }

    #[test]
    fn surfaces_api_errors() {
        let body = r#"{"message":"no such pod"}"#;
        let (client, server) = serve_once(
            "kubegen-err",
            format!(
                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        let err = client.generate_kube_yaml("nope", false).unwrap_err();
        server.join().unwrap();
        assert!(matches!(err, Error::Api { status: 404, ref message } if message == "no such pod"));
    }
}
