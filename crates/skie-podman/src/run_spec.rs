//! The "Run image" form's container description and its mapping to Podman's `SpecGenerator` JSON.

use std::net::IpAddr;

use serde_json::{Map, Value, json};

use crate::client::qualify_image_ref;

/// A volume attached to the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mount {
    /// A host directory or file bound into the container.
    Bind {
        host: String,
        container: String,
        read_only: bool,
    },
    /// A named volume (created on first use).
    Volume {
        name: String,
        container: String,
        read_only: bool,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum NetworkMode {
    /// Podman's default network.
    #[default]
    Default,
    Host,
    None,
    /// A user-defined network by name.
    Named(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RestartPolicy {
    #[default]
    No,
    Always,
    /// Restart on non-zero exit, at most this many times (0 = unlimited).
    OnFailure(u32),
    UnlessStopped,
}

impl RestartPolicy {
    /// What Podman calls it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::No => "no",
            Self::Always => "always",
            Self::OnFailure(_) => "on-failure",
            Self::UnlessStopped => "unless-stopped",
        }
    }
}

/// A Podman secret the container can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretUse {
    pub name: String,
    /// The environment variable that holds the value; without one it is the file
    /// `/run/secrets/<name>`.
    pub env: Option<String>,
}

/// What the container may do to the machine it runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Security {
    /// Turns off most isolation from the host.
    pub privileged: bool,
    /// The container cannot write to its own filesystem, except `/tmp`, `/run` and mounts.
    pub read_only_root: bool,
    /// Processes cannot gain privileges, e.g. through setuid programs.
    pub no_new_privileges: bool,
    /// Capabilities on top of the default ones, e.g. `CAP_NET_ADMIN`.
    pub cap_add: Vec<String>,
    /// Capabilities taken away; `ALL` for every one.
    pub cap_drop: Vec<String>,
}

/// What to run: the subset of Podman's `SpecGenerator` that the "Run image" form edits.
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
    pub mounts: Vec<Mount>,
    pub network: NetworkMode,
    pub restart: RestartPolicy,
    /// Memory limit in bytes.
    pub memory_bytes: Option<u64>,
    /// CPU limit as a number of cores (may be fractional).
    pub cpus: Option<f64>,
    /// Keep a terminal and standard input open, like `podman run -it`.
    pub interactive: bool,
    /// Overrides the image's entrypoint when non-empty.
    pub entrypoint: Vec<String>,
    /// Directory the command starts in; empty for the image's.
    pub workdir: String,
    /// `user[:group]`, by name or number; empty for the image's.
    pub user: String,
    pub hostname: String,
    /// Name servers used instead of the host's.
    pub dns: Vec<IpAddr>,
    /// `(name, address)` pairs added to `/etc/hosts`.
    pub hosts: Vec<(String, String)>,
    pub secrets: Vec<SecretUse>,
    pub security: Security,
}

/// CFS period used to express a fractional CPU limit as a quota.
const CPU_PERIOD: u32 = 100_000;

/// A CPU limit as the kernel takes it: a quota and the period it is for.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a rounded CPU quota; `as` saturates, and no real CPU count comes near i64::MAX"
)]
pub fn cpu_quota(cpus: f64) -> (i64, u32) {
    ((cpus * f64::from(CPU_PERIOD)).round() as i64, CPU_PERIOD)
}

impl RunSpec {
    #[must_use]
    pub fn to_json(&self) -> Value {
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

        let binds: Vec<Value> = self
            .mounts
            .iter()
            .filter_map(|mount| match mount {
                Mount::Bind {
                    host,
                    container,
                    read_only,
                } => Some(json!({
                    "type": "bind",
                    "source": host,
                    "destination": container,
                    "options": [if *read_only { "ro" } else { "rw" }],
                })),
                Mount::Volume { .. } => None,
            })
            .collect();
        if !binds.is_empty() {
            m.insert("mounts".into(), Value::Array(binds));
        }
        let volumes: Vec<Value> = self
            .mounts
            .iter()
            .filter_map(|mount| match mount {
                Mount::Volume {
                    name,
                    container,
                    read_only,
                } => Some(json!({
                    "Name": name,
                    "Dest": container,
                    "Options": if *read_only { json!(["ro"]) } else { json!([]) },
                })),
                Mount::Bind { .. } => None,
            })
            .collect();
        if !volumes.is_empty() {
            m.insert("volumes".into(), Value::Array(volumes));
        }

        match &self.network {
            NetworkMode::Default => {}
            NetworkMode::Host => {
                m.insert("netns".into(), json!({"nsmode": "host"}));
            }
            NetworkMode::None => {
                m.insert("netns".into(), json!({"nsmode": "none"}));
            }
            NetworkMode::Named(name) => {
                m.insert("netns".into(), json!({"nsmode": "bridge"}));
                m.insert("networks".into(), json!({ name: {} }));
            }
        }

        match self.restart {
            RestartPolicy::No => {}
            RestartPolicy::Always => {
                m.insert("restart_policy".into(), json!("always"));
            }
            RestartPolicy::UnlessStopped => {
                m.insert("restart_policy".into(), json!("unless-stopped"));
            }
            RestartPolicy::OnFailure(retries) => {
                m.insert("restart_policy".into(), json!("on-failure"));
                if retries > 0 {
                    m.insert("restart_tries".into(), json!(retries));
                }
            }
        }

        let mut limits = Map::new();
        if let Some(bytes) = self.memory_bytes {
            limits.insert("memory".into(), json!({"limit": bytes}));
        }
        if let Some(cpus) = self.cpus {
            let (quota, period) = cpu_quota(cpus);
            limits.insert("cpu".into(), json!({"quota": quota, "period": period}));
        }
        if !limits.is_empty() {
            m.insert("resource_limits".into(), Value::Object(limits));
        }
        self.add_options(&mut m);
        Value::Object(m)
    }

    fn add_options(&self, m: &mut Map<String, Value>) {
        if self.interactive {
            m.insert("terminal".into(), json!(true));
            m.insert("stdin".into(), json!(true));
        }
        for (key, value) in [
            ("work_dir", &self.workdir),
            ("user", &self.user),
            ("hostname", &self.hostname),
        ] {
            if !value.is_empty() {
                m.insert(key.into(), json!(value));
            }
        }
        for (key, values) in [
            ("entrypoint", &self.entrypoint),
            ("cap_add", &self.security.cap_add),
            ("cap_drop", &self.security.cap_drop),
        ] {
            if !values.is_empty() {
                m.insert(key.into(), json!(values));
            }
        }
        if !self.dns.is_empty() {
            m.insert("dns_server".into(), json!(self.dns));
        }
        if !self.hosts.is_empty() {
            let hosts: Vec<String> = self
                .hosts
                .iter()
                .map(|(name, address)| format!("{name}:{address}"))
                .collect();
            m.insert("hostadd".into(), json!(hosts));
        }
        let files: Vec<Value> = self
            .secrets
            .iter()
            .filter(|s| s.env.is_none())
            // Without a mode the file has no permissions at all; this is what the CLI sets.
            .map(|s| json!({"source": s.name, "mode": 0o444}))
            .collect();
        if !files.is_empty() {
            m.insert("secrets".into(), Value::Array(files));
        }
        let env: Map<String, Value> = self
            .secrets
            .iter()
            .filter_map(|s| Some((s.env.clone()?, json!(s.name))))
            .collect();
        if !env.is_empty() {
            m.insert("secret_env".into(), Value::Object(env));
        }
        if self.security.privileged {
            m.insert("privileged".into(), json!(true));
        }
        if self.security.read_only_root {
            m.insert("read_only_filesystem".into(), json!(true));
            // What `podman run --read-only` does too: most programs need somewhere to write.
            m.insert("read_write_tmpfs".into(), json!(true));
        }
        if self.security.no_new_privileges {
            m.insert("no_new_privileges".into(), json!(true));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> RunSpec {
        RunSpec {
            image: "nginx".into(),
            ..Default::default()
        }
    }

    #[test]
    fn minimal_spec_only_has_the_image() {
        let v = base().to_json();
        assert_eq!(v, json!({"image": "docker.io/library/nginx"}));
    }

    #[test]
    fn basic_fields() {
        let spec = RunSpec {
            name: "web".into(),
            ports: vec![(8080, 80)],
            env: vec![("A".into(), "b".into())],
            command: vec!["sh".into(), "-c".into(), "true".into()],
            remove_on_exit: true,
            ..base()
        };
        let v = spec.to_json();
        assert_eq!(v["name"], "web");
        assert_eq!(v["portmappings"][0]["host_port"], 8080);
        assert_eq!(v["portmappings"][0]["container_port"], 80);
        assert_eq!(v["env"]["A"], "b");
        assert_eq!(v["command"], json!(["sh", "-c", "true"]));
        assert_eq!(v["remove"], true);
    }

    #[test]
    fn bind_and_named_volumes_use_different_fields() {
        let spec = RunSpec {
            mounts: vec![
                Mount::Bind {
                    host: "/Users/me/site".into(),
                    container: "/usr/share/nginx/html".into(),
                    read_only: true,
                },
                Mount::Volume {
                    name: "data".into(),
                    container: "/data".into(),
                    read_only: false,
                },
            ],
            ..base()
        };
        let v = spec.to_json();
        assert_eq!(
            v["mounts"],
            json!([{"type": "bind", "source": "/Users/me/site", "destination": "/usr/share/nginx/html", "options": ["ro"]}])
        );
        assert_eq!(
            v["volumes"],
            json!([{"Name": "data", "Dest": "/data", "Options": []}])
        );
    }

    #[test]
    fn network_modes() {
        let net = |network| RunSpec { network, ..base() }.to_json();
        assert!(net(NetworkMode::Default).get("netns").is_none());
        assert_eq!(net(NetworkMode::Host)["netns"], json!({"nsmode": "host"}));
        assert_eq!(net(NetworkMode::None)["netns"], json!({"nsmode": "none"}));
        let named = net(NetworkMode::Named("backend".into()));
        assert_eq!(named["netns"], json!({"nsmode": "bridge"}));
        assert_eq!(named["networks"], json!({"backend": {}}));
    }

    #[test]
    fn restart_policies() {
        let pol = |restart| RunSpec { restart, ..base() }.to_json();
        assert!(pol(RestartPolicy::No).get("restart_policy").is_none());
        assert_eq!(pol(RestartPolicy::Always)["restart_policy"], "always");
        assert_eq!(
            pol(RestartPolicy::UnlessStopped)["restart_policy"],
            "unless-stopped"
        );
        let v = pol(RestartPolicy::OnFailure(3));
        assert_eq!(v["restart_policy"], "on-failure");
        assert_eq!(v["restart_tries"], 3);
        assert!(
            pol(RestartPolicy::OnFailure(0))
                .get("restart_tries")
                .is_none()
        );
    }

    #[test]
    fn resource_limits() {
        let v = RunSpec {
            memory_bytes: Some(512 * 1024 * 1024),
            cpus: Some(1.5),
            ..base()
        }
        .to_json();
        assert_eq!(v["resource_limits"]["memory"]["limit"], 0x2000_0000_u64);
        assert_eq!(v["resource_limits"]["cpu"]["quota"], 150_000);
        assert_eq!(v["resource_limits"]["cpu"]["period"], 100_000);
        assert!(base().to_json().get("resource_limits").is_none());
    }

    #[test]
    fn options_use_podmans_names() {
        let v = RunSpec {
            interactive: true,
            entrypoint: vec!["/bin/sh".into(), "-c".into()],
            workdir: "/srv".into(),
            user: "1000:1000".into(),
            hostname: "box".into(),
            dns: vec![IpAddr::from([1, 1, 1, 1])],
            hosts: vec![("db".into(), "10.0.0.5".into())],
            secrets: vec![
                SecretUse {
                    name: "cert".into(),
                    env: None,
                },
                SecretUse {
                    name: "api-token".into(),
                    env: Some("TOKEN".into()),
                },
            ],
            security: Security {
                privileged: true,
                read_only_root: true,
                no_new_privileges: true,
                cap_add: vec!["CAP_NET_ADMIN".into()],
                cap_drop: vec!["ALL".into()],
            },
            ..base()
        }
        .to_json();
        assert_eq!(
            v,
            json!({
                "image": "docker.io/library/nginx",
                "terminal": true,
                "stdin": true,
                "entrypoint": ["/bin/sh", "-c"],
                "work_dir": "/srv",
                "user": "1000:1000",
                "hostname": "box",
                "dns_server": ["1.1.1.1"],
                "hostadd": ["db:10.0.0.5"],
                "secrets": [{"source": "cert", "mode": 292}],
                "secret_env": {"TOKEN": "api-token"},
                "privileged": true,
                "read_only_filesystem": true,
                "read_write_tmpfs": true,
                "no_new_privileges": true,
                "cap_add": ["CAP_NET_ADMIN"],
                "cap_drop": ["ALL"],
            })
        );
    }
}
