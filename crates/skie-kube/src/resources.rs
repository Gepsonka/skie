//! Display-ready summaries of core Kubernetes resources, parsed from `kubectl get -o json`.
//!
//! Parsing is intentionally lenient (missing fields become empty strings / zeros) because the
//! shape varies across Kubernetes versions and resource states.

use serde_json::Value;

use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Ok,
    Warn,
    Bad,
    Unknown,
}

/// The kinds Skie can inspect and manage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    Pod,
    Deployment,
    Job,
    CronJob,
    Service,
    Ingress,
    ConfigMap,
    Secret,
    /// A `PersistentVolumeClaim`.
    VolumeClaim,
    Node,
    Namespace,
}

impl ResourceKind {
    /// The name `kubectl` takes (`kubectl get pod web`). Kinds whose short name another API may
    /// also use carry their group.
    #[must_use]
    pub const fn kubectl(self) -> &'static str {
        match self {
            Self::Pod => "pod",
            Self::Deployment => "deployment",
            Self::Job => "job.batch",
            Self::CronJob => "cronjob.batch",
            Self::Service => "service",
            Self::Ingress => "ingress.networking.k8s.io",
            Self::ConfigMap => "configmap",
            Self::Secret => "secret",
            Self::VolumeClaim => "persistentvolumeclaim",
            Self::Node => "node",
            Self::Namespace => "namespace",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pod => "Pod",
            Self::Deployment => "Deployment",
            Self::Job => "Job",
            Self::CronJob => "Cron job",
            Self::Service => "Service",
            Self::Ingress => "Ingress",
            Self::ConfigMap => "Config map",
            Self::Secret => "Secret",
            Self::VolumeClaim => "Volume claim",
            Self::Node => "Node",
            Self::Namespace => "Namespace",
        }
    }

    #[must_use]
    pub const fn plural(self) -> &'static str {
        match self {
            Self::Pod => "Pods",
            Self::Deployment => "Deployments",
            Self::Job => "Jobs",
            Self::CronJob => "Cron jobs",
            Self::Service => "Services",
            Self::Ingress => "Ingresses",
            Self::ConfigMap => "Config maps",
            Self::Secret => "Secrets",
            Self::VolumeClaim => "Volume claims",
            Self::Node => "Nodes",
            Self::Namespace => "Namespaces",
        }
    }

    /// Titles of an [`Object`](crate::objects::Object)'s facts; none for kinds with a summary of
    /// their own.
    #[must_use]
    pub const fn columns(self) -> &'static [&'static str] {
        match self {
            Self::Job => &["Done"],
            Self::CronJob => &["Schedule", "Last run"],
            Self::Ingress => &["Class", "Hosts", "Address"],
            Self::ConfigMap => &["Keys"],
            Self::Secret => &["Type", "Keys"],
            Self::VolumeClaim => &["Capacity", "Access", "Storage class"],
            Self::Pod | Self::Deployment | Self::Service | Self::Node | Self::Namespace => &[],
        }
    }

    /// Whether its objects have a state to show.
    #[must_use]
    pub const fn has_status(self) -> bool {
        !matches!(
            self,
            Self::Service | Self::Ingress | Self::ConfigMap | Self::Secret
        )
    }

    /// Lives inside a namespace (so commands need one).
    #[must_use]
    pub const fn namespaced(self) -> bool {
        !matches!(self, Self::Node | Self::Namespace)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Namespace {
    pub name: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pod {
    pub name: String,
    pub namespace: String,
    /// kubectl-style status: phase, or the most telling container reason (`CrashLoopBackOff`…).
    pub status: String,
    pub health: Health,
    pub ready: String,
    pub restarts: u32,
    pub node: String,
    pub created: String,
    /// The names of its containers; the one kubectl picks by default comes first.
    pub containers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    pub name: String,
    pub namespace: String,
    pub desired: u32,
    pub ready: u32,
    pub updated: u32,
    pub available: u32,
    pub health: Health,
    pub created: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub namespace: String,
    pub kind: String,
    pub cluster_ip: String,
    pub external: String,
    pub ports: String,
    pub created: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub ready: bool,
    pub health: Health,
    pub roles: String,
    pub version: String,
    pub created: String,
}

pub(crate) fn items(json: &str) -> Result<Vec<Value>> {
    let v: Value = serde_json::from_str(json)?;
    Ok(match v {
        Value::Object(mut o) => match o.remove("items") {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    })
}

pub(crate) fn s(v: &Value, ptr: &str) -> String {
    v.pointer(ptr)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

pub(crate) fn n(v: &Value, ptr: &str) -> u32 {
    v.pointer(ptr)
        .and_then(Value::as_u64)
        .map_or(0, |x| u32::try_from(x).unwrap_or(u32::MAX))
}

pub(crate) fn arr<'a>(v: &'a Value, ptr: &str) -> &'a [Value] {
    v.pointer(ptr)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

/// Summarises `kubectl get namespaces -o json` output.
///
/// # Errors
///
/// [`Error::Json`](crate::Error::Json) if `json` is not valid JSON. A document without an `items` array parses as
/// an empty list.
pub fn parse_namespaces(json: &str) -> Result<Vec<Namespace>> {
    Ok(items(json)?
        .iter()
        .map(|i| Namespace {
            name: s(i, "/metadata/name"),
            status: s(i, "/status/phase"),
        })
        .collect())
}

/// Summarises `kubectl get pods -o json` output.
///
/// # Errors
///
/// [`Error::Json`](crate::Error::Json) if `json` is not valid JSON. A document without an `items` array parses as
/// an empty list.
pub fn parse_pods(json: &str) -> Result<Vec<Pod>> {
    Ok(items(json)?.iter().map(pod).collect())
}

fn pod(i: &Value) -> Pod {
    let phase = s(i, "/status/phase");
    let statuses = arr(i, "/status/containerStatuses");
    let total = statuses.len().max(arr(i, "/spec/containers").len());
    let ready_count = statuses
        .iter()
        .filter(|c| c.get("ready").and_then(Value::as_bool).unwrap_or(false))
        .count();
    let restarts = statuses.iter().map(|c| n(c, "/restartCount")).sum();

    // Mirror kubectl: deletion wins, then a waiting/terminated reason, then the phase.
    let reason = statuses.iter().find_map(|c| {
        let waiting = s(c, "/state/waiting/reason");
        if !waiting.is_empty() {
            return Some(waiting);
        }
        let terminated = s(c, "/state/terminated/reason");
        (!terminated.is_empty() && terminated != "Completed").then_some(terminated)
    });
    let status = if i.pointer("/metadata/deletionTimestamp").is_some() {
        "Terminating".to_owned()
    } else {
        reason
            .or_else(|| Some(s(i, "/status/reason")).filter(|r| !r.is_empty()))
            .unwrap_or_else(|| phase.clone())
    };
    let health = match status.as_str() {
        "Running" | "Succeeded" | "Completed" => {
            if phase == "Running" && ready_count < total {
                Health::Warn
            } else {
                Health::Ok
            }
        }
        "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" => Health::Warn,
        "" => Health::Unknown,
        _ => Health::Bad,
    };
    let default = s(
        i,
        "/metadata/annotations/kubectl.kubernetes.io~1default-container",
    );
    let mut containers: Vec<String> = arr(i, "/spec/containers")
        .iter()
        .map(|c| s(c, "/name"))
        .filter(|name| !name.is_empty())
        .collect();
    // A stable sort: the others keep their order.
    containers.sort_by_key(|name| *name != default);
    Pod {
        name: s(i, "/metadata/name"),
        namespace: s(i, "/metadata/namespace"),
        status,
        health,
        ready: format!("{ready_count}/{total}"),
        restarts,
        node: s(i, "/spec/nodeName"),
        created: s(i, "/metadata/creationTimestamp"),
        containers,
    }
}

/// Summarises `kubectl get deployments -o json` output.
///
/// # Errors
///
/// [`Error::Json`](crate::Error::Json) if `json` is not valid JSON. A document without an `items` array parses as
/// an empty list.
pub fn parse_deployments(json: &str) -> Result<Vec<Deployment>> {
    Ok(items(json)?
        .iter()
        .map(|i| {
            // `spec.replicas` defaults to 1 when omitted.
            let desired = i
                .pointer("/spec/replicas")
                .and_then(Value::as_u64)
                .map_or(1, |x| u32::try_from(x).unwrap_or(u32::MAX));
            let ready = n(i, "/status/readyReplicas");
            let health = if desired == 0 || ready >= desired {
                Health::Ok
            } else if ready == 0 {
                Health::Bad
            } else {
                Health::Warn
            };
            Deployment {
                name: s(i, "/metadata/name"),
                namespace: s(i, "/metadata/namespace"),
                desired,
                ready,
                updated: n(i, "/status/updatedReplicas"),
                available: n(i, "/status/availableReplicas"),
                health,
                created: s(i, "/metadata/creationTimestamp"),
            }
        })
        .collect())
}

/// Summarises `kubectl get services -o json` output.
///
/// # Errors
///
/// [`Error::Json`](crate::Error::Json) if `json` is not valid JSON. A document without an `items` array parses as
/// an empty list.
pub fn parse_services(json: &str) -> Result<Vec<Service>> {
    Ok(items(json)?
        .iter()
        .map(|i| {
            let ports = arr(i, "/spec/ports")
                .iter()
                .map(|p| {
                    let port = n(p, "/port");
                    let proto = s(p, "/protocol");
                    let node_port = n(p, "/nodePort");
                    let proto = if proto.is_empty() {
                        "TCP".into()
                    } else {
                        proto
                    };
                    if node_port > 0 {
                        format!("{port}:{node_port}/{proto}")
                    } else {
                        format!("{port}/{proto}")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let external = arr(i, "/status/loadBalancer/ingress")
                .iter()
                .map(|l| {
                    let ip = s(l, "/ip");
                    if ip.is_empty() { s(l, "/hostname") } else { ip }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let external = if external.is_empty() {
                arr(i, "/spec/externalIPs")
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                external
            };
            Service {
                name: s(i, "/metadata/name"),
                namespace: s(i, "/metadata/namespace"),
                kind: s(i, "/spec/type"),
                cluster_ip: s(i, "/spec/clusterIP"),
                external,
                ports,
                created: s(i, "/metadata/creationTimestamp"),
            }
        })
        .collect())
}

/// Summarises `kubectl get nodes -o json` output.
///
/// # Errors
///
/// [`Error::Json`](crate::Error::Json) if `json` is not valid JSON. A document without an `items` array parses as
/// an empty list.
pub fn parse_nodes(json: &str) -> Result<Vec<Node>> {
    Ok(items(json)?
        .iter()
        .map(|i| {
            let ready = arr(i, "/status/conditions")
                .iter()
                .any(|c| s(c, "/type") == "Ready" && s(c, "/status") == "True");
            let mut roles: Vec<String> = i
                .pointer("/metadata/labels")
                .and_then(Value::as_object)
                .map(|labels| {
                    labels
                        .keys()
                        .filter_map(|k| k.strip_prefix("node-role.kubernetes.io/"))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            roles.sort();
            Node {
                name: s(i, "/metadata/name"),
                ready,
                health: if ready { Health::Ok } else { Health::Bad },
                roles: if roles.is_empty() {
                    "<none>".into()
                } else {
                    roles.join(",")
                },
                version: s(i, "/status/nodeInfo/kubeletVersion"),
                created: s(i, "/metadata/creationTimestamp"),
            }
        })
        .collect())
}

/// Compact age like `kubectl get` (`45s`, `12m`, `3h`, `9d`) from an RFC 3339 UTC timestamp.
/// Returns an empty string when the timestamp can't be parsed.
#[must_use]
pub fn age(created: &str, now_unix: i64) -> String {
    let Some(then) = parse_rfc3339_utc(created) else {
        return String::new();
    };
    let secs = (now_unix - then).max(0);
    match secs {
        0..=119 => format!("{secs}s"),
        120..=7199 => format!("{}m", secs / 60),
        7200..=172_799 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// `2026-11-27T10:11:12Z` → unix seconds. Kubernetes always emits UTC with a `Z` suffix.
fn parse_rfc3339_utc(t: &str) -> Option<i64> {
    let t = t.strip_suffix('Z')?;
    let (date, time) = t.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut tm = time.split(':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (tm.next()??, tm.next()??, tm.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PODS: &str = r#"{"apiVersion":"v1","kind":"List","items":[
      {"metadata":{"name":"web-1","namespace":"default","creationTimestamp":"2026-11-27T10:00:00Z",
        "annotations":{"kubectl.kubernetes.io/default-container":"b"}},
       "spec":{"nodeName":"kind-control-plane","containers":[{"name":"a"},{"name":"b"}]},
       "status":{"phase":"Running","containerStatuses":[
         {"name":"a","ready":true,"restartCount":1,"state":{"running":{}}},
         {"name":"b","ready":true,"restartCount":2,"state":{"running":{}}}]}},
      {"metadata":{"name":"crashy","namespace":"default"},
       "spec":{"containers":[{"name":"a"}]},
       "status":{"phase":"Running","containerStatuses":[
         {"name":"a","ready":false,"restartCount":7,"state":{"waiting":{"reason":"CrashLoopBackOff"}}}]}},
      {"metadata":{"name":"booting","namespace":"default"},
       "spec":{"containers":[{"name":"a"}]},
       "status":{"phase":"Pending"}},
      {"metadata":{"name":"half","namespace":"default"},
       "spec":{"containers":[{"name":"a"},{"name":"b"}]},
       "status":{"phase":"Running","containerStatuses":[
         {"name":"a","ready":true,"restartCount":0,"state":{"running":{}}},
         {"name":"b","ready":false,"restartCount":0,"state":{"running":{}}}]}},
      {"metadata":{"name":"going","namespace":"default","deletionTimestamp":"2026-11-27T10:05:00Z"},
       "spec":{"containers":[{"name":"a"}]},"status":{"phase":"Running"}},
      {"metadata":{"name":"job-done","namespace":"batch"},
       "spec":{"containers":[{"name":"a"}]},
       "status":{"phase":"Succeeded","containerStatuses":[
         {"name":"a","ready":false,"restartCount":0,"state":{"terminated":{"reason":"Completed"}}}]}}
    ]}"#;

    #[test]
    fn pod_status_ready_and_restarts() {
        let pods = parse_pods(PODS).unwrap();
        assert_eq!(pods.len(), 6);
        let web = &pods[0];
        assert_eq!(
            (web.status.as_str(), web.ready.as_str()),
            ("Running", "2/2")
        );
        assert_eq!(web.restarts, 3);
        assert_eq!(web.node, "kind-control-plane");
        assert_eq!(web.health, Health::Ok);
        assert_eq!(web.containers, ["b", "a"], "the default one first");
        assert_eq!(pods[3].containers, ["a", "b"], "else as they are listed");

        assert_eq!(pods[1].status, "CrashLoopBackOff");
        assert_eq!(pods[1].health, Health::Bad);
        assert_eq!(pods[1].restarts, 7);

        assert_eq!(pods[2].status, "Pending");
        assert_eq!(pods[2].ready, "0/1");
        assert_eq!(pods[2].health, Health::Warn);

        assert_eq!(pods[3].ready, "1/2");
        assert_eq!(pods[3].health, Health::Warn);

        assert_eq!(pods[4].status, "Terminating");

        assert_eq!(pods[5].status, "Succeeded");
        assert_eq!(pods[5].health, Health::Ok);
        assert_eq!(pods[5].namespace, "batch");
    }

    #[test]
    fn deployments() {
        let json = r#"{"items":[
          {"metadata":{"name":"api","namespace":"prod"},"spec":{"replicas":3},
           "status":{"readyReplicas":3,"updatedReplicas":3,"availableReplicas":3}},
          {"metadata":{"name":"rolling","namespace":"prod"},"spec":{"replicas":4},
           "status":{"readyReplicas":2,"updatedReplicas":3,"availableReplicas":2}},
          {"metadata":{"name":"down","namespace":"prod"},"spec":{"replicas":2},"status":{}},
          {"metadata":{"name":"implicit","namespace":"prod"},"spec":{},"status":{"readyReplicas":1}}
        ]}"#;
        let d = parse_deployments(json).unwrap();
        assert_eq!((d[0].desired, d[0].ready, d[0].health), (3, 3, Health::Ok));
        assert_eq!((d[1].updated, d[1].health), (3, Health::Warn));
        assert_eq!((d[2].ready, d[2].health), (0, Health::Bad));
        assert_eq!((d[3].desired, d[3].health), (1, Health::Ok));
    }

    #[test]
    fn services() {
        let json = r#"{"items":[
          {"metadata":{"name":"kubernetes","namespace":"default"},
           "spec":{"type":"ClusterIP","clusterIP":"10.96.0.1","ports":[{"port":443,"protocol":"TCP"}]}},
          {"metadata":{"name":"web","namespace":"default"},
           "spec":{"type":"LoadBalancer","clusterIP":"10.96.1.2",
                   "ports":[{"port":80,"nodePort":30080,"protocol":"TCP"},{"port":53,"protocol":"UDP"}]},
           "status":{"loadBalancer":{"ingress":[{"ip":"203.0.113.9"}]}}},
          {"metadata":{"name":"ext","namespace":"default"},
           "spec":{"type":"ClusterIP","clusterIP":"None","externalIPs":["198.51.100.4"]}}
        ]}"#;
        let s = parse_services(json).unwrap();
        assert_eq!(s[0].ports, "443/TCP");
        assert_eq!(s[0].external, "");
        assert_eq!(s[1].ports, "80:30080/TCP, 53/UDP");
        assert_eq!(s[1].external, "203.0.113.9");
        assert_eq!(s[1].kind, "LoadBalancer");
        assert_eq!(s[2].external, "198.51.100.4");
        assert_eq!(s[2].ports, "");
    }

    #[test]
    fn nodes_and_namespaces() {
        let json = r#"{"items":[
          {"metadata":{"name":"cp","labels":{"node-role.kubernetes.io/control-plane":"","kubernetes.io/os":"linux"}},
           "status":{"nodeInfo":{"kubeletVersion":"v1.31.0"},"conditions":[{"type":"Ready","status":"True"}]}},
          {"metadata":{"name":"w1"},
           "status":{"nodeInfo":{"kubeletVersion":"v1.31.0"},"conditions":[{"type":"Ready","status":"False"}]}}
        ]}"#;
        let n = parse_nodes(json).unwrap();
        assert_eq!((n[0].ready, n[0].roles.as_str()), (true, "control-plane"));
        assert_eq!(n[0].version, "v1.31.0");
        assert_eq!(
            (n[1].ready, n[1].roles.as_str(), n[1].health),
            (false, "<none>", Health::Bad)
        );

        let ns = parse_namespaces(
            r#"{"items":[{"metadata":{"name":"default"},"status":{"phase":"Active"}},{"metadata":{"name":"old"},"status":{"phase":"Terminating"}}]}"#,
        )
        .unwrap();
        assert_eq!(
            ns[0],
            Namespace {
                name: "default".into(),
                status: "Active".into()
            }
        );
        assert_eq!(ns[1].status, "Terminating");
    }

    #[test]
    fn empty_and_malformed_documents() {
        assert!(parse_pods(r#"{"items":[]}"#).unwrap().is_empty());
        assert!(parse_pods("{}").unwrap().is_empty());
        assert!(parse_pods("not json").is_err());
    }

    #[test]
    fn age_formatting() {
        let now = parse_rfc3339_utc("2026-11-27T12:00:00Z").unwrap();
        assert_eq!(age("2026-11-27T11:59:30Z", now), "30s");
        assert_eq!(age("2026-11-27T11:30:00Z", now), "30m");
        assert_eq!(age("2026-11-27T07:00:00Z", now), "5h");
        assert_eq!(age("2026-11-17T12:00:00Z", now), "10d");
        assert_eq!(age("garbage", now), "");
        // Clock skew never yields negative ages.
        assert_eq!(age("2026-11-27T12:00:05Z", now), "0s");
    }

    #[test]
    fn rfc3339_known_values() {
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_utc("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(
            parse_rfc3339_utc("2024-02-29T23:59:59Z"),
            Some(1_709_251_199)
        );
    }
}
