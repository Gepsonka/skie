//! Network creation, inspection, pruning, and usage lookup.

use serde_json::{Map, Value, json};

use crate::{
    Client,
    client::url_encode,
    error::Result,
    models::{Container, Network},
};

/// What the "Create network" form edits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkSpec {
    pub name: String,
    /// Empty means the default (`bridge`).
    pub driver: String,
    /// CIDR, e.g. `10.89.0.0/24`; empty lets Podman pick one.
    pub subnet: String,
    /// Only meaningful together with `subnet`.
    pub gateway: String,
    pub dns_enabled: bool,
    pub internal: bool,
    pub ipv6_enabled: bool,
    pub labels: Vec<(String, String)>,
}

impl NetworkSpec {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), json!(self.name));
        if !self.driver.is_empty() {
            m.insert("driver".into(), json!(self.driver));
        }
        if !self.subnet.is_empty() {
            let mut s = Map::new();
            s.insert("subnet".into(), json!(self.subnet));
            if !self.gateway.is_empty() {
                s.insert("gateway".into(), json!(self.gateway));
            }
            m.insert("subnets".into(), json!([Value::Object(s)]));
        }
        m.insert("dns_enabled".into(), json!(self.dns_enabled));
        if self.internal {
            m.insert("internal".into(), json!(true));
        }
        if self.ipv6_enabled {
            m.insert("ipv6_enabled".into(), json!(true));
        }
        if !self.labels.is_empty() {
            let labels: Map<String, Value> = self
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            m.insert("labels".into(), Value::Object(labels));
        }
        Value::Object(m)
    }
}

/// One entry of a network prune report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedNetwork {
    pub name: String,
    pub error: Option<String>,
}

impl Client {
    /// Creates a network from `spec`.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn create_network(&self, spec: &NetworkSpec) -> Result<Network> {
        let body = serde_json::to_vec(&spec.to_json())?;
        let resp = self.send("POST", "/libpod/networks/create", Some(&body))?;
        Ok(serde_json::from_slice(&resp.body)?)
    }

    /// Pretty-printed `podman network inspect` JSON.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the inspect response is not valid JSON.
    pub fn inspect_network(&self, name: &str) -> Result<String> {
        let value: Value = self.get_json(&format!("/libpod/networks/{}/json", url_encode(name)))?;
        Ok(serde_json::to_string_pretty(&value)?)
    }

    /// Removes every network no container uses (the default network is never removed).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn prune_networks(&self) -> Result<Vec<PrunedNetwork>> {
        self.prune_networks_where(None)
    }

    /// Like [`Client::prune_networks`], optionally limited to networks carrying `label`.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn prune_networks_where(&self, label: Option<&str>) -> Result<Vec<PrunedNetwork>> {
        let resp = self.send(
            "POST",
            &crate::volumes::prune_target("networks", label),
            None,
        )?;
        let v: Value = serde_json::from_slice(&resp.body)?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|e| PrunedNetwork {
                name: e["Name"].as_str().unwrap_or_default().to_owned(),
                error: e["Error"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
            .collect())
    }

    /// Containers (running or not) attached to the network.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn containers_on_network(&self, name: &str) -> Result<Vec<Container>> {
        let filters = json!({ "network": [name] }).to_string();
        self.get_json(&format!(
            "/libpod/containers/json?all=true&filters={}",
            url_encode(&filters)
        ))
    }
}

/// Loose CIDR check (`10.89.0.0/24`, `fd00::/64`) so typos are caught before the round trip.
#[must_use]
pub fn is_cidr(s: &str) -> bool {
    let Some((addr, prefix)) = s.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match addr.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => prefix <= 32,
        Ok(std::net::IpAddr::V6(_)) => prefix <= 128,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};

    #[test]
    fn network_spec_json() {
        let spec = NetworkSpec {
            name: "n".into(),
            driver: "bridge".into(),
            subnet: "10.89.0.0/24".into(),
            gateway: "10.89.0.1".into(),
            dns_enabled: true,
            internal: false,
            ipv6_enabled: false,
            labels: vec![("a".into(), "b".into())],
        };
        let v = spec.to_json();
        assert_eq!(v["name"], "n");
        assert_eq!(v["subnets"][0]["subnet"], "10.89.0.0/24");
        assert_eq!(v["subnets"][0]["gateway"], "10.89.0.1");
        assert_eq!(v["dns_enabled"], true);
        assert!(v.get("internal").is_none() && v.get("ipv6_enabled").is_none());
        assert_eq!(v["labels"]["a"], "b");

        let minimal = NetworkSpec {
            name: "m".into(),
            ..Default::default()
        };
        assert_eq!(
            minimal.to_json(),
            json!({"name": "m", "dns_enabled": false})
        );
    }

    #[test]
    fn creates_a_network() {
        let body = r#"{"name":"n","id":"i","driver":"bridge","subnets":[{"subnet":"10.89.0.0/24","gateway":"10.89.0.1"}],"dns_enabled":true}"#;
        let (client, server) = serve("net-create", vec![ok(body)]);
        let net = client
            .create_network(&NetworkSpec {
                name: "n".into(),
                dns_enabled: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(net.name, "n");
        assert_eq!(net.subnets[0].subnet, "10.89.0.0/24");
        assert!(net.dns_enabled);
        assert!(
            server.join().unwrap()[0].starts_with("POST /v5.0.0/libpod/networks/create HTTP/1.1")
        );
    }

    #[test]
    fn inspects_a_network() {
        let (client, server) = serve("net-inspect", vec![ok(r#"{"name":"n"}"#)]);
        assert!(
            client
                .inspect_network("n")
                .unwrap()
                .contains("\"name\": \"n\"")
        );
        assert!(server.join().unwrap()[0].starts_with("GET /v5.0.0/libpod/networks/n/json "));
    }

    #[test]
    fn prunes_networks() {
        let body = r#"[{"Name":"a","Error":null},{"Name":"b","Error":"busy"}]"#;
        let (client, server) = serve("net-prune", vec![ok(body)]);
        let pruned = client.prune_networks().unwrap();
        assert_eq!(
            pruned[0],
            PrunedNetwork {
                name: "a".into(),
                error: None
            }
        );
        assert_eq!(pruned[1].error.as_deref(), Some("busy"));
        assert!(server.join().unwrap()[0].starts_with("POST /v5.0.0/libpod/networks/prune "));
    }

    #[test]
    fn finds_containers_on_a_network() {
        let (client, server) = serve("net-users", vec![ok("[]")]);
        assert!(client.containers_on_network("n").unwrap().is_empty());
        assert!(server.join().unwrap()[0].contains("filters=%7B%22network%22:%5B%22n%22%5D%7D"));
    }

    #[test]
    fn validates_cidrs() {
        assert!(is_cidr("10.89.0.0/24"));
        assert!(is_cidr("fd00::/64"));
        assert!(!is_cidr("10.89.0.0"));
        assert!(!is_cidr("10.89.0.0/33"));
        assert!(!is_cidr("nope/24"));
        assert!(!is_cidr("10.0.0.0/x"));
    }
}
