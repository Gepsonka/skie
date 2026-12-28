//! Running `kubectl` against an explicitly chosen cluster.
//!
//! Safety rule: nothing here ever falls back to kubectl's own "current context". Every
//! cluster-facing call takes a [`Target`] (or an explicit context name) and passes it as
//! `--context=…`, and [`Kubectl::apply`] additionally refuses to run without a namespace.

use std::{
    env,
    io::Write as _,
    path::PathBuf,
    process::{Command, Stdio},
};

use crate::{
    Error, Result,
    kubeconfig::KubeContext,
    objects::{self, Object},
    resources::{self, Deployment, Namespace, Node, Pod, ResourceKind, Service},
};

pub const REQUEST_TIMEOUT: &str = "--request-timeout=20s";
/// A typo (an extra zero) shouldn't be able to ask a cluster for a thousand pods.
const MAX_REPLICAS: u32 = 1000;

/// Where a command runs: one context, optionally narrowed to one namespace
/// (`None` = all namespaces, for list calls only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    context: String,
    namespace: Option<String>,
}

impl Target {
    /// # Errors
    ///
    /// [`Error::Invalid`] if `context` is blank or contains a newline/NUL, or if `namespace` is
    /// not a valid DNS-1123 label.
    pub fn new(context: impl Into<String>, namespace: Option<String>) -> Result<Self> {
        let context = context.into();
        check_context(&context)?;
        if let Some(ns) = &namespace {
            check_namespace(ns)?;
        }
        Ok(Self { context, namespace })
    }

    #[must_use]
    pub fn context(&self) -> &str {
        &self.context
    }

    #[must_use]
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

fn check_not_a_flag(name: &str) -> Result<()> {
    if name.starts_with('-') {
        return Err(Error::Invalid(format!(
            "kubectl does not take “{name}” for a name"
        )));
    }
    Ok(())
}

/// The trimmed new name and default namespace for the context `old`.
fn check_context_edit<'a>(
    old: &str,
    name: &'a str,
    namespace: &'a str,
) -> Result<(&'a str, &'a str)> {
    let (name, namespace) = (name.trim(), namespace.trim());
    if name.is_empty() || name.contains(char::is_control) {
        return Err(Error::Invalid("the context needs a name".into()));
    }
    check_not_a_flag(old)?;
    check_not_a_flag(name)?;
    if !namespace.is_empty() {
        check_namespace(namespace)?;
    }
    Ok((name, namespace))
}

/// Namespaces are DNS-1123 labels.
pub(crate) fn check_namespace(ns: &str) -> Result<()> {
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

/// Object names are DNS subdomains; refusing anything else also keeps a name from ever being read
/// as a flag.
pub(crate) fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 253
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !name.starts_with(['-', '.']);
    if ok {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "“{name}” is not a valid object name"
        )))
    }
}

/// Executes `kubectl <args>` (optionally feeding `stdin`) and returns stdout.
pub trait Runner: Send + Sync {
    /// # Errors
    ///
    /// Fails if kubectl cannot be found or started, or exits with a non-zero status
    /// ([`Error::Command`], carrying its tidied stderr).
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<String>;
}

/// Runs the real `kubectl` binary.
#[derive(Debug, Clone, Default)]
pub struct SystemRunner;

/// Which of a pod's logs to read. By default those of all its containers since they started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogSource {
    /// Only this container.
    pub container: Option<String>,
    /// What was logged before the last restart, i.e. why a crashing container crashed.
    pub previous: bool,
}

/// The arguments that open a shell in a pod: in `container`, or in the one that kubectl picks by
/// default. They need a terminal, so this is not for a [`Runner`].
///
/// # Errors
///
/// [`Error::Invalid`] if `pod` or `container` is not a valid name, or `target` has no namespace.
pub fn shell_args(target: &Target, pod: &str, container: Option<&str>) -> Result<Vec<String>> {
    const SHELL: &str = "command -v bash >/dev/null 2>&1 && exec bash || exec sh";
    let mut args = Kubectl::<SystemRunner>::scoped(target, ResourceKind::Pod, pod)?;
    args.extend(["exec", "-i", "-t", pod].map(str::to_owned));
    if let Some(container) = container {
        check_name(container)?;
        args.push(format!("--container={container}"));
    }
    args.extend(["--", "sh", "-c", SHELL].map(str::to_owned));
    Ok(args)
}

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
    let exe = if cfg!(windows) {
        "kubectl.exe"
    } else {
        "kubectl"
    };
    from_path
        .into_iter()
        .chain(extras)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

impl Runner for SystemRunner {
    fn run(&self, args: &[String], stdin: Option<&str>) -> Result<String> {
        let bin = find_kubectl().ok_or(Error::KubectlNotFound)?;
        let mut cmd = Command::new(bin);
        skie_podman::process::no_console(&mut cmd);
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
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn is_installed() -> bool {
        find_kubectl().is_some()
    }
}

impl<R: Runner> Kubectl<R> {
    pub const fn with_runner(runner: R) -> Self {
        Self { runner }
    }

    fn get(&self, target: &Target, resource: &str, namespaced: bool) -> Result<String> {
        // `--context`, `--namespace` and `--request-timeout` are kubectl-global and may lead, but
        // `--all-namespaces` belongs to `get`: before the verb kubectl mistakes the command for
        // a plugin and refuses ("flags cannot be placed before plugin name").
        let mut args = vec![format!("--context={}", target.context)];
        if namespaced && let Some(ns) = &target.namespace {
            args.push(format!("--namespace={ns}"));
        }
        args.extend(["get".into(), resource.into(), "-o".into(), "json".into()]);
        if namespaced && target.namespace.is_none() {
            args.push("--all-namespaces".into());
        }
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, None)
    }

    /// Cluster-scoped listing: only the context matters.
    fn get_cluster(&self, context: &str, resource: &str) -> Result<String> {
        let t = Target::new(context, None)?;
        self.get(&t, resource, false)
    }

    /// The cluster's namespaces.
    ///
    /// # Errors
    ///
    /// Fails if the context name is invalid, kubectl fails (not found, cannot start, non-zero
    /// exit), or its JSON output cannot be parsed.
    pub fn namespaces(&self, context: &str) -> Result<Vec<Namespace>> {
        resources::parse_namespaces(&self.get_cluster(context, "namespaces")?)
    }

    /// The cluster's nodes.
    ///
    /// # Errors
    ///
    /// Fails if the context name is invalid, kubectl fails (not found, cannot start, non-zero
    /// exit), or its JSON output cannot be parsed.
    pub fn nodes(&self, context: &str) -> Result<Vec<Node>> {
        resources::parse_nodes(&self.get_cluster(context, "nodes")?)
    }

    /// The pods in the target's namespace, or in all namespaces if it has none.
    ///
    /// # Errors
    ///
    /// Fails if kubectl fails (not found, cannot start, non-zero exit) or its JSON output cannot
    /// be parsed.
    pub fn pods(&self, target: &Target) -> Result<Vec<Pod>> {
        resources::parse_pods(&self.get(target, "pods", true)?)
    }

    /// The deployments in the target's namespace, or in all namespaces if it has none.
    ///
    /// # Errors
    ///
    /// Fails if kubectl fails (not found, cannot start, non-zero exit) or its JSON output cannot
    /// be parsed.
    pub fn deployments(&self, target: &Target) -> Result<Vec<Deployment>> {
        resources::parse_deployments(&self.get(target, "deployments", true)?)
    }

    /// The services in the target's namespace, or in all namespaces if it has none.
    ///
    /// # Errors
    ///
    /// Fails if kubectl fails (not found, cannot start, non-zero exit) or its JSON output cannot
    /// be parsed.
    pub fn services(&self, target: &Target) -> Result<Vec<Service>> {
        resources::parse_services(&self.get(target, "services", true)?)
    }

    /// The objects of a kind that is no more than a few facts (see [`objects`]), in the target's
    /// namespace, or in all namespaces if it has none.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for kinds with a listing of their own; otherwise fails if kubectl fails
    /// (not found, cannot start, non-zero exit) or its JSON output cannot be parsed.
    pub fn objects(&self, target: &Target, kind: ResourceKind) -> Result<Vec<Object>> {
        if kind.columns().is_empty() {
            return objects::parse(kind, "{}");
        }
        objects::parse(kind, &self.get(target, kind.kubectl(), true)?)
    }

    /// `kubectl apply -f -` of `yaml` into the target's namespace. A namespace is mandatory, and
    /// `dry_run` asks the API server to validate without persisting anything.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the target has no namespace or `yaml` is blank; otherwise fails if
    /// kubectl fails (not found, cannot start, or the apply is rejected).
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

    pub(crate) const fn runner(&self) -> &R {
        &self.runner
    }

    /// `--context`, plus `--namespace` for kinds that live in one. A namespaced kind without a
    /// namespace is an error rather than an implicit `default`.
    pub(crate) fn scoped(target: &Target, kind: ResourceKind, name: &str) -> Result<Vec<String>> {
        check_name(name)?;
        let mut args = vec![format!("--context={}", target.context)];
        if kind.namespaced() {
            let ns = target.namespace.as_deref().ok_or_else(|| {
                Error::Invalid(format!(
                    "a namespace is needed for {} “{name}”",
                    kind.label()
                ))
            })?;
            args.push(format!("--namespace={ns}"));
        }
        Ok(args)
    }

    /// The object as YAML (`kubectl get <kind> <name> -o yaml`), without a secret's values.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `name` is not a valid object name or a namespaced kind has no
    /// namespace in `target`; otherwise fails if kubectl fails (not found, cannot start,
    /// non-zero exit, e.g. the object does not exist).
    pub fn yaml(&self, target: &Target, kind: ResourceKind, name: &str) -> Result<String> {
        let yaml = self.full_yaml(target, kind, name)?;
        if kind == ResourceKind::Secret {
            return objects::hide_values(&yaml);
        }
        Ok(yaml)
    }

    /// Like [`Kubectl::yaml`], with a secret's values (base64, as Kubernetes keeps them).
    ///
    /// # Errors
    ///
    /// The same as [`Kubectl::yaml`].
    pub fn full_yaml(&self, target: &Target, kind: ResourceKind, name: &str) -> Result<String> {
        let mut args = Self::scoped(target, kind, name)?;
        args.extend([
            "get".into(),
            kind.kubectl().into(),
            name.into(),
            "-o".into(),
            "yaml".into(),
        ]);
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, None)
    }

    /// `kubectl describe`, including recent events.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `name` is not a valid object name or a namespaced kind has no
    /// namespace in `target`; otherwise fails if kubectl fails (not found, cannot start,
    /// non-zero exit, e.g. the object does not exist).
    pub fn describe(&self, target: &Target, kind: ResourceKind, name: &str) -> Result<String> {
        let mut args = Self::scoped(target, kind, name)?;
        args.extend(["describe".into(), kind.kubectl().into(), name.into()]);
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, None)
    }

    /// The last `tail` log lines of a pod, or of one of a job's pods, from the containers in
    /// `source` (with prefixes when it is all of them).
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `kind` has no logs, `name` or the container is not valid or `target` has no namespace;
    /// otherwise fails if kubectl fails (not found, cannot start, non-zero exit).
    pub fn logs(
        &self,
        target: &Target,
        kind: ResourceKind,
        name: &str,
        tail: u32,
        source: &LogSource,
    ) -> Result<String> {
        let object = match kind {
            ResourceKind::Pod => name.to_owned(),
            ResourceKind::Job => format!("{}/{name}", kind.kubectl()),
            _ => return Err(Error::Invalid(format!("a {} has no logs", kind.label()))),
        };
        let mut args = Self::scoped(target, kind, name)?;
        args.extend([
            "logs".into(),
            object,
            format!("--tail={}", tail.clamp(1, 10_000)),
            "--timestamps=true".into(),
        ]);
        if let Some(container) = &source.container {
            check_name(container)?;
            args.push(format!("--container={container}"));
        } else {
            args.extend(["--all-containers=true".into(), "--prefix=true".into()]);
        }
        if source.previous {
            args.push("--previous=true".into());
            if source.container.is_none() {
                // The others may never have restarted, which is no reason to show nothing.
                args.push("--ignore-errors=true".into());
            }
        }
        args.push(REQUEST_TIMEOUT.into());
        if !source.previous {
            return self.runner.run(&args, None);
        }
        // kubectl calls it an error if a container has not restarted yet.
        let never = |text: &str| text.contains("previous terminated container");
        let found = match self.runner.run(&args, None) {
            Err(error) if never(&error.to_string()) => format!("error: {error}"),
            other => other?,
        };
        let older: Vec<_> = found
            .lines()
            .filter(|line| !(line.starts_with("error: ") && never(line)))
            .collect();
        if older.is_empty() && never(&found) {
            let who = source.container.as_deref().unwrap_or(name);
            return Err(Error::Invalid(format!(
                "{who} has not restarted, so there are no older logs"
            )));
        }
        Ok(older.join("\n"))
    }

    /// Deletes one object. Cluster-scoped kinds need no namespace; everything else does.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] for nodes (never deleted), an invalid name, or a namespaced kind
    /// without a namespace; otherwise fails if kubectl fails (not found, cannot start, non-zero
    /// exit).
    pub fn delete(&self, target: &Target, kind: ResourceKind, name: &str) -> Result<String> {
        if kind == ResourceKind::Node {
            return Err(Error::Invalid("Skie does not delete nodes".into()));
        }
        let mut args = Self::scoped(target, kind, name)?;
        args.extend(["delete".into(), kind.kubectl().into(), name.into()]);
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, None)
    }

    /// Sets a deployment's replica count.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if `replicas` exceeds the safety cap, the name is invalid, or `target`
    /// has no namespace; otherwise fails if kubectl fails (not found, cannot start, non-zero
    /// exit).
    pub fn scale(&self, target: &Target, deployment: &str, replicas: u32) -> Result<String> {
        if replicas > MAX_REPLICAS {
            return Err(Error::Invalid(format!(
                "refusing to scale to more than {MAX_REPLICAS} replicas"
            )));
        }
        let mut args = Self::scoped(target, ResourceKind::Deployment, deployment)?;
        args.extend([
            "scale".into(),
            format!("deployment/{deployment}"),
            format!("--replicas={replicas}"),
        ]);
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, None)
    }

    /// `kubectl rollout restart`: recreates a deployment's pods one by one.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the name is invalid or `target` has no namespace; otherwise fails
    /// if kubectl fails (not found, cannot start, non-zero exit).
    pub fn restart(&self, target: &Target, deployment: &str) -> Result<String> {
        let mut args = Self::scoped(target, ResourceKind::Deployment, deployment)?;
        args.extend([
            "rollout".into(),
            "restart".into(),
            format!("deployment/{deployment}"),
        ]);
        args.push(REQUEST_TIMEOUT.into());
        self.runner.run(&args, None)
    }

    /// Creates namespace `name` in `context`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the context or namespace name is invalid; otherwise fails if
    /// kubectl fails (not found, cannot start, non-zero exit, e.g. it already exists).
    pub fn create_namespace(&self, context: &str, name: &str) -> Result<String> {
        check_context(context)?;
        check_namespace(name)?;
        let args = [
            format!("--context={context}"),
            "create".into(),
            "namespace".into(),
            name.into(),
            REQUEST_TIMEOUT.into(),
        ];
        self.runner.run(&args, None)
    }

    /// Deletes namespace `name` (and everything in it) from `context`.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the context or namespace name is invalid; otherwise fails if
    /// kubectl fails (not found, cannot start, non-zero exit, e.g. it does not exist).
    pub fn delete_namespace(&self, context: &str, name: &str) -> Result<String> {
        check_context(context)?;
        check_namespace(name)?;
        let args = [
            format!("--context={context}"),
            "delete".into(),
            "namespace".into(),
            name.into(),
            REQUEST_TIMEOUT.into(),
        ];
        self.runner.run(&args, None)
    }

    /// Makes `context` kubectl's default (`kubectl config use-context`), i.e. rewrites the
    /// kubeconfig's `current-context`. Only ever called from an explicit user action.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the context name is invalid; otherwise fails if kubectl fails (not
    /// found, cannot start, non-zero exit, e.g. the context does not exist).
    pub fn use_context(&self, context: &str) -> Result<()> {
        check_context(context)?;
        let args = ["config".to_owned(), "use-context".into(), context.into()];
        self.runner.run(&args, None).map(|_| ())
    }

    /// Gives `context` another name and default namespace (none if empty) in the kubeconfig. If it
    /// is kubectl's default, it stays that.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if a name is invalid, or for a new name of the context that Skie's own
    /// cluster needs; otherwise fails if kubectl fails, e.g. because the name is taken.
    pub fn edit_context(&self, context: &KubeContext, name: &str, namespace: &str) -> Result<()> {
        let old = context.name.as_str();
        let (name, namespace) = check_context_edit(old, name, namespace)?;
        if name != old {
            if old == crate::cluster::CONTEXT {
                return Err(Error::Invalid(format!(
                    "Skie's own cluster needs the context “{old}”; duplicate it instead"
                )));
            }
            self.config(&["rename-context", old, name])?;
        }
        if namespace != context.namespace.as_deref().unwrap_or_default() {
            self.config(&["set-context", name, &format!("--namespace={namespace}")])?;
        }
        Ok(())
    }

    /// Adds a context called `name` for the same cluster and user as `context`, with `namespace`
    /// (none if empty) as its default.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if a name is invalid or taken; otherwise fails if kubectl fails.
    pub fn copy_context(&self, context: &KubeContext, name: &str, namespace: &str) -> Result<()> {
        let (name, namespace) = check_context_edit(&context.name, name, namespace)?;
        // `set-context` would change the one that is there.
        let taken = self.config(&["get-contexts", "--output=name"])?;
        if taken.lines().any(|line| line == name) {
            return Err(Error::Invalid(format!(
                "there already is a context called “{name}”"
            )));
        }
        let mut args = vec![
            "set-context".to_owned(),
            name.to_owned(),
            format!("--cluster={}", context.cluster),
            format!("--user={}", context.user),
        ];
        if !namespace.is_empty() {
            args.push(format!("--namespace={namespace}"));
        }
        self.config(&args).map(drop)
    }

    /// Removes `context` from the kubeconfig. The cluster and the user it names stay there, so
    /// nothing is lost that could not be written again.
    ///
    /// # Errors
    ///
    /// [`Error::Invalid`] if the name is invalid; otherwise fails if kubectl fails.
    pub fn delete_context(&self, context: &str) -> Result<()> {
        check_context(context)?;
        check_not_a_flag(context)?;
        self.config(&["delete-context", context]).map(drop)
    }

    fn config<S: AsRef<str>>(&self, args: &[S]) -> Result<String> {
        let args: Vec<String> = std::iter::once("config")
            .chain(args.iter().map(AsRef::as_ref))
            .map(str::to_owned)
            .collect();
        self.runner.run(&args, None)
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
        let args = last_args(&fake);
        assert!(args.contains(&"--all-namespaces".to_owned()));
        // Non-global flags must come after the verb, or kubectl treats it as a plugin.
        let verb = args.iter().position(|a| a == "get").unwrap();
        let flag = args.iter().position(|a| a == "--all-namespaces").unwrap();
        assert!(verb < flag, "{args:?}");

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
        let (args, stdin) = fake.calls.lock().unwrap()[0].clone();
        assert_eq!(stdin.as_deref(), Some("kind: Pod\n"));
        assert_eq!(args[0], "--context=kind-dev");
        assert_eq!(args[1], "--namespace=web");
        assert!(!args.iter().any(|a| a.starts_with("--dry-run")));
        k.apply(&t, "kind: Pod\n", true).unwrap();
        assert!(last_args(&fake).contains(&"--dry-run=server".to_owned()));
    }

    fn t(ns: Option<&str>) -> Target {
        Target::new("kind-dev", ns.map(str::to_owned)).unwrap()
    }

    #[test]
    fn inspecting_pins_context_and_namespace() {
        let fake = Fake::replying("apiVersion: v1\n");
        let k = Kubectl::with_runner(&fake);
        k.yaml(&t(Some("web")), ResourceKind::Pod, "api-0").unwrap();
        assert_eq!(
            last_args(&fake)[..5],
            [
                "--context=kind-dev",
                "--namespace=web",
                "get",
                "pod",
                "api-0"
            ]
        );
        assert!(last_args(&fake).windows(2).any(|w| w == ["-o", "yaml"]));
        k.describe(&t(Some("web")), ResourceKind::Service, "svc")
            .unwrap();
        assert_eq!(last_args(&fake)[2..5], ["describe", "service", "svc"]);

        // Cluster-scoped kinds take no namespace; namespaced ones refuse to guess.
        k.yaml(&t(None), ResourceKind::Node, "node-1").unwrap();
        assert!(
            !last_args(&fake)
                .iter()
                .any(|a| a.starts_with("--namespace"))
        );
        assert!(k.yaml(&t(None), ResourceKind::Pod, "api-0").is_err());
    }

    #[test]
    fn a_shell_opens_in_the_pods_own_context_and_namespace() {
        let args = shell_args(&t(Some("web")), "api-0", None).unwrap();
        assert!(args[0].starts_with("--context=") && args[1] == "--namespace=web");
        assert_eq!(args[2..8], ["exec", "-i", "-t", "api-0", "--", "sh"]);
        let args = shell_args(&t(Some("web")), "api-0", Some("log")).unwrap();
        assert_eq!(args[5..8], ["api-0", "--container=log", "--"]);
        assert!(shell_args(&t(None), "api-0", None).is_err(), "no guessing");
        assert!(shell_args(&t(Some("web")), "--help", None).is_err());
        assert!(shell_args(&t(Some("web")), "api-0", Some("a b")).is_err());
    }

    #[test]
    fn logs_can_be_of_one_container_and_from_before_a_restart() {
        let fake = Fake::replying("line\n");
        let k = Kubectl::with_runner(&fake);
        let web = t(Some("web"));
        let read = |container: Option<&str>, previous| {
            let source = LogSource {
                container: container.map(str::to_owned),
                previous,
            };
            k.logs(&web, ResourceKind::Pod, "api-0", 10, &source)
                .map(|_| last_args(&fake)[5..].join(" "))
        };
        assert!(
            read(Some("app"), false)
                .unwrap()
                .contains("--container=app --request")
        );
        assert!(
            read(Some("app"), true)
                .unwrap()
                .contains("--container=app --previous=true --request")
        );
        assert!(
            read(None, true)
                .unwrap()
                .contains("--previous=true --ignore-errors=true"),
            "one that never restarted does not hide the others"
        );
        assert!(read(Some("a b"), false).is_err());
    }

    #[test]
    fn no_logs_from_before_a_restart_is_said_in_plain_words() {
        const NEVER: &str = "previous terminated container \"side\" in pod \"web\" not found";
        let older = |reply: Result<String>| {
            struct Answer(Mutex<Option<Result<String>>>);
            impl Runner for Answer {
                fn run(&self, _: &[String], _: Option<&str>) -> Result<String> {
                    self.0.lock().unwrap().take().unwrap()
                }
            }
            let source = LogSource {
                container: None,
                previous: true,
            };
            Kubectl::with_runner(Answer(Mutex::new(Some(reply))))
                .logs(&t(Some("web")), ResourceKind::Pod, "web", 10, &source)
                .map_err(|e| e.to_string())
        };
        assert_eq!(
            older(Ok(format!("[app] it broke\nerror: {NEVER}\n"))).unwrap(),
            "[app] it broke"
        );
        assert_eq!(older(Ok(String::new())).unwrap(), "", "it logged nothing");
        let nothing = [
            Ok(format!("error: {NEVER}\n")),
            Err(Error::Invalid(NEVER.into())),
        ];
        for reply in nothing {
            let said = older(reply).unwrap_err();
            assert!(said.contains("web has not restarted"), "{said}");
        }
        let said = older(Err(Error::Invalid("refused".into()))).unwrap_err();
        assert!(said.contains("refused"), "{said}");
    }

    #[test]
    fn logs_are_bounded_and_cover_all_containers() {
        let fake = Fake::replying("line\n");
        let k = Kubectl::with_runner(&fake);
        k.logs(
            &t(Some("web")),
            ResourceKind::Pod,
            "api-0",
            500,
            &LogSource::default(),
        )
        .unwrap();
        let args = last_args(&fake);
        assert!(args.contains(&"--tail=500".to_owned()));
        assert!(args.contains(&"--all-containers=true".to_owned()));
        k.logs(
            &t(Some("web")),
            ResourceKind::Pod,
            "api-0",
            10_000_000,
            &LogSource::default(),
        )
        .unwrap();
        assert!(last_args(&fake).contains(&"--tail=10000".to_owned()));
        assert!(
            k.logs(
                &t(None),
                ResourceKind::Pod,
                "api-0",
                10,
                &LogSource::default()
            )
            .is_err()
        );
    }

    #[test]
    fn a_jobs_logs_come_from_its_pods_and_a_secret_has_none() {
        let fake = Fake::replying("line\n");
        let k = Kubectl::with_runner(&fake);
        k.logs(
            &t(Some("web")),
            ResourceKind::Job,
            "migrate",
            10,
            &LogSource::default(),
        )
        .unwrap();
        assert!(last_args(&fake).contains(&"job.batch/migrate".to_owned()));
        let calls = fake.calls.lock().unwrap().len();
        assert!(
            k.logs(
                &t(Some("web")),
                ResourceKind::Secret,
                "db",
                10,
                &LogSource::default()
            )
            .is_err()
        );
        assert_eq!(fake.calls.lock().unwrap().len(), calls, "kubectl was asked");
    }

    #[test]
    fn small_kinds_are_listed_and_a_secrets_values_only_shown_on_request() {
        let fake = Fake::replying(r#"{"items":[{"metadata":{"name":"kube-root-ca.crt"}}]}"#);
        let k = Kubectl::with_runner(&fake);
        let maps = k.objects(&t(None), ResourceKind::ConfigMap).unwrap();
        assert_eq!(maps[0].name, "kube-root-ca.crt");
        let args = last_args(&fake);
        assert_eq!(args[1..3], ["get", "configmap"]);
        assert!(args.contains(&"--all-namespaces".to_owned()));
        k.yaml(&t(Some("web")), ResourceKind::ConfigMap, "kube-root-ca.crt")
            .unwrap();
        assert!(k.objects(&t(None), ResourceKind::Pod).is_err());

        let fake = Fake::replying("data:\n  password: aHVudGVyMg==\n");
        let k = Kubectl::with_runner(&fake);
        let web = t(Some("web"));
        let shown = k.yaml(&web, ResourceKind::Secret, "db").unwrap();
        assert!(shown.contains("password: (hidden)"), "{shown}");
        let full = k.full_yaml(&web, ResourceKind::Secret, "db").unwrap();
        assert!(full.contains("aHVudGVyMg=="));
    }

    #[test]
    fn names_that_look_like_flags_never_reach_kubectl() {
        let fake = Fake::default();
        let k = Kubectl::with_runner(&fake);
        for bad in ["--all", "-n", "Pod", "a b", "x;y", "", ".hidden"] {
            assert!(
                k.yaml(&t(Some("web")), ResourceKind::Pod, bad).is_err(),
                "{bad}"
            );
            assert!(
                k.delete(&t(Some("web")), ResourceKind::Pod, bad).is_err(),
                "{bad}"
            );
            assert!(k.scale(&t(Some("web")), bad, 1).is_err(), "{bad}");
            assert!(k.restart(&t(Some("web")), bad).is_err(), "{bad}");
        }
        assert!(k.create_namespace("kind-dev", "--all").is_err());
        assert!(k.delete_namespace("kind-dev", "Bad_NS").is_err());
        assert!(fake.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn delete_scale_restart_build_the_expected_commands() {
        let fake = Fake::replying("ok");
        let k = Kubectl::with_runner(&fake);
        let web = t(Some("web"));
        k.delete(&web, ResourceKind::Deployment, "api").unwrap();
        assert_eq!(
            last_args(&fake)[..5],
            [
                "--context=kind-dev",
                "--namespace=web",
                "delete",
                "deployment",
                "api"
            ]
        );
        k.scale(&web, "api", 3).unwrap();
        assert_eq!(
            last_args(&fake)[2..],
            ["scale", "deployment/api", "--replicas=3", REQUEST_TIMEOUT]
        );
        k.scale(&web, "api", 0).unwrap();
        assert!(last_args(&fake).contains(&"--replicas=0".to_owned()));
        assert!(k.scale(&web, "api", 1001).is_err());
        k.restart(&web, "api").unwrap();
        assert_eq!(
            last_args(&fake)[2..5],
            ["rollout", "restart", "deployment/api"]
        );
        // Nodes are never deleted from here.
        assert!(k.delete(&t(None), ResourceKind::Node, "node-1").is_err());
    }

    #[test]
    fn namespaces_are_created_and_deleted_by_context() {
        let fake = Fake::replying("ok");
        let k = Kubectl::with_runner(&fake);
        k.create_namespace("kind-dev", "staging").unwrap();
        assert_eq!(
            last_args(&fake)[..4],
            ["--context=kind-dev", "create", "namespace", "staging"]
        );
        k.delete_namespace("kind-dev", "staging").unwrap();
        assert_eq!(last_args(&fake)[1..3], ["delete", "namespace"]);
        assert!(k.create_namespace("", "staging").is_err());
    }

    #[test]
    fn use_context_is_explicit() {
        let fake = Fake::default();
        let k = Kubectl::with_runner(&fake);
        k.use_context("prod").unwrap();
        assert_eq!(last_args(&fake), ["config", "use-context", "prod"]);
        assert!(k.use_context("").is_err());
    }

    fn context(name: &str, namespace: Option<&str>) -> KubeContext {
        KubeContext {
            name: name.into(),
            cluster: "c1".into(),
            user: "u1".into(),
            namespace: namespace.map(str::to_owned),
            server: None,
        }
    }

    fn all_args(fake: &Fake) -> Vec<String> {
        let calls = fake.calls.lock().unwrap();
        calls.iter().map(|(args, _)| args.join(" ")).collect()
    }

    #[test]
    fn a_context_is_renamed_and_moved_only_as_far_as_needed() {
        let dev = context("dev", Some("web"));
        for (name, namespace, calls) in [
            ("dev", "web", vec![]),
            (" test ", "web", vec!["config rename-context dev test"]),
            ("dev", "", vec!["config set-context dev --namespace="]),
            (
                "test",
                "api",
                vec![
                    "config rename-context dev test",
                    "config set-context test --namespace=api",
                ],
            ),
        ] {
            let fake = Fake::default();
            Kubectl::with_runner(&fake)
                .edit_context(&dev, name, namespace)
                .unwrap();
            assert_eq!(all_args(&fake), calls);
        }
        let fake = Fake::default();
        let k = Kubectl::with_runner(&fake);
        for (name, namespace) in [(" ", ""), ("--help", ""), ("a\nb", ""), ("x", "No Good")] {
            assert!(k.edit_context(&dev, name, namespace).is_err());
            assert!(k.copy_context(&dev, name, namespace).is_err());
        }
        let own = context(crate::cluster::CONTEXT, None);
        assert!(k.edit_context(&own, "mine", "").is_err(), "Skie needs it");
        assert!(all_args(&fake).is_empty(), "nothing was changed");
        k.edit_context(&own, &own.name, "web").unwrap();
    }

    #[test]
    fn a_context_is_copied_under_a_free_name_and_deleted_alone() {
        let fake = Fake::replying("dev\nprod\n");
        let k = Kubectl::with_runner(&fake);
        let dev = context("dev", Some("web"));
        assert!(k.copy_context(&dev, "prod", "").is_err(), "it is taken");
        assert_eq!(all_args(&fake), ["config get-contexts --output=name"]);
        k.copy_context(&dev, "dev-api", "api").unwrap();
        assert_eq!(
            all_args(&fake).last().unwrap(),
            "config set-context dev-api --cluster=c1 --user=u1 --namespace=api"
        );
        k.delete_context("dev").unwrap();
        assert_eq!(all_args(&fake).last().unwrap(), "config delete-context dev");
        assert!(k.delete_context("--all").is_err());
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
