//! Running `kubectl` against an explicitly chosen cluster.
//!
//! Safety rule: nothing here ever falls back to kubectl's own "current context". Every
//! cluster-facing call takes a [`Target`] (or an explicit context name) and passes it as
//! `--context=…`, and [`Kubectl::apply`] additionally refuses to run without a namespace.

use std::{
    env,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

use crate::{
    Error, Result,
    resources::{self, Deployment, Namespace, Node, Pod, Service},
};

const REQUEST_TIMEOUT: &str = "--request-timeout=20s";

/// Where a command runs: one context, optionally narrowed to one namespace
/// (`None` = all namespaces, for list calls only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    context: String,
    namespace: Option<String>,
}

impl Target {
    pub fn new(context: impl Into<String>, namespace: Option<String>) -> Result<Self> {
        let context = context.into();
        check_context(&context)?;
        if let Some(ns) = &namespace {
            check_namespace(ns)?;
        }
        Ok(Self { context, namespace })
    }

    pub fn context(&self) -> &str {
        &self.context
    }

    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }
}

fn check_context(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.contains(['\n', '\0']) {
        return Err(Error::Invalid("choose a Kubernetes context first".into()));
    }
    Ok(())
}

/// Namespaces are DNS-1123 labels.
fn check_namespace(ns: &str) -> Result<()> {
    let valid = !ns.is_empty()
        && ns.len() <= 63
        && ns
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !ns.starts_with('-')
        && !ns.ends_with('-');
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "“{ns}” is not a valid namespace name"
        )))
    }
}

/// Executes `kubectl <args>` (optionally feeding `stdin`) and returns stdout.
pub trait Runner: Send + Sync {
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<String>;
}

/// Runs the real `kubectl` binary.
#[derive(Debug, Clone, Default)]
pub struct SystemRunner;

/// Locates `kubectl`. GUI apps launched from Finder don't inherit the shell PATH, so common
/// install locations are searched in addition to `$PATH`.
pub fn find_kubectl() -> Option<PathBuf> {
    let from_path = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    let extras = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/snap/bin",
    ]
    .map(PathBuf::from);
    from_path
        .into_iter()
        .chain(extras)
        .map(|dir| dir.join("kubectl"))
        .find(|p| p.is_file())
}

impl Runner for SystemRunner {
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<String> {
        let bin = find_kubectl().ok_or(Error::KubectlNotFound)?;
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn()?;
        if let (Some(input), Some(mut pipe)) = (stdin, child.stdin.take()) {
            // A failed write means kubectl exited early; its stderr explains why below.
            pipe.write_all(input.as_bytes()).ok();
        }
        let out = child.wait_with_output()?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(Error::Command {
                command: display_command(args),
                stderr: tidy_stderr(&String::from_utf8_lossy(&out.stderr)),
            })
        }
    }
}

/// kubectl prints the same klog line several times (`E1127 11:38:42.029780   37343
/// memcache.go:265] "Unhandled Error" err="…"`). Drop the log prefix and repeats so the UI shows
/// each problem once.
fn tidy_stderr(raw: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let line = match line.split_once("] ") {
            Some((prefix, rest))
                if prefix.starts_with(['E', 'W', 'I'])
                    && prefix[1..].starts_with(|c: char| c.is_ascii_digit()) =>
            {
                let rest = rest
                    .strip_prefix("\"Unhandled Error\" err=")
                    .unwrap_or(rest);
                rest.trim_matches('"').replace("\\\"", "\"")
            }
            _ => line.to_owned(),
        };
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    lines.join("\n")
}

fn display_command(args: &[String]) -> String {
    args.iter()
        .filter(|a| !a.starts_with("--request-timeout"))
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, Default)]
pub struct Kubectl<R = SystemRunner> {
    runner: R,
}

impl Kubectl<SystemRunner> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_installed() -> bool {
        find_kubectl().is_some()
    }
}

impl<R: Runner> Kubectl<R> {
    pub fn with_runner(runner: R) -> Self {
        Self { runner }
    }

    fn get(&self, target: &Target, resource: &str, namespaced: bool) -> Result<String> {
        let mut args = vec![format!("--context={}", target.context)];
        if namespaced {
            match &target.namespace {
                Some(ns) => args.push(format!("--namespace={ns}")),
                None => args.push("--all-namespaces".into()),
            }
        }
        args.extend(["get".into(), resource.into(), "-o".into(), "json".into()]);
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, None)
    }

    /// Cluster-scoped listing: only the context matters.
    fn get_cluster(&self, context: &str, resource: &str) -> Result<String> {
        let t = Target::new(context, None)?;
        self.get(&t, resource, false)
    }

    pub fn namespaces(&self, context: &str) -> Result<Vec<Namespace>> {
        resources::parse_namespaces(&self.get_cluster(context, "namespaces")?)
    }

    pub fn nodes(&self, context: &str) -> Result<Vec<Node>> {
        resources::parse_nodes(&self.get_cluster(context, "nodes")?)
    }

    pub fn pods(&self, target: &Target) -> Result<Vec<Pod>> {
        resources::parse_pods(&self.get(target, "pods", true)?)
    }

    pub fn deployments(&self, target: &Target) -> Result<Vec<Deployment>> {
        resources::parse_deployments(&self.get(target, "deployments", true)?)
    }

    pub fn services(&self, target: &Target) -> Result<Vec<Service>> {
        resources::parse_services(&self.get(target, "services", true)?)
    }

    /// `kubectl apply -f -` of `yaml` into the target's namespace. A namespace is mandatory, and
    /// `dry_run` asks the API server to validate without persisting anything.
    pub fn apply(&self, target: &Target, yaml: &str, dry_run: bool) -> Result<String> {
        let ns = target
            .namespace
            .as_deref()
            .ok_or_else(|| Error::Invalid("choose a namespace to deploy into".into()))?;
        if yaml.trim().is_empty() {
            return Err(Error::Invalid("there is no manifest to apply".into()));
        }
        let mut args = vec![
            format!("--context={}", target.context),
            format!("--namespace={ns}"),
            "apply".into(),
            "-f".into(),
            "-".into(),
        ];
        if dry_run {
            args.push("--dry-run=server".into());
        }
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, Some(yaml))
    }

    /// Makes `context` kubectl's default (`kubectl config use-context`), i.e. rewrites the
    /// kubeconfig's `current-context`. Only ever called from an explicit user action.
    pub fn use_context(&self, context: &str) -> Result<()> {
        check_context(context)?;
        let args = ["config".to_owned(), "use-context".into(), context.into()];
        self.runner.run(&args, None).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// Records calls and answers with a canned reply.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(Vec<String>, Option<String>)>>,
        reply: String,
    }

    impl Fake {
        fn replying(reply: &str) -> Self {
            Self {
                reply: reply.into(),
                ..Self::default()
            }
        }
    }

    impl Runner for &Fake {
        fn run(&self, args: &[String], stdin: Option<&str>) -> Result<String> {
            self.calls
                .lock()
                .unwrap()
                .push((args.to_vec(), stdin.map(str::to_owned)));
            Ok(self.reply.clone())
        }
    }

    fn last_args(f: &Fake) -> Vec<String> {
        f.calls.lock().unwrap().last().unwrap().0.clone()
    }

    #[test]
    fn stderr_is_deduplicated_and_unprefixed() {
        let raw = "E1127 11:38:42.029780   37343 memcache.go:265] \"Unhandled Error\" err=\"couldn't get current server API group list: Get \\\"https://127.0.0.1:1/api\\\": refused\"\n\
E1127 11:38:42.031361   37343 memcache.go:265] \"Unhandled Error\" err=\"couldn't get current server API group list: Get \\\"https://127.0.0.1:1/api\\\": refused\"\n\
The connection to the server 127.0.0.1:1 was refused\n";
        let tidy = tidy_stderr(raw);
        assert_eq!(tidy.lines().count(), 2, "{tidy}");
        assert!(
            tidy.starts_with("couldn't get current server API group list"),
            "{tidy}"
        );
        assert!(tidy.ends_with("was refused"));
        assert_eq!(
            tidy_stderr("error: no such thing\n"),
            "error: no such thing"
        );
    }

    #[test]
    fn target_validation() {
        assert!(Target::new("", None).is_err());
        assert!(Target::new("  ", None).is_err());
        assert!(Target::new("kind-dev", Some("Bad_NS".into())).is_err());
        assert!(Target::new("kind-dev", Some("-flag".into())).is_err());
        assert!(Target::new("kind-dev", Some("--all".into())).is_err());
        let t = Target::new("arn:aws:eks:eu-west-1:1:cluster/x", Some("my-ns".into())).unwrap();
        assert_eq!(t.context(), "arn:aws:eks:eu-west-1:1:cluster/x");
        assert_eq!(t.namespace(), Some("my-ns"));
    }

    #[test]
    fn listing_always_pins_the_context() {
        let fake = Fake::replying(r#"{"items":[]}"#);
        let k = Kubectl::with_runner(&fake);
        let t = Target::new("kind-dev", Some("web".into())).unwrap();
        k.pods(&t).unwrap();
        let args = last_args(&fake);
        assert_eq!(args[0], "--context=kind-dev");
        assert!(args.contains(&"--namespace=web".to_owned()));
        assert!(args.windows(2).any(|w| w == ["get", "pods"]));

        let all = Target::new("kind-dev", None).unwrap();
        k.services(&all).unwrap();
        assert!(last_args(&fake).contains(&"--all-namespaces".to_owned()));

        k.nodes("kind-dev").unwrap();
        let args = last_args(&fake);
        assert!(
            !args
                .iter()
                .any(|a| a.starts_with("--namespace") || a == "--all-namespaces")
        );
        assert!(k.namespaces("").is_err());
    }

    #[test]
    fn apply_requires_namespace_and_manifest() {
        let fake = Fake::replying("pod/web created\n");
        let k = Kubectl::with_runner(&fake);
        let no_ns = Target::new("kind-dev", None).unwrap();
        assert!(k.apply(&no_ns, "kind: Pod", false).is_err());
        let t = Target::new("kind-dev", Some("web".into())).unwrap();
        assert!(k.apply(&t, "  \n", false).is_err());
        assert!(
            fake.calls.lock().unwrap().is_empty(),
            "nothing may reach kubectl"
        );

        let out = k.apply(&t, "kind: Pod\n", false).unwrap();
        assert_eq!(out, "pod/web created\n");
        {
            let calls = fake.calls.lock().unwrap();
            assert_eq!(calls[0].1.as_deref(), Some("kind: Pod\n"));
            assert_eq!(calls[0].0[0], "--context=kind-dev");
            assert_eq!(calls[0].0[1], "--namespace=web");
            assert!(!calls[0].0.iter().any(|a| a.starts_with("--dry-run")));
        }
        k.apply(&t, "kind: Pod\n", true).unwrap();
        assert!(last_args(&fake).contains(&"--dry-run=server".to_owned()));
    }

    #[test]
    fn use_context_is_explicit() {
        let fake = Fake::default();
        let k = Kubectl::with_runner(&fake);
        k.use_context("prod").unwrap();
        assert_eq!(last_args(&fake), ["config", "use-context", "prod"]);
        assert!(k.use_context("").is_err());
    }

    #[test]
    fn parsed_results_flow_through() {
        let fake = Fake::replying(
            r#"{"items":[{"metadata":{"name":"default"},"status":{"phase":"Active"}}]}"#,
        );
        let ns = Kubectl::with_runner(&fake).namespaces("kind-dev").unwrap();
        assert_eq!(ns.len(), 1);
        assert_eq!(ns[0].name, "default");
    }
}
