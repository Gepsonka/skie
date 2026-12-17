//! Volume creation, inspection, pruning, and usage lookup.

use serde_json::{Map, Value, json};

use crate::{
    Client,
    client::url_encode,
    error::Result,
    models::{Container, Volume},
};

/// What the "Create volume" form edits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VolumeSpec {
    pub name: String,
    /// Empty means the default (`local`).
    pub driver: String,
    pub labels: Vec<(String, String)>,
}

impl VolumeSpec {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        if !self.name.is_empty() {
            m.insert("Name".into(), json!(self.name));
        }
        if !self.driver.is_empty() {
            m.insert("Driver".into(), json!(self.driver));
        }
        if !self.labels.is_empty() {
            let labels: Map<String, Value> = self
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            m.insert("Label".into(), Value::Object(labels));
        }
        Value::Object(m)
    }
}

pub fn prune_target(kind: &str, label: Option<&str>) -> String {
    label.map_or_else(
        || format!("/libpod/{kind}/prune"),
        |l| {
            format!(
                "/libpod/{kind}/prune?filters={}",
                url_encode(&json!({ "label": [l] }).to_string())
            )
        },
    )
}

/// One entry of a volume prune report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedVolume {
    pub name: String,
    pub size: u64,
    pub error: Option<String>,
}

impl Client {
    /// Creates a volume from `spec`.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn create_volume(&self, spec: &VolumeSpec) -> Result<Volume> {
        let body = serde_json::to_vec(&spec.to_json())?;
        let resp = self.send("POST", "/libpod/volumes/create", Some(&body))?;
        Ok(serde_json::from_slice(&resp.body)?)
    }

    /// Pretty-printed `podman volume inspect` JSON.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the inspect response is not valid JSON.
    pub fn inspect_volume(&self, name: &str) -> Result<String> {
        let value: Value = self.get_json(&format!("/libpod/volumes/{}/json", url_encode(name)))?;
        Ok(serde_json::to_string_pretty(&value)?)
    }

    /// Removes every volume no container uses.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn prune_volumes(&self) -> Result<Vec<PrunedVolume>> {
        self.prune_volumes_where(None)
    }

    /// Like [`Client::prune_volumes`], optionally limited to volumes carrying `label`
    /// (`key` or `key=value`).
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn prune_volumes_where(&self, label: Option<&str>) -> Result<Vec<PrunedVolume>> {
        let resp = self.send("POST", &prune_target("volumes", label), None)?;
        let v: Value = serde_json::from_slice(&resp.body)?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .map(|e| PrunedVolume {
                name: e["Id"].as_str().unwrap_or_default().to_owned(),
                size: e["Size"].as_u64().unwrap_or(0),
                error: e["Err"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            })
            .collect())
    }

    /// Containers (running or not) that mount the volume.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn containers_using_volume(&self, name: &str) -> Result<Vec<Container>> {
        let filters = json!({ "volume": [name] }).to_string();
        self.get_json(&format!(
            "/libpod/containers/json?all=true&filters={}",
            url_encode(&filters)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, serve};

    #[test]
    fn volume_spec_json() {
        let spec = VolumeSpec {
            name: "data".into(),
            driver: "local".into(),
            labels: vec![("env".into(), "dev".into())],
        };
        let v = spec.to_json();
        assert_eq!(v["Name"], "data");
        assert_eq!(v["Driver"], "local");
        assert_eq!(v["Label"]["env"], "dev");
        assert_eq!(VolumeSpec::default().to_json(), json!({}));
    }

    #[test]
    fn creates_a_volume() {
        let body = r#"{"Name":"data","Driver":"local","Mountpoint":"/m","Labels":{"env":"dev"},"Options":{}}"#;
        let (client, server) = serve("vol-create", vec![ok(body)]);
        let vol = client
            .create_volume(&VolumeSpec {
                name: "data".into(),
                labels: vec![("env".into(), "dev".into())],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(vol.name, "data");
        assert_eq!(vol.labels["env"], "dev");
        let req = &server.join().unwrap()[0];
        assert!(req.starts_with("POST /v5.0.0/libpod/volumes/create HTTP/1.1"));
        assert!(req.contains(r#""Label":{"env":"dev"}"#));
    }

    #[test]
    fn inspects_a_volume() {
        let (client, server) = serve("vol-inspect", vec![ok(r#"{"Name":"v"}"#)]);
        assert_eq!(
            client.inspect_volume("v").unwrap(),
            "{\n  \"Name\": \"v\"\n}"
        );
        assert!(server.join().unwrap()[0].starts_with("GET /v5.0.0/libpod/volumes/v/json "));
    }

    #[test]
    fn prunes_volumes() {
        let body = r#"[{"Id":"a","Err":null,"Size":2048},{"Id":"b","Err":"in use","Size":0}]"#;
        let (client, server) = serve("vol-prune", vec![ok(body)]);
        let pruned = client.prune_volumes().unwrap();
        assert_eq!(pruned.len(), 2);
        assert_eq!((pruned[0].name.as_str(), pruned[0].size), ("a", 2048));
        assert_eq!(pruned[1].error.as_deref(), Some("in use"));
        assert!(server.join().unwrap()[0].starts_with("POST /v5.0.0/libpod/volumes/prune "));
        let (client, _s) = serve("vol-prune-null", vec![ok("null")]);
        assert!(client.prune_volumes().unwrap().is_empty());
    }

    #[test]
    fn prune_can_be_limited_by_label() {
        assert_eq!(prune_target("volumes", None), "/libpod/volumes/prune");
        assert_eq!(
            prune_target("networks", Some("a=b")),
            "/libpod/networks/prune?filters=%7B%22label%22:%5B%22a%3Db%22%5D%7D"
        );
        let (client, server) = serve("vol-prune-label", vec![ok("[]")]);
        client.prune_volumes_where(Some("t")).unwrap();
        assert!(
            server.join().unwrap()[0].contains("prune?filters=%7B%22label%22:%5B%22t%22%5D%7D")
        );
    }

    #[test]
    fn finds_containers_using_a_volume() {
        let (client, server) = serve(
            "vol-users",
            vec![ok(r#"[{"Id":"c1","Names":["web"],"State":"running"}]"#)],
        );
        let users = client.containers_using_volume("my-vol").unwrap();
        assert_eq!(users[0].name(), "web");
        let req = &server.join().unwrap()[0];
        assert!(
            req.contains("filters=%7B%22volume%22:%5B%22my-vol%22%5D%7D"),
            "{req}"
        );
    }
}
