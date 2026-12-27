//! Serde models for the subset of the libpod REST API the UI consumes.
//!
//! Podman happily returns `null` for empty lists/maps, so collection fields go through
//! `nullable`. Every struct is `#[serde(default)]` so new/missing fields never break parsing.

use std::collections::HashMap;

use serde::{Deserialize, Deserializer, Serialize};

pub(crate) fn nullable<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct PortMapping {
    pub host_ip: String,
    pub container_port: u16,
    pub host_port: u16,
    pub range: u16,
    pub protocol: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerState {
    Running,
    Paused,
    Created,
    Exited,
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Container {
    pub id: String,
    #[serde(deserialize_with = "nullable")]
    pub names: Vec<String>,
    pub image: String,
    #[serde(rename = "ImageID")]
    pub image_id: String,
    #[serde(deserialize_with = "nullable")]
    pub command: Vec<String>,
    pub state: String,
    /// What its health check says; empty without one. Outdated once it has stopped.
    pub status: String,
    /// RFC 3339 timestamp; see [`Container::created_unix`].
    pub created: String,
    /// Unix seconds (negative when the container never started).
    pub started_at: i64,
    #[serde(deserialize_with = "nullable")]
    pub ports: Vec<PortMapping>,
    /// The networks it is in, by name.
    #[serde(deserialize_with = "nullable")]
    pub networks: Vec<String>,
    pub pod: String,
    pub pod_name: String,
    #[serde(deserialize_with = "nullable")]
    pub labels: HashMap<String, String>,
    pub is_infra: bool,
}

impl Container {
    pub fn name(&self) -> &str {
        self.names.first().map_or(self.id.as_str(), String::as_str)
    }

    #[must_use]
    pub fn short_id(&self) -> &str {
        short_id(&self.id)
    }

    #[must_use]
    pub fn container_state(&self) -> ContainerState {
        match self.state.as_str() {
            "running" => ContainerState::Running,
            "paused" => ContainerState::Paused,
            "created" | "configured" => ContainerState::Created,
            "exited" | "stopped" => ContainerState::Exited,
            _ => ContainerState::Other,
        }
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        self.container_state() == ContainerState::Running
    }

    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.container_state() == ContainerState::Paused
    }

    #[must_use]
    pub fn created_unix(&self) -> Option<i64> {
        parse_rfc3339(&self.created)
    }
}

/// Parses `2026-11-27T00:13:48.578412032+01:00` (fraction and offset optional) to unix seconds.
#[must_use]
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let (date, time) = s.split_once(['T', 't', ' '])?;
    let mut date_parts = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, month, day) = (
        date_parts.next()??,
        date_parts.next()??,
        date_parts.next()??,
    );
    let (clock, offset) = time
        .find(['Z', 'z', '+', '-'])
        .map_or((time, "Z"), |i| (&time[..i], &time[i..]));
    let mut clock_parts = clock.split(':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let min: i64 = clock_parts.next()?.parse().ok()?;
    let sec: i64 = clock_parts.next()?.split('.').next()?.parse().ok()?;
    let offset_secs = match offset.as_bytes().first()? {
        b'Z' | b'z' => 0,
        sign => {
            let (oh, om) = offset[1..].split_once(':')?;
            let magnitude = oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60;
            if *sign == b'-' { -magnitude } else { magnitude }
        }
    };
    // Days since 1970-01-01 (Howard Hinnant's civil-from-days algorithm, inverted).
    let y = if month <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec - offset_secs)
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Image {
    pub id: String,
    #[serde(deserialize_with = "nullable")]
    pub repo_tags: Vec<String>,
    #[serde(deserialize_with = "nullable")]
    pub names: Vec<String>,
    pub size: i64,
    /// Unix seconds.
    pub created: i64,
    pub containers: i64,
    pub dangling: bool,
    pub read_only: bool,
    /// A multi-platform image: only a list of others, so its size says nothing.
    #[serde(deserialize_with = "nullable")]
    pub is_manifest_list: bool,
}

impl Image {
    #[must_use]
    pub fn short_id(&self) -> &str {
        short_id(self.id.strip_prefix("sha256:").unwrap_or(&self.id))
    }

    /// `(repository, tag)` for the first tag, or `("<none>", "<none>")` for dangling images.
    pub fn primary_tag(&self) -> (String, String) {
        let tag = self
            .repo_tags
            .first()
            .or_else(|| self.names.first())
            .map_or("<none>:<none>", String::as_str);
        match tag.rsplit_once(':') {
            // A ':' inside the registry host (e.g. localhost:5000/img) is not a tag separator.
            Some((repo, t)) if !t.contains('/') => (repo.to_owned(), t.to_owned()),
            _ => (tag.to_owned(), "latest".to_owned()),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PodContainer {
    pub id: String,
    pub names: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Pod {
    pub id: String,
    pub name: String,
    pub status: String,
    pub created: String,
    pub infra_id: String,
    #[serde(deserialize_with = "nullable")]
    pub containers: Vec<PodContainer>,
}

impl Pod {
    #[must_use]
    pub fn short_id(&self) -> &str {
        short_id(&self.id)
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub created_at: String,
    pub scope: String,
    #[serde(deserialize_with = "nullable")]
    pub labels: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Subnet {
    pub subnet: String,
    pub gateway: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
#[expect(
    clippy::struct_field_names,
    reason = "`network_interface` mirrors Podman's JSON key and is read by skie-app"
)]
pub struct Network {
    pub name: String,
    pub id: String,
    pub driver: String,
    pub network_interface: String,
    #[serde(deserialize_with = "nullable")]
    pub subnets: Vec<Subnet>,
    pub ipv6_enabled: bool,
    pub internal: bool,
    pub dns_enabled: bool,
    /// The servers its containers' names are looked up at; empty for the ones the engine uses.
    #[serde(deserialize_with = "nullable")]
    pub network_dns_servers: Vec<String>,
    pub created: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct HostInfo {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub kernel: String,
    pub cpus: u32,
    #[serde(rename = "memTotal")]
    pub mem_total: u64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct VersionInfo {
    #[serde(rename = "Version")]
    pub version: String,
    #[serde(rename = "APIVersion")]
    pub api_version: String,
}

/// The disk that images, containers and volumes are on. In bytes.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct StoreInfo {
    #[serde(rename = "graphRootAllocated")]
    pub allocated: u64,
    #[serde(rename = "graphRootUsed")]
    pub used: u64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Info {
    pub host: HostInfo,
    pub store: StoreInfo,
    pub version: VersionInfo,
}

fn short_id(id: &str) -> &str {
    id.get(..12).unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_container_with_nulls() {
        let json = r#"[{
            "Id": "0123456789abcdef0123456789abcdef",
            "Names": ["web"],
            "Image": "docker.io/library/nginx:latest",
            "ImageID": "abc",
            "Command": null,
            "State": "running",
            "Status": "Up 3 minutes",
            "Created": "2026-11-27T00:13:48.578412032+01:00",
            "StartedAt": 1700000100,
            "Ports": [{"host_ip":"","container_port":80,"host_port":8080,"range":1,"protocol":"tcp"}],
            "Pod": "", "PodName": "", "Labels": null, "IsInfra": false
        }]"#;
        let cs: Vec<Container> = serde_json::from_str(json).unwrap();
        let c = &cs[0];
        assert_eq!(c.name(), "web");
        assert_eq!(c.short_id(), "0123456789ab");
        assert!(c.is_running());
        assert!(c.command.is_empty() && c.labels.is_empty());
        assert_eq!(c.ports[0].host_port, 8080);
        assert_eq!(c.created_unix(), Some(1_795_734_828));
    }

    #[test]
    fn parses_rfc3339() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339("2026-11-27T00:13:48+01:00"),
            Some(1_795_734_828)
        );
        assert_eq!(
            parse_rfc3339("2000-03-01T12:00:00-05:00"),
            Some(951_930_000)
        );
        assert_eq!(parse_rfc3339("garbage"), None);
    }

    #[test]
    fn image_tag_splitting() {
        let mk = |t: &str| Image {
            repo_tags: vec![t.to_owned()],
            ..Default::default()
        };
        assert_eq!(
            mk("docker.io/library/nginx:1.25").primary_tag(),
            ("docker.io/library/nginx".into(), "1.25".into())
        );
        assert_eq!(
            mk("localhost:5000/app").primary_tag(),
            ("localhost:5000/app".into(), "latest".into())
        );
        assert_eq!(Image::default().primary_tag().0, "<none>");
    }

    #[test]
    fn tolerates_null_collections_elsewhere() {
        let pods: Vec<Pod> =
            serde_json::from_str(r#"[{"Id":"x","Name":"p","Containers":null}]"#).unwrap();
        assert!(pods[0].containers.is_empty());
        let nets: Vec<Network> =
            serde_json::from_str(r#"[{"name":"podman","subnets":null}]"#).unwrap();
        assert_eq!(nets[0].name, "podman");
    }
}
