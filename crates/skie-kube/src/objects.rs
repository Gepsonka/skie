//! The kinds that are a name, a state and a few facts: jobs, cron jobs, ingresses, config maps,
//! secrets and volume claims. One shape serves them all, so a list needs no code per kind.

use serde_json::Value;

use crate::{
    Error, Result,
    resources::{Health, ResourceKind, age, arr, items, n, s},
};

/// Where `kubectl apply` keeps a copy of the whole manifest, secret values included.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// One fact about an object, in the column of the same position in [`ResourceKind::columns`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fact {
    Text(String),
    /// An RFC 3339 time, shown as how long ago it was. Empty means never.
    Since(String),
}

impl Fact {
    #[must_use]
    pub fn text(&self, now_unix: i64) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Since(time) if time.is_empty() => "never".to_owned(),
            Self::Since(time) => age(time, now_unix),
        }
    }
}

/// An object's state, for kinds that have one, and its facts.
type Summary = (Option<(String, Health)>, Vec<Fact>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub kind: ResourceKind,
    pub name: String,
    pub namespace: String,
    /// `None` for kinds that have no state, such as config maps.
    pub status: Option<(String, Health)>,
    pub facts: Vec<Fact>,
    pub created: String,
}

/// Summarises `kubectl get <kind> -o json` output. A secret's values are not kept.
///
/// # Errors
///
/// [`Error::Json`] if `json` is not valid JSON, [`Error::Invalid`] for a kind with its own summary
/// (see [`resources`](crate::resources)).
pub fn parse(kind: ResourceKind, json: &str) -> Result<Vec<Object>> {
    let summary: fn(&Value) -> Summary = match kind {
        ResourceKind::Job => job,
        ResourceKind::CronJob => cron_job,
        ResourceKind::Ingress => ingress,
        ResourceKind::ConfigMap => |i| (None, vec![Fact::Text(keys(i))]),
        ResourceKind::Secret => |i| (None, vec![Fact::Text(s(i, "/type")), Fact::Text(keys(i))]),
        ResourceKind::VolumeClaim => volume_claim,
        ResourceKind::Pod
        | ResourceKind::Deployment
        | ResourceKind::Service
        | ResourceKind::Node
        | ResourceKind::Namespace => {
            return Err(Error::Invalid(format!(
                "{} objects have their own summary",
                kind.label()
            )));
        }
    };
    let object = |i: &Value| {
        let (status, facts) = summary(i);
        let status = match i.pointer("/metadata/deletionTimestamp") {
            Some(_) => Some(("Terminating".to_owned(), Health::Warn)),
            None => status,
        };
        Object {
            kind,
            name: s(i, "/metadata/name"),
            namespace: s(i, "/metadata/namespace"),
            status,
            facts,
            created: s(i, "/metadata/creationTimestamp"),
        }
    };
    Ok(items(json)?.iter().map(object).collect())
}

fn job(i: &Value) -> Summary {
    let is = |condition: &str| {
        arr(i, "/status/conditions")
            .iter()
            .any(|c| s(c, "/type") == condition && s(c, "/status") == "True")
    };
    let (label, health) = if is("Failed") {
        ("Failed", Health::Bad)
    } else if is("Complete") {
        ("Complete", Health::Ok)
    } else if is("Suspended") {
        ("Suspended", Health::Unknown)
    } else if n(i, "/status/active") > 0 {
        ("Running", Health::Warn)
    } else {
        ("Pending", Health::Warn)
    };
    let wanted = n(i, "/spec/completions").max(1);
    let done = format!("{}/{wanted}", n(i, "/status/succeeded"));
    (Some((label.to_owned(), health)), vec![Fact::Text(done)])
}

fn cron_job(i: &Value) -> Summary {
    let suspended = i.pointer("/spec/suspend").and_then(Value::as_bool);
    let (label, health) = if suspended == Some(true) {
        ("Suspended", Health::Unknown)
    } else if arr(i, "/status/active").is_empty() {
        ("Scheduled", Health::Ok)
    } else {
        ("Running", Health::Warn)
    };
    let (schedule, zone) = (s(i, "/spec/schedule"), s(i, "/spec/timeZone"));
    let schedule = if zone.is_empty() {
        schedule
    } else {
        format!("{schedule} ({zone})")
    };
    let last = s(i, "/status/lastScheduleTime");
    (
        Some((label.to_owned(), health)),
        vec![Fact::Text(schedule), Fact::Since(last)],
    )
}

fn ingress(i: &Value) -> Summary {
    let mut routes = Vec::new();
    for rule in arr(i, "/spec/rules") {
        let host = s(rule, "/host");
        let host = if host.is_empty() {
            "*".to_owned()
        } else {
            host
        };
        let paths = arr(rule, "/http/paths");
        if paths.is_empty() {
            routes.push(host.clone());
        }
        routes.extend(paths.iter().map(|p| {
            let path = s(p, "/path");
            format!("{host}{}", if path == "/" { "" } else { &path })
        }));
    }
    if routes.is_empty() && i.pointer("/spec/defaultBackend").is_some() {
        routes.push("*".to_owned());
    }
    routes.dedup();
    let class = i
        .pointer("/spec/ingressClassName")
        .or_else(|| i.pointer("/metadata/annotations/kubernetes.io~1ingress.class"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let address = arr(i, "/status/loadBalancer/ingress")
        .iter()
        .map(|l| {
            let ip = s(l, "/ip");
            if ip.is_empty() { s(l, "/hostname") } else { ip }
        })
        .collect::<Vec<_>>()
        .join(", ");
    (
        None,
        vec![
            Fact::Text(class.to_owned()),
            Fact::Text(routes.join(", ")),
            Fact::Text(address),
        ],
    )
}

fn volume_claim(i: &Value) -> Summary {
    let phase = s(i, "/status/phase");
    let health = match phase.as_str() {
        "Bound" => Health::Ok,
        "Pending" => Health::Warn,
        "Lost" => Health::Bad,
        _ => Health::Unknown,
    };
    // What it got; until then, what it asked for.
    let capacity = i
        .pointer("/status/capacity/storage")
        .or_else(|| i.pointer("/spec/resources/requests/storage"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let access = arr(i, "/spec/accessModes")
        .iter()
        .filter_map(Value::as_str)
        .map(|mode| match mode {
            "ReadWriteOnce" => "RWO",
            "ReadOnlyMany" => "ROX",
            "ReadWriteMany" => "RWX",
            "ReadWriteOncePod" => "RWOP",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(", ");
    (
        Some((phase, health)),
        vec![
            Fact::Text(capacity.to_owned()),
            Fact::Text(access),
            Fact::Text(s(i, "/spec/storageClassName")),
        ],
    )
}

/// The names in `data` and `binaryData`, never the values.
fn keys(i: &Value) -> String {
    let mut names: Vec<&str> = ["/data", "/binaryData"]
        .iter()
        .filter_map(|part| i.pointer(part)?.as_object())
        .flat_map(|entries| entries.keys().map(String::as_str))
        .collect();
    names.sort_unstable();
    names.join(", ")
}

/// A secret's YAML with every value, and the copy `kubectl apply` keeps of them, left out.
///
/// # Errors
///
/// [`Error::Invalid`] if `yaml` cannot be read; it is not shown then, as it may hold the values.
pub fn hide_values(yaml: &str) -> Result<String> {
    use serde_yaml_ng::Value as Yaml;

    let unreadable = |_| Error::Invalid("the secret's YAML could not be read".to_owned());
    let mut secret: Yaml = serde_yaml_ng::from_str(yaml).map_err(unreadable)?;
    for part in ["data", "stringData"] {
        if let Some(Yaml::Mapping(entries)) = secret.get_mut(part) {
            for (_, value) in entries.iter_mut() {
                *value = Yaml::String("(hidden)".to_owned());
            }
        }
    }
    if let Some(Yaml::Mapping(annotations)) = secret
        .get_mut("metadata")
        .and_then(|m| m.get_mut("annotations"))
    {
        annotations.shift_remove(LAST_APPLIED);
    }
    serde_yaml_ng::to_string(&secret).map_err(unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(kind: ResourceKind, item: &str) -> Object {
        let json = format!(r#"{{"items":[{item}]}}"#);
        let mut found = parse(kind, &json).unwrap();
        assert_eq!(found.len(), 1);
        let object = found.remove(0);
        assert_eq!(
            object.facts.len(),
            kind.columns().len(),
            "a fact per column"
        );
        object
    }

    fn facts(object: &Object) -> Vec<String> {
        object.facts.iter().map(|f| f.text(0)).collect()
    }

    fn status(object: &Object) -> (&str, Health) {
        let (label, health) = object.status.as_ref().unwrap();
        (label, *health)
    }

    #[test]
    fn jobs() {
        let done = one(
            ResourceKind::Job,
            r#"{"metadata":{"name":"migrate","namespace":"web"},"spec":{"completions":3},
                "status":{"succeeded":3,"conditions":[{"type":"SuccessCriteriaMet","status":"True"},{"type":"Complete","status":"True"}]}}"#,
        );
        assert_eq!(status(&done), ("Complete", Health::Ok));
        assert_eq!(
            (done.name.as_str(), done.namespace.as_str()),
            ("migrate", "web")
        );
        assert_eq!(facts(&done), ["3/3"]);

        let failed = r#"{"metadata":{},"spec":{},"status":{"failed":7,"conditions":[{"type":"Failed","status":"True"}]}}"#;
        assert_eq!(
            status(&one(ResourceKind::Job, failed)),
            ("Failed", Health::Bad)
        );
        let running = one(
            ResourceKind::Job,
            r#"{"metadata":{},"spec":{},"status":{"active":1,"conditions":[{"type":"Failed","status":"False"}]}}"#,
        );
        assert_eq!(status(&running), ("Running", Health::Warn));
        assert_eq!(facts(&running), ["0/1"]);
    }

    #[test]
    fn cron_jobs() {
        let never = one(
            ResourceKind::CronJob,
            r#"{"metadata":{},"spec":{"schedule":"0 3 * * *","timeZone":"Europe/Budapest","suspend":false},"status":{}}"#,
        );
        assert_eq!(status(&never), ("Scheduled", Health::Ok));
        assert_eq!(facts(&never), ["0 3 * * * (Europe/Budapest)", "never"]);

        let ran = one(
            ResourceKind::CronJob,
            r#"{"metadata":{},"spec":{"schedule":"@daily","suspend":true},"status":{"lastScheduleTime":"1970-01-01T00:00:00Z"}}"#,
        );
        assert_eq!(status(&ran), ("Suspended", Health::Unknown));
        assert_eq!(ran.facts[1].text(300), "5m");

        let busy =
            r#"{"metadata":{},"spec":{"schedule":"@daily"},"status":{"active":[{"name":"x"}]}}"#;
        assert_eq!(
            status(&one(ResourceKind::CronJob, busy)),
            ("Running", Health::Warn)
        );
    }

    #[test]
    fn ingresses() {
        let web = one(
            ResourceKind::Ingress,
            r#"{"metadata":{},"spec":{"ingressClassName":"traefik","rules":[
                  {"host":"shop.test","http":{"paths":[{"path":"/"},{"path":"/api"}]}},
                  {"http":{"paths":[{"path":"/health"}]}},{"host":"bare.test"}]},
                "status":{"loadBalancer":{"ingress":[{"ip":"10.0.0.5"},{"hostname":"lb.test"}]}}}"#,
        );
        assert_eq!(web.status, None);
        assert_eq!(
            facts(&web),
            [
                "traefik",
                "shop.test, shop.test/api, */health, bare.test",
                "10.0.0.5, lb.test"
            ]
        );
        let old = one(
            ResourceKind::Ingress,
            r#"{"metadata":{"annotations":{"kubernetes.io/ingress.class":"nginx"}},"spec":{"defaultBackend":{}}}"#,
        );
        assert_eq!(facts(&old), ["nginx", "*", ""]);
    }

    #[test]
    fn config_maps_and_secrets_show_names_but_no_values() {
        let map = one(
            ResourceKind::ConfigMap,
            r#"{"metadata":{},"data":{"b.ini":"x"},"binaryData":{"a.bin":"eA=="}}"#,
        );
        assert_eq!(facts(&map), ["a.bin, b.ini"]);
        let secret = one(
            ResourceKind::Secret,
            r#"{"metadata":{},"type":"Opaque","data":{"password":"aHVudGVyMg=="}}"#,
        );
        assert_eq!(facts(&secret), ["Opaque", "password"]);
        assert!(!format!("{secret:?}").contains("aHVudGVyMg"));
        assert_eq!(
            facts(&one(ResourceKind::ConfigMap, r#"{"metadata":{}}"#)),
            [""]
        );
    }

    #[test]
    fn volume_claims() {
        let bound = one(
            ResourceKind::VolumeClaim,
            r#"{"metadata":{},"spec":{"accessModes":["ReadWriteOnce","ReadOnlyMany"],"storageClassName":"local-path","resources":{"requests":{"storage":"1Gi"}}},
                "status":{"phase":"Bound","capacity":{"storage":"2Gi"}}}"#,
        );
        assert_eq!(status(&bound), ("Bound", Health::Ok));
        assert_eq!(facts(&bound), ["2Gi", "RWO, ROX", "local-path"]);

        let going = one(
            ResourceKind::VolumeClaim,
            r#"{"metadata":{"deletionTimestamp":"2026-01-01T00:00:00Z"},"spec":{"resources":{"requests":{"storage":"1Gi"}}},"status":{"phase":"Bound"}}"#,
        );
        assert_eq!(status(&going), ("Terminating", Health::Warn));
        assert_eq!(facts(&going)[0], "1Gi");
    }

    #[test]
    fn other_kinds_and_broken_answers_are_refused() {
        assert!(parse(ResourceKind::Pod, r#"{"items":[]}"#).is_err());
        assert!(parse(ResourceKind::Job, "oops").is_err());
        assert!(parse(ResourceKind::Job, "{}").unwrap().is_empty());
    }

    #[test]
    fn hidden_values_leave_no_trace() {
        let yaml = "apiVersion: v1\ndata:\n  password: aHVudGVyMg==\nkind: Secret\nmetadata:\n  annotations:\n    kubectl.kubernetes.io/last-applied-configuration: |\n      {\"data\":{\"password\":\"aHVudGVyMg==\"}}\n    team: web\n  name: db\ntype: Opaque\n";
        let shown = hide_values(yaml).unwrap();
        assert!(!shown.contains("aHVudGVyMg"), "{shown}");
        assert!(!shown.contains("last-applied"), "{shown}");
        for kept in [
            "password: (hidden)",
            "team: web",
            "name: db",
            "type: Opaque",
        ] {
            assert!(shown.contains(kept), "{shown}");
        }
        let error = hide_values("data: {password: aHVudGVyMg==").unwrap_err();
        assert!(!error.to_string().contains("aHVudGVyMg"));
    }
}
