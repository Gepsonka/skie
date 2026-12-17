//! Kubeconfig discovery and parsing.
//!
//! Only the parts Skie needs are read: context names, which cluster/user/namespace they point at,
//! the cluster's server URL and the file's `current-context`. Credentials are never parsed or
//! kept — `kubectl` is the one that uses them.

use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Deserializer};

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubeContext {
    pub name: String,
    pub cluster: String,
    pub user: String,
    /// Default namespace set on the context, if any.
    pub namespace: Option<String>,
    /// `server:` URL of the context's cluster, if the cluster entry exists.
    pub server: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kubeconfig {
    pub current_context: Option<String>,
    pub contexts: Vec<KubeContext>,
}

impl Kubeconfig {
    /// Parses kubeconfig YAML into its contexts.
    ///
    /// # Errors
    ///
    /// Returns serde's message if `yaml` is not valid YAML or does not have the kubeconfig shape.
    pub fn parse(yaml: &str) -> std::result::Result<Self, String> {
        let raw: RawConfig = serde_yaml_ng::from_str(yaml).map_err(|e| e.to_string())?;
        let contexts = raw
            .contexts
            .into_iter()
            .map(|c| {
                let server = raw
                    .clusters
                    .iter()
                    .find(|cl| cl.name == c.context.cluster)
                    .and_then(|cl| cl.cluster.server.clone());
                KubeContext {
                    name: c.name,
                    cluster: c.context.cluster,
                    user: c.context.user,
                    namespace: c.context.namespace.filter(|n| !n.is_empty()),
                    server,
                }
            })
            .collect();
        Ok(Self {
            current_context: raw.current_context.filter(|c| !c.is_empty()),
            contexts,
        })
    }

    /// Merges configs the way kubectl does for a `KUBECONFIG` list: the first file that sets
    /// `current-context` wins, and for duplicate context names the first definition wins.
    pub fn merge(configs: impl IntoIterator<Item = Self>) -> Self {
        let mut merged = Self::default();
        for cfg in configs {
            if merged.current_context.is_none() {
                merged.current_context = cfg.current_context;
            }
            for ctx in cfg.contexts {
                if !merged.contexts.iter().any(|c| c.name == ctx.name) {
                    merged.contexts.push(ctx);
                }
            }
        }
        merged
    }

    #[must_use]
    pub fn context(&self, name: &str) -> Option<&KubeContext> {
        self.contexts.iter().find(|c| c.name == name)
    }

    /// Loads the kubeconfig from the environment (`$KUBECONFIG`, else `~/.kube/config`).
    /// Missing files are fine (no kubeconfig means no contexts); unreadable or malformed ones are
    /// reported in the returned warnings while the remaining files are still used.
    #[must_use]
    pub fn load() -> (Self, Vec<String>) {
        let paths = config_paths(
            env::var_os("KUBECONFIG").as_deref(),
            skie_podman::home_dir().as_deref(),
        );
        Self::load_files(&paths)
    }

    #[must_use]
    pub fn load_files(paths: &[PathBuf]) -> (Self, Vec<String>) {
        let mut configs = Vec::new();
        let mut warnings = Vec::new();
        for path in paths {
            match read_file(path) {
                Ok(Some(cfg)) => configs.push(cfg),
                Ok(None) => {}
                Err(e) => warnings.push(e.to_string()),
            }
        }
        (Self::merge(configs), warnings)
    }
}

fn read_file(path: &Path) -> Result<Option<Kubeconfig>> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::Io(e)),
    };
    Kubeconfig::parse(&text)
        .map(Some)
        .map_err(|message| Error::Kubeconfig {
            path: path.display().to_string(),
            message,
        })
}

/// The kubeconfig files in effect: the `$KUBECONFIG` list (path-separator delimited), else
/// `~/.kube/config`.
#[must_use]
pub fn config_paths(kubeconfig_env: Option<&OsStr>, home: Option<&Path>) -> Vec<PathBuf> {
    if let Some(value) = kubeconfig_env {
        let paths: Vec<PathBuf> = env::split_paths(value)
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        if !paths.is_empty() {
            return paths;
        }
    }
    home.map(|h| vec![h.join(".kube").join("config")])
        .unwrap_or_default()
}

// ---- raw YAML shapes -------------------------------------------------------------------------

/// Kubeconfig writers emit `null` for empty lists; treat that as empty.
fn null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize, Default)]
struct RawConfig {
    #[serde(default, rename = "current-context")]
    current_context: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    contexts: Vec<Named<RawContext>>,
    #[serde(default, deserialize_with = "null_default")]
    clusters: Vec<NamedCluster>,
}

#[derive(Deserialize)]
struct Named<T> {
    name: String,
    context: T,
}

#[derive(Deserialize, Default)]
struct RawContext {
    #[serde(default)]
    cluster: String,
    #[serde(default)]
    user: String,
    #[serde(default)]
    namespace: Option<String>,
}

#[derive(Deserialize)]
struct NamedCluster {
    name: String,
    #[serde(default)]
    cluster: RawCluster,
}

#[derive(Deserialize, Default)]
struct RawCluster {
    #[serde(default)]
    server: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIND: &str = "
apiVersion: v1
kind: Config
current-context: kind-dev
preferences: {}
clusters:
- cluster:
    certificate-authority-data: LS0tLS1CRUdJTg==
    server: https://127.0.0.1:6443
  name: kind-dev
- cluster:
    server: https://prod.example.com
  name: prod
contexts:
- context:
    cluster: kind-dev
    user: kind-dev
  name: kind-dev
- context:
    cluster: prod
    user: admin
    namespace: payments
  name: prod-admin
users:
- name: kind-dev
  user:
    client-certificate-data: AAAA
    client-key-data: BBBB
- name: admin
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1beta1
      command: aws
";

    #[test]
    fn parses_contexts_and_current() {
        let cfg = Kubeconfig::parse(KIND).unwrap();
        assert_eq!(cfg.current_context.as_deref(), Some("kind-dev"));
        assert_eq!(cfg.contexts.len(), 2);
        let kind = cfg.context("kind-dev").unwrap();
        assert_eq!(kind.cluster, "kind-dev");
        assert_eq!(kind.user, "kind-dev");
        assert_eq!(kind.namespace, None);
        assert_eq!(kind.server.as_deref(), Some("https://127.0.0.1:6443"));
        let prod = cfg.context("prod-admin").unwrap();
        assert_eq!(prod.namespace.as_deref(), Some("payments"));
        assert_eq!(prod.server.as_deref(), Some("https://prod.example.com"));
    }

    #[test]
    fn null_lists_and_missing_fields_are_empty() {
        let cfg = Kubeconfig::parse(
            "apiVersion: v1\nkind: Config\nclusters: null\ncontexts: null\ncurrent-context: \"\"\n",
        )
        .unwrap();
        assert!(cfg.contexts.is_empty());
        assert_eq!(cfg.current_context, None);
        assert_eq!(Kubeconfig::parse("{}").unwrap(), Kubeconfig::default());
    }

    #[test]
    fn context_with_unknown_cluster_has_no_server() {
        let cfg = Kubeconfig::parse(
            "contexts:\n- name: lost\n  context:\n    cluster: gone\n    user: u\n",
        )
        .unwrap();
        assert_eq!(cfg.contexts[0].server, None);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Kubeconfig::parse("contexts: [unclosed").is_err());
        assert!(Kubeconfig::parse("contexts:\n- not-a-context\n").is_err());
    }

    #[test]
    fn merge_first_file_wins() {
        let a = Kubeconfig::parse(
            "current-context: a1\ncontexts:\n- name: a1\n  context: {cluster: c, user: u}\n- name: shared\n  context: {cluster: from-a, user: u}\n",
        )
        .unwrap();
        let b = Kubeconfig::parse(
            "current-context: b1\ncontexts:\n- name: b1\n  context: {cluster: c, user: u}\n- name: shared\n  context: {cluster: from-b, user: u}\n",
        )
        .unwrap();
        let m = Kubeconfig::merge([a, b]);
        assert_eq!(m.current_context.as_deref(), Some("a1"));
        let names: Vec<_> = m.contexts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a1", "shared", "b1"]);
        assert_eq!(m.context("shared").unwrap().cluster, "from-a");
    }

    #[test]
    fn merge_takes_current_context_from_first_file_that_sets_one() {
        let a =
            Kubeconfig::parse("contexts:\n- name: a\n  context: {cluster: c, user: u}\n").unwrap();
        let b = Kubeconfig::parse("current-context: b\n").unwrap();
        assert_eq!(
            Kubeconfig::merge([a, b]).current_context.as_deref(),
            Some("b")
        );
    }

    #[test]
    fn config_paths_prefers_kubeconfig_env() {
        let home = Path::new("/home/me");
        assert_eq!(
            config_paths(None, Some(home)),
            vec![PathBuf::from("/home/me/.kube/config")]
        );
        let joined = env::join_paths(["/a/config", "/b/config"]).unwrap();
        assert_eq!(
            config_paths(Some(&joined), Some(home)),
            vec![PathBuf::from("/a/config"), PathBuf::from("/b/config")]
        );
        // An empty variable falls back to the default location.
        assert_eq!(
            config_paths(Some(OsStr::new("")), Some(home)),
            vec![PathBuf::from("/home/me/.kube/config")]
        );
        assert!(config_paths(None, None).is_empty());
    }

    #[test]
    fn load_files_skips_missing_and_reports_malformed() {
        let dir = env::temp_dir().join(format!("skie-kube-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good");
        let bad = dir.join("bad");
        fs::write(&good, KIND).unwrap();
        fs::write(&bad, "contexts: [oops").unwrap();
        let (cfg, warnings) = Kubeconfig::load_files(&[dir.join("missing"), bad, good]);
        assert_eq!(cfg.contexts.len(), 2);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("bad"));
        fs::remove_dir_all(&dir).ok();
    }
}
