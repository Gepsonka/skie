//! Pod creation, inspection, Kubernetes YAML round-trips, and moving containers into pods.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::{
    Client,
    client::url_encode,
    error::{Error, Result},
};

/// What the "Create pod" form edits.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PodSpec {
    pub name: String,
    /// `(host_port, container_port)` pairs, published on the pod's infra container over TCP.
    pub ports: Vec<(u16, u16)>,
}

impl PodSpec {
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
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
        Value::Object(m)
    }
}

/// What `play kube` created.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KubePlayReport {
    pub pods: Vec<String>,
    pub containers: usize,
    pub volumes: usize,
    /// Per-container failures Podman reported while the call as a whole succeeded.
    pub errors: Vec<String>,
}

impl KubePlayReport {
    #[must_use]
    pub fn summary(&self) -> String {
        let plural = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
        format!(
            "Created {}, {} and {}",
            plural(self.pods.len(), "pod"),
            plural(self.containers, "container"),
            plural(self.volumes, "volume"),
        )
    }
}

impl Client {
    /// Creates a pod (with its infra container) and returns the new pod id.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman rejects the spec with a
    /// non-2xx status, or the response carries no pod `Id`.
    pub fn create_pod(&self, spec: &PodSpec) -> Result<String> {
        let body = serde_json::to_vec(&spec.to_json())?;
        let resp = self.send("POST", "/libpod/pods/create", Some(&body))?;
        let created: Value = serde_json::from_slice(&resp.body)?;
        created
            .get("Id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Error::Protocol("pod create response had no Id".into()))
    }

    /// Restarts a pod.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn restart_pod(&self, id: &str) -> Result<()> {
        self.send(
            "POST",
            &format!("/libpod/pods/{}/restart", url_encode(id)),
            None,
        )
        .map(|_| ())
    }

    /// Pretty-printed `podman pod inspect` JSON.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the inspect response is not valid JSON.
    pub fn inspect_pod(&self, id: &str) -> Result<String> {
        let value: Value = self.get_json(&format!("/libpod/pods/{}/json", url_encode(id)))?;
        Ok(serde_json::to_string_pretty(&value)?)
    }

    /// Kubernetes YAML for a pod (or container) by name or id, optionally with a Service.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached or Podman answers with a non-2xx
    /// status.
    pub fn generate_kube(&self, name: &str, service: bool) -> Result<String> {
        let resp = self.send(
            "GET",
            &format!(
                "/libpod/generate/kube?names={}&service={service}",
                url_encode(name)
            ),
            None,
        )?;
        Ok(String::from_utf8_lossy(&resp.body).into_owned())
    }

    /// Creates the pods/containers/volumes described by Kubernetes YAML. May pull images, so
    /// the timeout is generous.
    ///
    /// # Errors
    ///
    /// Returns an error if the Podman socket cannot be reached, Podman answers with a non-2xx
    /// status, or the response is not the expected JSON.
    pub fn play_kube(&self, yaml: &str, start: bool) -> Result<KubePlayReport> {
        let resp = self.send_typed(
            "POST",
            &format!("/libpod/play/kube?start={start}"),
            Some(yaml.as_bytes()),
            "application/yaml",
            Duration::from_secs(600),
        )?;
        parse_play_report(&resp.body)
    }

    /// Podman can't move a container into a pod, so recreate it there: the old container is
    /// renamed out of the way, a replacement with the same name is created in the pod, and only
    /// then is the original removed (its volumes are kept). If creating the replacement fails the
    /// original is renamed back. Returns `(new_container_id, was_running)`.
    ///
    /// # Errors
    ///
    /// Returns an error if the container cannot be inspected or its inspect data lacks a name or
    /// image, or if renaming, creating the replacement or removing the original fails. If creating
    /// the replacement fails, the original gets its name back before the error is returned.
    #[allow(
        clippy::indexing_slicing,
        reason = "`serde_json::Value` indexing yields `Null` instead of panicking"
    )]
    pub fn adopt_container(&self, container: &str, pod: &str) -> Result<(String, bool)> {
        let enc = url_encode(container);
        let inspect: Value = self.get_json(&format!("/libpod/containers/{enc}/json"))?;
        let old_id = inspect["Id"].as_str().unwrap_or(container).to_owned();
        let name = inspect["Name"].as_str().unwrap_or(container).to_owned();
        let was_running = inspect["State"]["Running"].as_bool().unwrap_or(false);
        let spec = adopt_spec(&inspect, pod)?;

        let parked = format!("{name}-skie-moving");
        self.send(
            "POST",
            &format!(
                "/libpod/containers/{}/rename?name={}",
                url_encode(&old_id),
                url_encode(&parked)
            ),
            None,
        )?;
        let created = serde_json::to_vec(&spec)
            .map_err(Error::from)
            .and_then(|body| self.send("POST", "/libpod/containers/create", Some(&body)));
        let new_id = match created.and_then(|resp| {
            let v: Value = serde_json::from_slice(&resp.body)?;
            v.get("Id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| Error::Protocol("create response had no Id".into()))
        }) {
            Ok(id) => id,
            Err(e) => {
                // Best effort: give the original its name back.
                let _ = self.send(
                    "POST",
                    &format!(
                        "/libpod/containers/{}/rename?name={}",
                        url_encode(&old_id),
                        url_encode(&name)
                    ),
                    None,
                );
                return Err(e);
            }
        };
        self.remove_container(&old_id, true)?;
        Ok((new_id, was_running))
    }
}

#[allow(
    clippy::indexing_slicing,
    reason = "`serde_json::Value` indexing yields `Null` instead of panicking"
)]
fn parse_play_report(body: &[u8]) -> Result<KubePlayReport> {
    let v: Value = serde_json::from_slice(body)?;
    let mut report = KubePlayReport::default();
    for pod in v["Pods"].as_array().into_iter().flatten() {
        if let Some(id) = pod["ID"].as_str() {
            report.pods.push(id.to_owned());
        }
        report.containers += pod["Containers"].as_array().map_or(0, Vec::len);
        for e in pod["ContainerErrors"].as_array().into_iter().flatten() {
            if let Some(e) = e.as_str() {
                report.errors.push(e.to_owned());
            }
        }
    }
    report.volumes = v["Volumes"].as_array().map_or(0, Vec::len);
    Ok(report)
}

/// Builds a container-create body for recreating an inspected container inside `pod`.
/// Carries over image, entrypoint/command, env, labels, working dir, user, tty and mounts;
/// networking and resource limits come from the pod / defaults.
pub fn adopt_spec(inspect: &Value, pod: &str) -> Result<Value> {
    let cfg = &inspect["Config"];
    let name = inspect["Name"]
        .as_str()
        .ok_or_else(|| Error::Protocol("inspect had no Name".into()))?;
    let image = inspect["ImageName"]
        .as_str()
        .or_else(|| cfg["Image"].as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::Protocol("inspect had no image".into()))?;
    let strings = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut m = Map::new();
    m.insert("name".into(), json!(name));
    m.insert("image".into(), json!(image));
    m.insert("pod".into(), json!(pod));
    let (entrypoint, command) = (strings(&cfg["Entrypoint"]), strings(&cfg["Cmd"]));
    if !entrypoint.is_empty() {
        m.insert("entrypoint".into(), json!(entrypoint));
    }
    if !command.is_empty() {
        m.insert("command".into(), json!(command));
    }
    let env: Map<String, Value> = strings(&cfg["Env"])
        .into_iter()
        .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_owned(), json!(v))))
        .collect();
    if !env.is_empty() {
        m.insert("env".into(), Value::Object(env));
    }
    if let Some(labels) = cfg["Labels"].as_object().filter(|l| !l.is_empty()) {
        m.insert("labels".into(), Value::Object(labels.clone()));
    }
    for (key, field) in [("WorkingDir", "work_dir"), ("User", "user")] {
        if let Some(s) = cfg[key].as_str().filter(|s| !s.is_empty()) {
            m.insert(field.into(), json!(s));
        }
    }
    if cfg["Tty"].as_bool() == Some(true) {
        m.insert("terminal".into(), json!(true));
    }
    if cfg["OpenStdin"].as_bool() == Some(true) {
        m.insert("stdin".into(), json!(true));
    }

    let (mut volumes, mut mounts) = (Vec::new(), Vec::new());
    for mount in inspect["Mounts"].as_array().into_iter().flatten() {
        let dest = mount["Destination"].as_str().unwrap_or_default();
        let options: Vec<&str> = if mount["RW"].as_bool() == Some(false) {
            vec!["ro"]
        } else {
            vec![]
        };
        match mount["Type"].as_str() {
            Some("volume") => {
                volumes.push(json!({"Name": mount["Name"], "Dest": dest, "Options": options}));
            }
            Some("bind") => mounts.push(
                json!({"type": "bind", "source": mount["Source"], "destination": dest, "options": options}),
            ),
            _ => {}
        }
    }
    if !volumes.is_empty() {
        m.insert("volumes".into(), Value::Array(volumes));
    }
    if !mounts.is_empty() {
        m.insert("mounts".into(), Value::Array(mounts));
    }
    Ok(Value::Object(m))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{ok, reply, serve};

    #[test]
    fn pod_spec_json() {
        let spec = PodSpec {
            name: "web".into(),
            ports: vec![(8080, 80)],
        };
        let v = spec.to_json();
        assert_eq!(v["name"], "web");
        assert_eq!(v["portmappings"][0]["host_port"], 8080);
        assert_eq!(v["portmappings"][0]["protocol"], "tcp");
        assert_eq!(PodSpec::default().to_json(), json!({}));
    }

    #[test]
    fn creates_a_pod() {
        let (client, server) = serve("pod-create", vec![ok(r#"{"Id":"abc123"}"#)]);
        let id = client
            .create_pod(&PodSpec {
                name: "p".into(),
                ports: vec![(8080, 80)],
            })
            .unwrap();
        assert_eq!(id, "abc123");
        let req = &server.join().unwrap()[0];
        assert!(req.starts_with("POST /v5.0.0/libpod/pods/create HTTP/1.1"));
        assert!(req.contains(r#""host_port":8080"#) && req.contains(r#""name":"p""#));
    }

    #[test]
    fn generates_kube_yaml() {
        let yaml = "apiVersion: v1\nkind: Pod\n";
        let (client, server) = serve("kube-gen", vec![ok(yaml)]);
        assert_eq!(client.generate_kube("my pod", true).unwrap(), yaml);
        assert!(
            server.join().unwrap()[0]
                .starts_with("GET /v5.0.0/libpod/generate/kube?names=my%20pod&service=true ")
        );
    }

    #[test]
    fn generate_kube_error_is_surfaced() {
        let body = r#"{"cause":"x","message":"pod p only has an infra container","response":500}"#;
        let (client, _s) = serve("kube-err", vec![reply(500, "Internal Server Error", body)]);
        match client.generate_kube("p", false) {
            Err(Error::Api {
                status: 500,
                message,
            }) => {
                assert_eq!(message, "pod p only has an infra container");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn plays_kube_yaml() {
        let body = r#"{"Pods":[{"ID":"p1","Containers":["c1","c2"],"ContainerErrors":["boom"]}],"Volumes":[{"Name":"v"}]}"#;
        let (client, server) = serve("kube-play", vec![ok(body)]);
        let report = client.play_kube("kind: Pod\n", true).unwrap();
        assert_eq!(report.pods, vec!["p1"]);
        assert_eq!((report.containers, report.volumes), (2, 1));
        assert_eq!(report.errors, vec!["boom"]);
        assert_eq!(report.summary(), "Created 1 pod, 2 containers and 1 volume");
        let req = &server.join().unwrap()[0];
        assert!(req.starts_with("POST /v5.0.0/libpod/play/kube?start=true HTTP/1.1"));
        assert!(req.contains("Content-Type: application/yaml"));
        assert!(req.ends_with("kind: Pod\n"));
    }

    #[test]
    fn play_kube_null_collections() {
        let report = parse_play_report(br#"{"Pods":null,"Volumes":null}"#).unwrap();
        assert_eq!(report, KubePlayReport::default());
    }

    fn inspect() -> Value {
        json!({
            "Id": "old1", "Name": "web", "ImageName": "docker.io/library/nginx:alpine",
            "State": {"Running": true},
            "Config": {
                "Entrypoint": ["/entry.sh"], "Cmd": ["nginx", "-g", "daemon off;"],
                "Env": ["PATH=/bin", "A=b=c"], "Labels": {"x": "y"},
                "WorkingDir": "/srv", "User": "", "Tty": false, "OpenStdin": false
            },
            "Mounts": [
                {"Type": "volume", "Name": "data", "Destination": "/data", "RW": true},
                {"Type": "bind", "Source": "/host", "Destination": "/mnt", "RW": false}
            ]
        })
    }

    #[test]
    fn adopt_spec_carries_config_over() {
        let spec = adopt_spec(&inspect(), "mypod").unwrap();
        assert_eq!(spec["name"], "web");
        assert_eq!(spec["pod"], "mypod");
        assert_eq!(spec["image"], "docker.io/library/nginx:alpine");
        assert_eq!(spec["entrypoint"], json!(["/entry.sh"]));
        assert_eq!(spec["command"][2], "daemon off;");
        assert_eq!(spec["env"]["A"], "b=c");
        assert_eq!(spec["labels"]["x"], "y");
        assert_eq!(spec["work_dir"], "/srv");
        assert!(spec.get("user").is_none() && spec.get("terminal").is_none());
        assert_eq!(spec["volumes"][0]["Name"], "data");
        assert_eq!(spec["volumes"][0]["Dest"], "/data");
        assert_eq!(spec["mounts"][0]["source"], "/host");
        assert_eq!(spec["mounts"][0]["options"], json!(["ro"]));
    }

    #[test]
    fn adopt_spec_needs_a_name_and_image() {
        assert!(adopt_spec(&json!({"Config": {}}), "p").is_err());
        assert!(adopt_spec(&json!({"Name": "x", "Config": {}}), "p").is_err());
    }

    #[test]
    fn adopts_a_container() {
        let (client, server) = serve(
            "adopt",
            vec![
                ok(&inspect().to_string()),
                ok(""),                 // rename away
                ok(r#"{"Id":"new1"}"#), // create in pod
                ok(""),                 // remove old
            ],
        );
        assert_eq!(
            client.adopt_container("web", "mypod").unwrap(),
            ("new1".to_owned(), true)
        );
        let reqs = server.join().unwrap();
        assert!(
            reqs[1].starts_with("POST /v5.0.0/libpod/containers/old1/rename?name=web-skie-moving")
        );
        assert!(reqs[2].starts_with("POST /v5.0.0/libpod/containers/create"));
        assert!(reqs[2].contains(r#""pod":"mypod""#));
        assert!(reqs[3].starts_with("DELETE /v5.0.0/libpod/containers/old1?force=true"));
    }

    #[test]
    fn adopt_restores_the_name_when_create_fails() {
        let err = r#"{"cause":"c","message":"no such pod","response":404}"#;
        let (client, server) = serve(
            "adopt-fail",
            vec![
                ok(&inspect().to_string()),
                ok(""),
                reply(404, "Not Found", err),
                ok(""), // rename back
            ],
        );
        assert!(client.adopt_container("web", "nope").is_err());
        let reqs = server.join().unwrap();
        assert!(reqs[3].starts_with("POST /v5.0.0/libpod/containers/old1/rename?name=web "));
    }
}
