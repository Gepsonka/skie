//! The Kubernetes side of the engine bridge: a thread that runs `kubectl`.
//!
//! `kubectl` can take seconds (or time out), so it never shares a thread with the Podman worker.
//! Nothing here talks to a cluster until a [`KubeCommand`] asks it to, and every command names
//! its context explicitly, so kubectl's implicit "current context" is never used.

use std::env;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use skie_kube::edit::editable;
use skie_kube::kubeconfig::{Kubeconfig, config_paths};
use skie_kube::kubectl::find_kubectl;
use skie_kube::objects::Object;
use skie_kube::portforward::{Forward, Forwards};
use skie_kube::resources::{Deployment, Namespace, Node, Pod, Service};
use skie_kube::{KubeContext, Kubectl, LogSource, ResourceKind, Runner, Target, portforward};

use crate::engine::{Msg, Reporter};

/// Log lines fetched for a pod or a job.
const LOG_TAIL: u32 = 500;
/// How often to notice that forwarding a port has stopped by itself.
const FORWARD_CHECK: Duration = Duration::from_secs(2);
/// Identifies the output of [`KubeCommand::Apply`].
pub const APPLY_KEY: &str = "apply";

/// One list request: which cluster, which namespace (`None` is all of them), which kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubeQuery {
    /// The kubeconfig context to talk to.
    pub context: String,
    /// The namespace to list, or every namespace.
    pub namespace: Option<String>,
    /// What to list.
    pub kind: ResourceKind,
}

/// One object a command acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KubeObject {
    /// What kind it is.
    pub kind: ResourceKind,
    /// The namespace it lives in (`None` for nodes and namespaces).
    pub namespace: Option<String>,
    /// Its name.
    pub name: String,
}

/// Which text to fetch for an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextView {
    /// `kubectl get -o yaml`.
    Yaml,
    /// `kubectl describe`, with events.
    Describe,
    /// A pod's or job's recent logs.
    Logs(LogSource),
    /// A secret's YAML with its values.
    Values,
}

/// A request to the Kubernetes thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KubeCommand {
    /// Read the kubeconfig (a disk read; no cluster is contacted).
    LoadConfig,
    /// List a context's namespaces, which also proves the cluster answers.
    Connect {
        /// The context to talk to.
        context: String,
    },
    /// List objects.
    List(KubeQuery),
    /// Fetch text about one object; answered with a [`Msg::Inspect`] for `key`.
    Text {
        /// The context to talk to.
        context: String,
        /// The object.
        object: KubeObject,
        /// Which text.
        view: TextView,
        /// Identifies the answer; the viewer waiting for it uses the same key.
        key: String,
    },
    /// Delete an object, then re-list `refresh`.
    Delete {
        /// The list to refresh afterwards.
        refresh: KubeQuery,
        /// What to delete.
        object: KubeObject,
    },
    /// Scale a deployment, then re-list `refresh`.
    Scale {
        /// The list to refresh afterwards.
        refresh: KubeQuery,
        /// The deployment.
        object: KubeObject,
        /// The new replica count.
        replicas: u32,
    },
    /// Rolling-restart a deployment, then re-list `refresh`.
    Restart {
        /// The list to refresh afterwards.
        refresh: KubeQuery,
        /// The deployment.
        object: KubeObject,
    },
    /// Create a namespace, then list them again.
    CreateNamespace {
        /// The context to talk to.
        context: String,
        /// The new namespace.
        name: String,
    },
    /// Make a context the kubeconfig's current one, which every other tool then uses.
    UseContext {
        /// The context.
        context: String,
    },
    /// Change a context's name and default namespace, or add a changed copy.
    EditContext {
        /// The context as it is.
        context: Box<KubeContext>,
        /// Its new name, or the copy's.
        name: String,
        /// The default namespace; empty for none.
        namespace: String,
        /// Add a copy and leave the context as it is.
        copy: bool,
    },
    /// Remove a context, but not the cluster and user it names.
    DeleteContext {
        /// The context.
        context: String,
    },
    /// Read an object's YAML to edit it; answered with a [`Msg::KubeSource`].
    Source {
        /// The cluster, and the list to show again once it is saved.
        refresh: KubeQuery,
        /// The object.
        object: KubeObject,
    },
    /// Replace an object with its edited YAML. A refusal is answered with a [`Msg::KubeRefused`].
    Replace {
        /// The cluster, and the list to show again afterwards.
        refresh: KubeQuery,
        /// The object.
        object: KubeObject,
        /// Its new YAML.
        yaml: String,
    },
    /// Apply YAML, or only check it; the output is answered with a [`Msg::Inspect`] for
    /// [`APPLY_KEY`].
    Apply {
        /// The cluster and namespace, and the list to show again afterwards.
        target: KubeQuery,
        /// The YAML.
        yaml: String,
        /// Only check it.
        dry_run: bool,
    },
    /// Forward a port to this computer; answered with [`Msg::Forwards`].
    Forward {
        /// The context to talk to.
        context: String,
        /// A pod, service or deployment.
        object: KubeObject,
        /// Its port.
        remote: u16,
        /// The port on this computer, or one that fits.
        local: Option<u16>,
    },
    /// Stop forwarding; answered with [`Msg::Forwards`].
    StopForward {
        /// Which one.
        id: u64,
    },
    /// Stop the thread.
    Shutdown,
}

/// What a list request returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KubeItems {
    /// Pods.
    Pods(Vec<Pod>),
    /// Deployments.
    Deployments(Vec<Deployment>),
    /// Services.
    Services(Vec<Service>),
    /// Jobs, config maps, …: the kinds that share one shape.
    Objects(Vec<Object>),
    /// Nodes.
    Nodes(Vec<Node>),
    /// Namespaces.
    Namespaces(Vec<Namespace>),
}

impl KubeItems {
    /// How many objects there are.
    #[must_use]
    pub const fn len(&self) -> usize {
        match self {
            Self::Pods(items) => items.len(),
            Self::Deployments(items) => items.len(),
            Self::Services(items) => items.len(),
            Self::Objects(items) => items.len(),
            Self::Nodes(items) => items.len(),
            Self::Namespaces(items) => items.len(),
        }
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Start the Kubernetes thread; it reports through `send` and stops on [`KubeCommand::Shutdown`]
/// or when the returned sender is dropped.
///
/// The `kubectl port-forward` processes are kept in `forwards`, so that whoever ends the app can
/// stop them without waiting for this thread.
pub fn spawn(send: Arc<Reporter>, forwards: Arc<Mutex<Forwards>>) -> Sender<KubeCommand> {
    let (commands, inbox) = mpsc::channel();
    thread::spawn(move || run(&inbox, send.as_ref(), &Kubectl::new(), &forwards));
    commands
}

fn run<R: Runner>(
    inbox: &Receiver<KubeCommand>,
    send: &dyn Fn(Msg) -> bool,
    kubectl: &Kubectl<R>,
    forwards: &Mutex<Forwards>,
) {
    loop {
        let alive = match inbox.recv_timeout(FORWARD_CHECK) {
            Ok(KubeCommand::Shutdown) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(KubeCommand::Forward {
                context,
                object,
                remote,
                local,
            }) => {
                let outcome = forward(forwards, &context, &object, remote, local);
                send(Msg::Done(outcome)) && report_forwards(forwards, send)
            }
            Ok(KubeCommand::StopForward { id }) => {
                lock(forwards).stop(id);
                send(Msg::Done(Ok("Stopped forwarding".to_owned())))
                    && report_forwards(forwards, send)
            }
            Ok(command) => handle(kubectl, send, command),
            Err(RecvTimeoutError::Timeout) => {
                let gone = lock(forwards).reap();
                gone.is_empty()
                    || (send(Msg::Done(Err(format!(
                        "Forwarding stopped: {}",
                        gone.iter()
                            .map(Forward::label)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )))) && report_forwards(forwards, send))
            }
        };
        if !alive {
            return;
        }
    }
}

fn lock(forwards: &Mutex<Forwards>) -> MutexGuard<'_, Forwards> {
    forwards.lock().unwrap_or_else(PoisonError::into_inner)
}

fn report_forwards(forwards: &Mutex<Forwards>, send: &dyn Fn(Msg) -> bool) -> bool {
    let list = lock(forwards).list();
    send(Msg::Forwards(list))
}

fn forward(
    forwards: &Mutex<Forwards>,
    context: &str,
    object: &KubeObject,
    remote: u16,
    local: Option<u16>,
) -> Result<String, String> {
    let failed = |error: &dyn std::fmt::Display| {
        format!(
            "Could not forward port {remote} of {}: {error}",
            object.name
        )
    };
    let kubectl = find_kubectl().ok_or_else(|| failed(&"kubectl was not found"))?;
    let id = lock(forwards).next_id();
    let (started, child) = target(context, object)
        .and_then(|target| {
            portforward::spawn(
                &kubectl,
                id,
                &target,
                object.kind,
                &object.name,
                remote,
                local.unwrap_or_else(|| portforward::suggested_local(remote)),
            )
        })
        .map_err(|error| failed(&error))?;
    let done = format!("{} is at {}", started.label(), started.url());
    lock(forwards).add(started, child);
    Ok(done)
}

/// Run one command and report. `false` means the UI is gone.
fn handle<R: Runner>(
    kubectl: &Kubectl<R>,
    send: &dyn Fn(Msg) -> bool,
    command: KubeCommand,
) -> bool {
    match command {
        // These need the running forwards; `run` handles them.
        KubeCommand::Shutdown | KubeCommand::Forward { .. } | KubeCommand::StopForward { .. } => {
            false
        }
        KubeCommand::LoadConfig => {
            let paths = config_paths(env::var_os("KUBECONFIG").as_deref(), home_dir().as_deref());
            let (config, warnings) = Kubeconfig::load_files(&paths);
            send(Msg::KubeConfig {
                contexts: config.contexts,
                current: config.current_context,
                warnings,
                kubectl_installed: Kubectl::is_installed(),
            })
        }
        KubeCommand::Connect { context } => {
            let result = kubectl
                .namespaces(&context)
                .map_err(|error| error.to_string());
            send(Msg::KubeNamespaces { context, result })
        }
        KubeCommand::CreateNamespace { context, name } => {
            let notice = kubectl
                .create_namespace(&context, &name)
                .map(|_| format!("Created namespace {name}"))
                .map_err(|error| format!("Could not create namespace {name}: {error}"));
            let refresh = KubeQuery {
                context,
                namespace: None,
                kind: ResourceKind::Namespace,
            };
            send(Msg::Done(notice)) && list_and_report(kubectl, send, refresh)
        }
        KubeCommand::UseContext { context } => {
            let notice = kubectl
                .use_context(&context)
                .map(|()| format!("{context} is now the current context"))
                .map_err(|error| format!("Could not make {context} the current context: {error}"));
            send(Msg::Done(notice)) && handle(kubectl, send, KubeCommand::LoadConfig)
        }
        KubeCommand::EditContext {
            context,
            name,
            namespace,
            copy,
        } => {
            let old = &context.name;
            let notice = if copy {
                kubectl
                    .copy_context(&context, &name, &namespace)
                    .map(|()| format!("Copied {old} to {name}"))
                    .map_err(|error| format!("Could not copy {old}: {error}"))
            } else {
                kubectl
                    .edit_context(&context, &name, &namespace)
                    .map(|()| format!("Saved {name}"))
                    .map_err(|error| format!("Could not change {old}: {error}"))
            };
            send(Msg::Done(notice)) && handle(kubectl, send, KubeCommand::LoadConfig)
        }
        KubeCommand::DeleteContext { context } => {
            let notice = kubectl
                .delete_context(&context)
                .map(|()| format!("Deleted {context}; its cluster and user are still in the file"))
                .map_err(|error| format!("Could not delete {context}: {error}"));
            send(Msg::Done(notice)) && handle(kubectl, send, KubeCommand::LoadConfig)
        }
        KubeCommand::Apply {
            target,
            yaml,
            dry_run,
        } => {
            let result = Target::new(target.context.clone(), target.namespace.clone())
                .and_then(|place| kubectl.apply(&place, &yaml, dry_run))
                .map(|output| {
                    if dry_run {
                        format!("It fits; nothing was changed:\n{output}")
                    } else {
                        output
                    }
                })
                .map_err(|error| error.to_string());
            send(Msg::Inspect {
                resource: crate::engine::Resource::Kube,
                id: APPLY_KEY.to_owned(),
                result,
            }) && list_and_report(kubectl, send, target)
        }
        KubeCommand::List(query) => list_and_report(kubectl, send, query),
        KubeCommand::Text {
            context,
            object,
            view,
            key,
        } => {
            let result = text(kubectl, &context, &object, &view).map_err(|error| error.to_string());
            send(Msg::Inspect {
                resource: crate::engine::Resource::Kube,
                id: key,
                result,
            })
        }
        KubeCommand::Source { refresh, object } => {
            let result = target(&refresh.context, &object)
                .and_then(|target| kubectl.full_yaml(&target, object.kind, &object.name))
                .map(|yaml| editable(&yaml))
                .map_err(|error| error.to_string());
            send(Msg::KubeSource {
                refresh,
                object,
                result,
            })
        }
        KubeCommand::Replace {
            refresh,
            object,
            yaml,
        } => {
            let outcome = target(&refresh.context, &object)
                .and_then(|target| kubectl.replace(&target, object.kind, &object.name, &yaml));
            match outcome {
                Err(error) => send(Msg::KubeRefused {
                    refresh,
                    object,
                    yaml,
                    error: error.to_string(),
                }),
                saved => act(kubectl, send, &refresh, &object, "save", "Saved", saved),
            }
        }
        KubeCommand::Delete { refresh, object } => {
            let outcome = target(&refresh.context, &object)
                .and_then(|target| kubectl.delete(&target, object.kind, &object.name));
            act(
                kubectl, send, &refresh, &object, "delete", "Deleted", outcome,
            )
        }
        KubeCommand::Scale {
            refresh,
            object,
            replicas,
        } => {
            let outcome = target(&refresh.context, &object)
                .and_then(|target| kubectl.scale(&target, &object.name, replicas));
            let verb = format!("Scaled to {replicas}:");
            act(kubectl, send, &refresh, &object, "scale", &verb, outcome)
        }
        KubeCommand::Restart { refresh, object } => {
            let outcome = target(&refresh.context, &object)
                .and_then(|target| kubectl.restart(&target, &object.name));
            act(
                kubectl,
                send,
                &refresh,
                &object,
                "restart",
                "Restarted",
                outcome,
            )
        }
    }
}

/// The user's home directory: `$HOME`, else `%USERPROFILE%` (Windows does not set `HOME`, which
/// is all that `Kubeconfig::load` looks at).
fn home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .filter_map(env::var_os)
        .find(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn target(context: &str, object: &KubeObject) -> skie_kube::Result<Target> {
    Target::new(context, object.namespace.clone())
}

/// Report an action's outcome as a notice, then refresh the list it came from.
fn act<R: Runner>(
    kubectl: &Kubectl<R>,
    send: &dyn Fn(Msg) -> bool,
    refresh: &KubeQuery,
    object: &KubeObject,
    failed: &str,
    done: &str,
    outcome: skie_kube::Result<String>,
) -> bool {
    let notice = match outcome {
        Ok(_) => Ok(format!(
            "{done} {} {}",
            object.kind.label().to_lowercase(),
            object.name
        )),
        Err(error) => Err(format!(
            "Could not {failed} {} {}: {error}",
            object.kind.label().to_lowercase(),
            object.name
        )),
    };
    send(Msg::Done(notice)) && list_and_report(kubectl, send, refresh.clone())
}

fn list_and_report<R: Runner>(
    kubectl: &Kubectl<R>,
    send: &dyn Fn(Msg) -> bool,
    query: KubeQuery,
) -> bool {
    let result = list(kubectl, &query).map_err(|error| error.to_string());
    send(Msg::KubeItems { query, result })
}

fn list<R: Runner>(kubectl: &Kubectl<R>, query: &KubeQuery) -> skie_kube::Result<KubeItems> {
    let target = Target::new(query.context.clone(), query.namespace.clone())?;
    Ok(match query.kind {
        ResourceKind::Pod => KubeItems::Pods(kubectl.pods(&target)?),
        ResourceKind::Deployment => KubeItems::Deployments(kubectl.deployments(&target)?),
        ResourceKind::Service => KubeItems::Services(kubectl.services(&target)?),
        ResourceKind::Job
        | ResourceKind::CronJob
        | ResourceKind::Ingress
        | ResourceKind::ConfigMap
        | ResourceKind::Secret
        | ResourceKind::VolumeClaim => KubeItems::Objects(kubectl.objects(&target, query.kind)?),
        ResourceKind::Node => KubeItems::Nodes(kubectl.nodes(&query.context)?),
        ResourceKind::Namespace => KubeItems::Namespaces(kubectl.namespaces(&query.context)?),
    })
}

fn text<R: Runner>(
    kubectl: &Kubectl<R>,
    context: &str,
    object: &KubeObject,
    view: &TextView,
) -> skie_kube::Result<String> {
    let target = target(context, object)?;
    match view {
        TextView::Yaml => kubectl.yaml(&target, object.kind, &object.name),
        TextView::Values => kubectl.full_yaml(&target, object.kind, &object.name),
        TextView::Describe => kubectl.describe(&target, object.kind, &object.name),
        TextView::Logs(source) => {
            kubectl.logs(&target, object.kind, &object.name, LOG_TAIL, source)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, PoisonError};

    use skie_kube::KubeContext;
    use skie_kube::{Kubectl, ResourceKind, Runner};

    use super::{KubeCommand, KubeItems, KubeObject, KubeQuery, TextView, handle};
    use crate::engine::{Msg, Resource};

    /// Records the arguments kubectl was called with and answers from a script.
    struct Fake {
        calls: Arc<Mutex<Vec<Vec<String>>>>,
        reply: Result<String, String>,
    }

    impl Fake {
        fn replying(reply: &str) -> Self {
            Self {
                calls: Arc::default(),
                reply: Ok(reply.to_owned()),
            }
        }

        fn failing(message: &str) -> Self {
            Self {
                calls: Arc::default(),
                reply: Err(message.to_owned()),
            }
        }
    }

    impl Runner for Fake {
        fn run(&self, args: &[String], _stdin: Option<&str>) -> skie_kube::Result<String> {
            self.calls
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(args.to_vec());
            self.reply
                .clone()
                .map_err(|stderr| skie_kube::Error::Command {
                    command: args.join(" "),
                    stderr,
                })
        }
    }

    fn collect(kubectl: &Kubectl<Fake>, command: KubeCommand) -> Vec<Msg> {
        let sent = Mutex::new(Vec::new());
        let alive = handle(
            kubectl,
            &|msg| {
                sent.lock().expect("lock").push(msg);
                true
            },
            command,
        );
        assert!(alive, "the reporter stays open");
        sent.into_inner().expect("lock")
    }

    fn query(kind: ResourceKind) -> KubeQuery {
        KubeQuery {
            context: "dev".to_owned(),
            namespace: Some("apps".to_owned()),
            kind,
        }
    }

    fn pod_object() -> KubeObject {
        KubeObject {
            kind: ResourceKind::Pod,
            namespace: Some("apps".to_owned()),
            name: "web-1".to_owned(),
        }
    }

    const PODS: &str = r#"{"items":[{"metadata":{"name":"web-1","namespace":"apps","creationTimestamp":"2026-01-01T00:00:00Z"},"spec":{"nodeName":"n1"},"status":{"phase":"Running","containerStatuses":[{"ready":true,"restartCount":2}]}}]}"#;

    #[test]
    fn connecting_lists_namespaces_for_the_named_context_only() {
        let fake = Fake::replying(
            r#"{"items":[{"metadata":{"name":"default"},"status":{"phase":"Active"}}]}"#,
        );
        let calls = Arc::clone(&fake.calls);
        let kubectl = Kubectl::with_runner(fake);
        let sent = collect(
            &kubectl,
            KubeCommand::Connect {
                context: "dev".to_owned(),
            },
        );
        let [Msg::KubeNamespaces { context, result }] = sent.as_slice() else {
            panic!("expected one namespaces message: {sent:?}");
        };
        assert_eq!(context, "dev", "tagged with its context");
        assert_eq!(result.as_ref().map(Vec::len), Ok(1), "one namespace");
        let calls = calls.lock().expect("lock").clone();
        assert!(
            calls
                .iter()
                .all(|args| args.first().map(String::as_str) == Some("--context=dev")),
            "every call pins the context: {calls:?}"
        );
    }

    #[test]
    fn a_changed_context_is_read_again_and_a_refused_change_says_why() {
        let context = KubeContext {
            name: "dev".to_owned(),
            cluster: "c1".to_owned(),
            user: "u1".to_owned(),
            namespace: None,
            server: None,
        };
        let edit = |name: &str, copy| KubeCommand::EditContext {
            context: Box::new(context.clone()),
            name: name.to_owned(),
            namespace: String::new(),
            copy,
        };
        for (command, expected) in [
            (edit("test", false), Ok("Saved test")),
            (edit("test", true), Ok("Copied dev to test")),
            (
                edit("-x", false),
                Err("Could not change dev: kubectl does not take “-x” for a name"),
            ),
        ] {
            let sent = collect(&Kubectl::with_runner(Fake::replying("dev")), command);
            let [Msg::Done(notice), Msg::KubeConfig { .. }] = sent.as_slice() else {
                panic!("expected a notice and the contexts, not {}", sent.len());
            };
            assert_eq!(notice.as_deref().map_err(String::as_str), expected);
        }
    }

    #[test]
    fn listing_pods_reports_them_with_the_query_they_answer() {
        let kubectl = Kubectl::with_runner(Fake::replying(PODS));
        let sent = collect(&kubectl, KubeCommand::List(query(ResourceKind::Pod)));
        let [
            Msg::KubeItems {
                query: answered,
                result,
            },
        ] = sent.as_slice()
        else {
            panic!("expected one items message: {sent:?}");
        };
        assert_eq!(*answered, query(ResourceKind::Pod), "echoes the query");
        let Ok(KubeItems::Pods(pods)) = result else {
            panic!("expected pods: {result:?}");
        };
        assert_eq!(
            (pods[0].name.as_str(), pods[0].restarts),
            ("web-1", 2),
            "parsed"
        );
    }

    #[test]
    fn a_failing_kubectl_becomes_an_error_message_not_a_panic() {
        let kubectl = Kubectl::with_runner(Fake::failing("connection refused"));
        let sent = collect(&kubectl, KubeCommand::List(query(ResourceKind::Pod)));
        let [
            Msg::KubeItems {
                result: Err(message),
                ..
            },
        ] = sent.as_slice()
        else {
            panic!("expected an error: {sent:?}");
        };
        assert!(message.contains("connection refused"), "{message}");
    }

    #[test]
    fn text_requests_answer_through_the_inspect_message_with_their_key() {
        let kubectl = Kubectl::with_runner(Fake::replying("kind: Pod\n"));
        let sent = collect(
            &kubectl,
            KubeCommand::Text {
                context: "dev".to_owned(),
                object: pod_object(),
                view: TextView::Yaml,
                key: "yaml:apps/web-1".to_owned(),
            },
        );
        let [
            Msg::Inspect {
                resource,
                id,
                result,
            },
        ] = sent.as_slice()
        else {
            panic!("expected an inspect message: {sent:?}");
        };
        assert_eq!(*resource, Resource::Kube, "kube text");
        assert_eq!(id, "yaml:apps/web-1", "keyed");
        assert_eq!(result.as_deref(), Ok("kind: Pod\n"), "the text");
    }

    #[test]
    fn an_object_is_read_without_its_status_and_saved_or_given_back() {
        const YAML: &str =
            "kind: Pod\nmetadata:\n  name: web-1\n  namespace: apps\nstatus:\n  phase: Running\n";
        let edited = YAML.split("status:").next().unwrap_or_default().to_owned();
        let refresh = query(ResourceKind::Pod);
        let replace = |yaml: &str| KubeCommand::Replace {
            refresh: refresh.clone(),
            object: pod_object(),
            yaml: yaml.to_owned(),
        };
        let sent = collect(
            &Kubectl::with_runner(Fake::replying(YAML)),
            KubeCommand::Source {
                refresh: refresh.clone(),
                object: pod_object(),
            },
        );
        let [Msg::KubeSource { result, .. }] = sent.as_slice() else {
            panic!("expected the source: {sent:?}");
        };
        assert_eq!(result.as_ref(), Ok(&edited), "what can be edited");

        let sent = collect(
            &Kubectl::with_runner(Fake::replying(PODS)),
            replace(&edited),
        );
        let [Msg::Done(notice), Msg::KubeItems { .. }] = sent.as_slice() else {
            panic!("expected a notice and the list: {sent:?}");
        };
        assert_eq!(notice.as_deref(), Ok("Saved pod web-1"));

        let sent = collect(
            &Kubectl::with_runner(Fake::replying(PODS)),
            replace("kind: Service\n"),
        );
        let [Msg::KubeRefused { yaml, error, .. }] = sent.as_slice() else {
            panic!("expected a refusal: {sent:?}");
        };
        assert_eq!(yaml, "kind: Service\n", "nothing typed is lost");
        assert!(error.contains("cannot be changed"), "{error}");
    }

    #[test]
    fn deleting_reports_a_notice_then_refreshes_the_list() {
        let kubectl = Kubectl::with_runner(Fake::replying(PODS));
        let sent = collect(
            &kubectl,
            KubeCommand::Delete {
                refresh: query(ResourceKind::Pod),
                object: pod_object(),
            },
        );
        assert!(
            matches!(sent.first(), Some(Msg::Done(Ok(text))) if text == "Deleted pod web-1"),
            "{sent:?}"
        );
        assert!(
            matches!(sent.get(1), Some(Msg::KubeItems { .. })),
            "then the list: {sent:?}"
        );
    }

    #[test]
    fn a_failed_action_is_reported_and_the_list_is_refreshed_anyway() {
        let kubectl = Kubectl::with_runner(Fake::failing("forbidden"));
        let sent = collect(
            &kubectl,
            KubeCommand::Restart {
                refresh: query(ResourceKind::Deployment),
                object: KubeObject {
                    kind: ResourceKind::Deployment,
                    namespace: Some("apps".to_owned()),
                    name: "web".to_owned(),
                },
            },
        );
        assert!(
            matches!(sent.first(), Some(Msg::Done(Err(text))) if text.contains("Could not restart deployment web") && text.contains("forbidden")),
            "{sent:?}"
        );
        assert_eq!(
            sent.len(),
            2,
            "the list follows so the screen shows the truth"
        );
    }

    #[test]
    fn scaling_rejects_absurd_counts_without_asking_the_cluster() {
        let fake = Fake::replying("");
        let calls = Arc::clone(&fake.calls);
        let kubectl = Kubectl::with_runner(fake);
        let sent = collect(
            &kubectl,
            KubeCommand::Scale {
                refresh: query(ResourceKind::Deployment),
                object: KubeObject {
                    kind: ResourceKind::Deployment,
                    namespace: Some("apps".to_owned()),
                    name: "web".to_owned(),
                },
                replicas: 1_000_000,
            },
        );
        assert!(matches!(sent.first(), Some(Msg::Done(Err(_)))), "{sent:?}");
        let calls = calls.lock().expect("lock").len();
        assert!(
            calls <= 1,
            "only the refresh may have reached kubectl, got {calls} calls"
        );
    }

    #[test]
    fn shutdown_ends_the_loop() {
        let kubectl = Kubectl::with_runner(Fake::replying(""));
        assert!(
            !handle(&kubectl, &|_| true, KubeCommand::Shutdown),
            "false means stop"
        );
    }
}
