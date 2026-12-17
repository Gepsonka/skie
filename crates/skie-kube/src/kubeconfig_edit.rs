//! Editing kubeconfig files: adding Skie's local cluster and removing it again.
//!
//! Everything works on parsed YAML, replaces entries by name (never duplicating), keeps every
//! other entry and key untouched, and leaves `current-context` alone unless it would dangle.
//! Writing is atomic and keeps a one-time backup of the original file.

use std::{fs, path::Path};

use serde_yaml_ng::{Mapping, Value};

use crate::{Error, Result};

fn parse(yaml: &str) -> Result<Mapping> {
    if yaml.trim().is_empty() {
        return Ok(Mapping::new());
    }
    match serde_yaml_ng::from_str::<Value>(yaml).map_err(|e| Error::Invalid(e.to_string()))? {
        Value::Mapping(m) => Ok(m),
        Value::Null => Ok(Mapping::new()),
        _ => Err(Error::Invalid(
            "the kubeconfig is not a YAML mapping".into(),
        )),
    }
}

fn key(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn list_mut<'a>(doc: &'a mut Mapping, name: &str) -> &'a mut Vec<Value> {
    let entry = doc
        .entry(key(name))
        .or_insert_with(|| Value::Sequence(vec![]));
    if !matches!(entry, Value::Sequence(_)) {
        *entry = Value::Sequence(vec![]);
    }
    match entry {
        Value::Sequence(v) => v,
        _ => unreachable!(),
    }
}

fn entry_name(v: &Value) -> Option<&str> {
    v.get("name").and_then(Value::as_str)
}

/// Inserts `item` into the named list, replacing an entry with the same name.
#[allow(
    clippy::indexing_slicing,
    reason = "the index comes from a `position` search over the same list just above"
)]
fn upsert(list: &mut Vec<Value>, item: Value) {
    let name = entry_name(&item).map(str::to_owned);
    match list.iter().position(|v| entry_name(v) == name.as_deref()) {
        Some(i) => list[i] = item,
        None => list.push(item),
    }
}

fn dump(doc: Mapping) -> Result<String> {
    serde_yaml_ng::to_string(&Value::Mapping(doc)).map_err(|e| Error::Invalid(e.to_string()))
}

/// Takes a single-cluster kubeconfig (what k3s writes: everything called `default`) and renames
/// its cluster, user and context to `name`, pointing the cluster at `server`.
///
/// # Errors
///
/// [`Error::Invalid`] if `yaml` is not a YAML mapping or does not have exactly one cluster, user
/// and context.
#[allow(
    clippy::indexing_slicing,
    reason = "the index comes from a `position` search over the same list just above"
)]
pub fn retarget(yaml: &str, name: &str, server: &str) -> Result<String> {
    let mut doc = parse(yaml)?;
    let mut ok = true;
    for (list, field) in [
        ("clusters", "cluster"),
        ("users", "user"),
        ("contexts", "context"),
    ] {
        let items = list_mut(&mut doc, list);
        if items.len() != 1 {
            ok = false;
            continue;
        }
        if let Value::Mapping(m) = &mut items[0] {
            m.insert(key("name"), key(name));
            if let Some(Value::Mapping(body)) = m.get_mut(key(field)) {
                match field {
                    "cluster" => {
                        body.insert(key("server"), key(server));
                    }
                    "context" => {
                        body.insert(key("cluster"), key(name));
                        body.insert(key("user"), key(name));
                    }
                    _ => {}
                }
            }
        }
    }
    if !ok {
        return Err(Error::Invalid(
            "expected a kubeconfig with exactly one cluster, user and context".into(),
        ));
    }
    doc.insert(key("current-context"), key(name));
    dump(doc)
}

/// Merges the clusters, users and contexts of `add` into `existing`. Same-named entries are
/// replaced. `current-context` is only set (to `add`'s) when `existing` has none.
///
/// # Errors
///
/// [`Error::Invalid`] if either input is not valid YAML or not a mapping.
pub fn merge(existing: &str, add: &str) -> Result<String> {
    let mut base = parse(existing)?;
    let incoming = parse(add)?;
    for list in ["clusters", "users", "contexts"] {
        let target = list_mut(&mut base, list);
        if let Some(Value::Sequence(items)) = incoming.get(list) {
            for item in items {
                upsert(target, item.clone());
            }
        }
    }
    base.entry(key("apiVersion")).or_insert_with(|| key("v1"));
    base.entry(key("kind")).or_insert_with(|| key("Config"));
    let has_current = base
        .get("current-context")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty());
    if !has_current && let Some(c) = incoming.get("current-context") {
        base.insert(key("current-context"), c.clone());
    }
    dump(base)
}

/// Removes the context called `name` plus the cluster and user it referenced (when no other
/// context still uses them). Clears `current-context` if it pointed at it.
///
/// # Errors
///
/// [`Error::Invalid`] if `existing` is not valid YAML or not a mapping.
pub fn remove(existing: &str, name: &str) -> Result<String> {
    let mut doc = parse(existing)?;
    let (mut cluster, mut user) = (None, None);
    if let Some(Value::Sequence(ctxs)) = doc.get_mut("contexts") {
        if let Some(c) = ctxs.iter().find(|c| entry_name(c) == Some(name)) {
            cluster = c.pointer_str("context", "cluster");
            user = c.pointer_str("context", "user");
        }
        ctxs.retain(|c| entry_name(c) != Some(name));
    }
    let still_used = |doc: &Mapping, field: &str, wanted: &Option<String>| {
        doc.get("contexts")
            .and_then(Value::as_sequence)
            .is_some_and(|ctxs| {
                ctxs.iter()
                    .any(|c| c.pointer_str("context", field) == *wanted)
            })
    };
    for (list, field, wanted) in [("clusters", "cluster", &cluster), ("users", "user", &user)] {
        if wanted.is_some() && !still_used(&doc, field, wanted) {
            let w = wanted.clone();
            if let Some(Value::Sequence(items)) = doc.get_mut(list) {
                items.retain(|i| entry_name(i) != w.as_deref());
            }
        }
    }
    if doc.get("current-context").and_then(Value::as_str) == Some(name) {
        doc.insert(key("current-context"), key(""));
    }
    dump(doc)
}

trait Peek {
    fn pointer_str(&self, outer: &str, inner: &str) -> Option<String>;
}

impl Peek for Value {
    fn pointer_str(&self, outer: &str, inner: &str) -> Option<String> {
        self.get(outer)?.get(inner)?.as_str().map(str::to_owned)
    }
}

/// Whether `existing` has a context called `name`.
#[must_use]
pub fn has_context(existing: &str, name: &str) -> bool {
    parse(existing)
        .ok()
        .and_then(|d| d.get("contexts").and_then(Value::as_sequence).cloned())
        .is_some_and(|c| c.iter().any(|c| entry_name(c) == Some(name)))
}

/// Writes `contents` to `path` atomically (temp file + rename, mode 0600), after copying any
/// existing file to `<path>.skie-backup` once.
///
/// # Errors
///
/// [`Error::Io`] if the directory cannot be created, or the backup, temp file, permissions or
/// rename fail.
pub fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if path.exists() {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config");
        let backup = path.with_file_name(format!("{name}.skie-backup"));
        if !backup.exists() {
            fs::copy(path, &backup)?;
        }
    }
    let tmp = path.with_extension("skie-tmp");
    fs::write(&tmp, contents)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kubeconfig::Kubeconfig;

    const K3S: &str = "apiVersion: v1\nclusters:\n- cluster:\n    certificate-authority-data: Q0E=\n    server: https://127.0.0.1:6443\n  name: default\ncontexts:\n- context:\n    cluster: default\n    user: default\n  name: default\ncurrent-context: default\nkind: Config\npreferences: {}\nusers:\n- name: default\n  user:\n    client-certificate-data: Q0VSVA==\n    client-key-data: S0VZ\n";

    const MINE: &str = "apiVersion: v1\nkind: Config\ncurrent-context: work\nclusters:\n- name: work-cluster\n  cluster:\n    server: https://work.example\ncontexts:\n- name: work\n  context:\n    cluster: work-cluster\n    user: me\n    namespace: prod\nusers:\n- name: me\n  user:\n    token: secret\n";

    #[test]
    fn retarget_renames_everything_and_points_at_the_server() {
        let out = retarget(K3S, "skie", "https://127.0.0.1:16443").unwrap();
        let cfg = Kubeconfig::parse(&out).unwrap();
        assert_eq!(cfg.contexts.len(), 1);
        let c = &cfg.contexts[0];
        assert_eq!(
            (c.name.as_str(), c.cluster.as_str(), c.user.as_str()),
            ("skie", "skie", "skie")
        );
        assert_eq!(c.server.as_deref(), Some("https://127.0.0.1:16443"));
        assert!(out.contains("client-key-data: S0VZ"), "credentials survive");
        // Anything but one cluster/user/context is refused.
        assert!(retarget(MINE.replace("users:", "users2:").as_str(), "skie", "x").is_err());
        assert!(retarget("[1]", "skie", "x").is_err());
    }

    #[test]
    fn merge_adds_without_disturbing_existing_entries() {
        let add = retarget(K3S, "skie", "https://127.0.0.1:6443").unwrap();
        let out = merge(MINE, &add).unwrap();
        let cfg = Kubeconfig::parse(&out).unwrap();
        let names: Vec<_> = cfg.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["work", "skie"]);
        // The user's current context and their namespace survive.
        assert_eq!(cfg.current_context.as_deref(), Some("work"));
        assert_eq!(cfg.contexts[0].namespace.as_deref(), Some("prod"));
        assert!(out.contains("token: secret"));
    }

    #[test]
    fn merge_is_idempotent_and_replaces_by_name() {
        let add = retarget(K3S, "skie", "https://127.0.0.1:6443").unwrap();
        let once = merge(MINE, &add).unwrap();
        let twice = merge(&once, &add).unwrap();
        assert_eq!(once, twice);
        let moved = retarget(K3S, "skie", "https://127.0.0.1:7000").unwrap();
        let out = merge(&once, &moved).unwrap();
        let cfg = Kubeconfig::parse(&out).unwrap();
        assert_eq!(cfg.contexts.len(), 2);
        assert_eq!(
            cfg.contexts[1].server.as_deref(),
            Some("https://127.0.0.1:7000")
        );
    }

    #[test]
    fn merge_into_nothing_creates_a_valid_config() {
        let add = retarget(K3S, "skie", "https://127.0.0.1:6443").unwrap();
        let out = merge("", &add).unwrap();
        let cfg = Kubeconfig::parse(&out).unwrap();
        assert_eq!(cfg.current_context.as_deref(), Some("skie"));
        assert!(out.contains("kind: Config"));
        assert!(has_context(&out, "skie") && !has_context(&out, "other"));
    }

    #[test]
    fn remove_takes_only_skies_entries() {
        let add = retarget(K3S, "skie", "https://127.0.0.1:6443").unwrap();
        let both = merge(MINE, &add).unwrap();
        let out = remove(&both, "skie").unwrap();
        assert_eq!(out.matches("name: skie").count(), 0, "{out}");
        let cfg = Kubeconfig::parse(&out).unwrap();
        assert_eq!(cfg.contexts.len(), 1);
        assert_eq!(cfg.current_context.as_deref(), Some("work"));
        assert!(out.contains("token: secret") && out.contains("work-cluster"));
        // Removing something absent changes nothing of substance.
        assert_eq!(
            Kubeconfig::parse(&remove(&out, "skie").unwrap())
                .unwrap()
                .contexts
                .len(),
            1
        );
    }

    #[test]
    fn remove_clears_a_dangling_current_context() {
        let add = retarget(K3S, "skie", "https://127.0.0.1:6443").unwrap();
        let only = merge("", &add).unwrap();
        let out = remove(&only, "skie").unwrap();
        let cfg = Kubeconfig::parse(&out).unwrap();
        assert!(cfg.contexts.is_empty());
        assert!(cfg.current_context.as_deref().unwrap_or("").is_empty());
    }

    #[test]
    fn shared_clusters_are_kept_while_another_context_uses_them() {
        let two = "clusters:\n- name: c\n  cluster: {server: 'https://x'}\nusers:\n- name: u\n  user: {}\ncontexts:\n- name: a\n  context: {cluster: c, user: u}\n- name: b\n  context: {cluster: c, user: u}\n";
        let out = remove(two, "a").unwrap();
        let cfg = Kubeconfig::parse(&out).unwrap();
        assert_eq!(cfg.contexts.len(), 1);
        assert_eq!(cfg.contexts[0].server.as_deref(), Some("https://x"));
    }

    #[test]
    fn write_is_atomic_private_and_backs_up_once() {
        let dir = std::env::temp_dir().join(format!("skie-kc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(".kube").join("config");
        write_atomic(&path, MINE).unwrap();
        assert!(
            !dir.join(".kube").join("config.skie-backup").exists(),
            "nothing to back up yet"
        );
        write_atomic(&path, "first: 1\n").unwrap();
        write_atomic(&path, "second: 2\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "second: 2\n");
        // The backup is the original, kept from the first overwrite only.
        assert_eq!(
            fs::read_to_string(dir.join(".kube").join("config.skie-backup")).unwrap(),
            MINE
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
