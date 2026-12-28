//! How a container is reached and how it is doing: its networks, its published ports and its
//! health check.

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Client, client::url_encode, error::Result, models::PortMapping, ssh::SshConnection};

/// One network a container is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub network: String,
    /// Its addresses there; none while it is stopped.
    pub addresses: Vec<String>,
}

/// How a container is connected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Connections {
    /// Podman's network mode: `bridge`, `host`, `none`, `pasta`, `container:<id>`…
    pub mode: String,
    pub networks: Vec<Connection>,
}

impl Connections {
    /// Reads them from a container's inspect JSON.
    #[must_use]
    pub fn from_inspect(inspect: &Value) -> Self {
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
        let mode = inspect
            .pointer("/HostConfig/NetworkMode")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let mut networks: Vec<Connection> = inspect
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(network, settings)| Connection {
                network: network.clone(),
                addresses: ["IPAddress", "GlobalIPv6Address"]
                    .iter()
                    .filter_map(|key| text(settings, key))
                    .filter(|address| !address.is_empty())
                    .collect(),
            })
            .collect();
        networks.sort_by(|a, b| a.network.cmp(&b.network));
        Self { mode, networks }
    }

    /// Whether Podman can add and remove networks; only bridge networks can be combined.
    #[must_use]
    pub fn can_change(&self) -> bool {
        self.mode == "bridge"
    }
}

/// A container's health check and how it went.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealthCheck {
    /// The command it runs.
    pub command: String,
    /// `healthy`, `unhealthy` or `starting`; empty before the container's first start.
    pub status: String,
    /// How often it failed in a row.
    pub failures: u64,
    /// What the last run printed.
    pub output: String,
}

impl HealthCheck {
    /// Reads it from a container's inspect JSON. `None` if the container has no health check.
    #[must_use]
    pub fn from_inspect(inspect: &Value) -> Option<Self> {
        let check: Vec<&str> = inspect
            .pointer("/Config/Healthcheck/Test")?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let command = match *check.as_slice() {
            [] | ["NONE", ..] => return None,
            ["CMD" | "CMD-SHELL", ref command @ ..] | ref command => command.join(" "),
        };
        let health = inspect.pointer("/State/Health").unwrap_or(&Value::Null);
        let text = |v: &Value, key: &str| {
            let text = v.get(key).and_then(Value::as_str).unwrap_or_default();
            text.trim().to_owned()
        };
        let last = health
            .get("Log")
            .and_then(Value::as_array)
            .and_then(|l| l.last());
        Some(Self {
            command,
            status: text(health, "Status"),
            failures: health
                .get("FailingStreak")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            output: last.map_or_else(String::new, |run| text(run, "Output")),
        })
    }
}

impl PortMapping {
    /// The address to open this port at in a browser. `None` for ports that are not published
    /// and for those that are not TCP.
    #[must_use]
    pub fn url(&self) -> Option<String> {
        self.url_on(None)
    }

    /// Like [`Self::url`], for a container on this SSH engine. `None` as well when the port is only
    /// open to the server itself.
    #[must_use]
    pub fn url_on(&self, engine: Option<&SshConnection>) -> Option<String> {
        let tcp = self.protocol.is_empty() || self.protocol == "tcp";
        if self.host_port == 0 || !tcp {
            return None;
        }
        let scheme = if matches!(self.container_port, 443 | 8443) {
            "https"
        } else {
            "http"
        };
        let host = match self.host_ip.as_str() {
            "" | "0.0.0.0" | "::" => {
                engine.map_or_else(|| "localhost".to_owned(), |engine| bracketed(&engine.host))
            }
            local if engine.is_some() && (local.starts_with("127.") || local == "::1") => {
                return None;
            }
            v6 if v6.contains(':') => format!("[{v6}]"),
            other => other.to_owned(),
        };
        Some(format!("{scheme}://{host}:{}", self.host_port))
    }
}

/// An IPv6 address needs brackets in a link.
fn bracketed(host: &str) -> String {
    if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

impl Client {
    /// Adds a container to a network, running or not (`podman network connect`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status, e.g. because the container is already in the network or is not in bridge mode.
    pub fn connect_network(&self, network: &str, container: &str) -> Result<()> {
        let body = serde_json::to_vec(&json!({ "container": container }))?;
        let path = format!("/libpod/networks/{}/connect", url_encode(network));
        self.send("POST", &path, Some(&body)).map(|_| ())
    }

    /// Takes a container out of a network (`podman network disconnect`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status, e.g. because the container is not in the network.
    pub fn disconnect_network(&self, network: &str, container: &str) -> Result<()> {
        let body = serde_json::to_vec(&json!({ "Container": container }))?;
        let path = format!("/libpod/networks/{}/disconnect", url_encode(network));
        self.send("POST", &path, Some(&body)).map(|_| ())
    }

    /// Runs a container's health check now and returns its status.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status (no health check, or the container is not running), or the response is not the
    /// expected JSON.
    pub fn check_health(&self, container: &str) -> Result<String> {
        #[derive(Deserialize)]
        struct Answer {
            #[serde(rename = "Status")]
            status: String,
        }
        let path = format!("/libpod/containers/{}/healthcheck", url_encode(container));
        self.get_json::<Answer>(&path).map(|answer| answer.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};

    #[test]
    fn connections_are_read_from_inspect() {
        let inspect = json!({
            "HostConfig": {"NetworkMode": "bridge"},
            "NetworkSettings": {"Networks": {
                "web": {"IPAddress": "10.89.0.2", "GlobalIPv6Address": "fd00::2"},
                "db": {"IPAddress": ""},
            }},
        });
        let found = Connections::from_inspect(&inspect);
        assert!(found.can_change());
        let networks: Vec<_> = found
            .networks
            .iter()
            .map(|c| (c.network.as_str(), c.addresses.join(" ")))
            .collect();
        assert_eq!(
            networks,
            [
                ("db", String::new()),
                ("web", "10.89.0.2 fd00::2".to_owned())
            ]
        );
        let host =
            json!({"HostConfig": {"NetworkMode": "host"}, "NetworkSettings": {"Networks": null}});
        assert!(!Connections::from_inspect(&host).can_change());
        assert_eq!(
            Connections::from_inspect(&Value::Null),
            Connections::default()
        );
    }

    #[test]
    fn health_checks_are_read_from_inspect() {
        let inspect = json!({
            "Config": {"Healthcheck": {"Test": ["CMD-SHELL", "curl -f localhost"]}},
            "State": {"Health": {"Status": "unhealthy", "FailingStreak": 4, "Log": [
                {"ExitCode": 0, "Output": "fine"}, {"ExitCode": 7, "Output": "refused\n"}]}},
        });
        assert_eq!(
            HealthCheck::from_inspect(&inspect),
            Some(HealthCheck {
                command: "curl -f localhost".into(),
                status: "unhealthy".into(),
                failures: 4,
                output: "refused".into(),
            })
        );
        // Podman leaves the log out when it is empty, and all of the health before the first start.
        let new = json!({"Config": {"Healthcheck": {"Test": ["CMD", "true", "-x"]}}, "State": {}});
        let new = HealthCheck::from_inspect(&new).unwrap();
        assert_eq!((new.command.as_str(), new.status.as_str()), ("true -x", ""));
        for none in [
            json!({"Config": {}}),
            json!({"Config": {"Healthcheck": {"Test": ["NONE"]}}}),
        ] {
            assert_eq!(HealthCheck::from_inspect(&none), None);
        }
    }

    #[test]
    fn published_tcp_ports_have_an_address() {
        let port = |host_ip: &str, host_port, container_port, protocol: &str| PortMapping {
            host_ip: host_ip.into(),
            container_port,
            host_port,
            range: 1,
            protocol: protocol.into(),
        };
        let url = |p: PortMapping| p.url().unwrap_or_default();
        assert_eq!(url(port("", 8080, 80, "tcp")), "http://localhost:8080");
        assert_eq!(
            url(port("0.0.0.0", 9443, 443, "tcp")),
            "https://localhost:9443"
        );
        assert_eq!(url(port("127.0.0.2", 81, 80, "")), "http://127.0.0.2:81");
        assert_eq!(url(port("::1", 81, 80, "tcp")), "http://[::1]:81");
        assert_eq!(url(port("", 53, 53, "udp")), "");
        assert_eq!(url(port("", 0, 80, "tcp")), "");
    }

    #[test]
    fn networks_and_health_checks_use_the_api() {
        let (client, server) = serve(
            "connections",
            vec![
                ok(""),
                ok(""),
                ok(r#"{"Status":"healthy","FailingStreak":0,"Log":null}"#),
            ],
        );
        client.connect_network("my net", "abc").unwrap();
        client.disconnect_network("web", "abc").unwrap();
        assert_eq!(client.check_health("abc").unwrap(), "healthy");
        let requests = server.join().unwrap();
        assert!(requests[0].starts_with("POST /v5.0.0/libpod/networks/my%20net/connect "));
        assert!(
            requests[0].ends_with(r#"{"container":"abc"}"#),
            "{}",
            requests[0]
        );
        assert!(requests[1].starts_with("POST /v5.0.0/libpod/networks/web/disconnect "));
        assert!(
            requests[1].ends_with(r#"{"Container":"abc"}"#),
            "{}",
            requests[1]
        );
        assert!(requests[2].starts_with("GET /v5.0.0/libpod/containers/abc/healthcheck "));
    }

    #[test]
    fn a_port_on_an_ssh_engine_opens_at_the_server() {
        let mut engine = crate::ssh::tests::connection();
        let port = |ip: &str| PortMapping {
            host_ip: ip.into(),
            host_port: 8080,
            container_port: 80,
            range: 1,
            protocol: "tcp".into(),
        };
        let open = |engine: &SshConnection, ip| port(ip).url_on(Some(engine));
        assert_eq!(
            open(&engine, "0.0.0.0").as_deref(),
            Some("http://builder.example:8080")
        );
        assert_eq!(open(&engine, "127.0.0.1"), None, "only the server can");
        assert_eq!(port("").url().as_deref(), Some("http://localhost:8080"));
        engine.host = "fd00::7".into();
        assert_eq!(open(&engine, "").as_deref(), Some("http://[fd00::7]:8080"));
    }
}
