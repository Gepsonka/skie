//! The Kubernetes page's state: the kubeconfig contexts, and once one is chosen, a session
//! browsing its objects.
//!
//! Pure, like the other pages. Nothing here contacts a cluster: key presses produce
//! [`KubeCommand`]s, and engine messages are folded back in with the `apply_*` methods. Until the
//! user picks a context the only thing read is the kubeconfig file.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use skie_kube::kubectl::shell_args;
use skie_kube::objects::{Fact, Object};
use skie_kube::portforward::{Forward, tcp_ports};
use skie_kube::resources::{Deployment, Namespace, Node, Pod, Service};
use skie_kube::{KubeContext, LogSource, ResourceKind, Target};

use crate::engine::Command;
use crate::forms::FormKind;
use crate::kube_worker::{KubeCommand, KubeItems, KubeObject, KubeQuery, TextView};
use crate::list::{ListKey, ListState, Mode, PageKey, Row};
use crate::local::{EditFor, Local};
use crate::local_cluster::LocalCluster;
use crate::picker::{Choice, Item, Picker};

/// The kinds the page can show, in the order `[` and `]` cycle through them.
pub const KINDS: [ResourceKind; 11] = [
    ResourceKind::Pod,
    ResourceKind::Deployment,
    ResourceKind::Job,
    ResourceKind::CronJob,
    ResourceKind::Service,
    ResourceKind::Ingress,
    ResourceKind::ConfigMap,
    ResourceKind::Secret,
    ResourceKind::VolumeClaim,
    ResourceKind::Node,
    ResourceKind::Namespace,
];

/// Something that is being fetched, has arrived, or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loadable<T> {
    /// Asked for, not answered yet.
    Loading,
    /// Here.
    Ready(T),
    /// The request failed.
    Failed(String),
}

/// What is known about the kubeconfig.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Config {
    /// Not read yet; it is read the first time the page is shown.
    NotLoaded,
    /// Being read.
    Loading,
    /// Read.
    Loaded {
        /// Every context.
        contexts: Vec<KubeContext>,
        /// The kubeconfig's own idea of the current one (shown, never switched).
        current: Option<String>,
        /// Files that could not be read.
        warnings: Vec<String>,
        /// Whether `kubectl` was found; without it nothing can be browsed.
        kubectl_installed: bool,
    },
}

/// A connection to one context.
#[derive(Debug)]
pub struct Session {
    context: String,
    /// The namespace listed, or `None` for all of them.
    namespace: Option<String>,
    /// Every namespace, as far as known.
    namespaces: Vec<String>,
    /// The namespace to return to when "all namespaces" is switched off again.
    remembered_namespace: String,
    kind: ResourceKind,
    items: Loadable<KubeItems>,
    list: ListState,
}

impl Session {
    /// The context's name.
    #[must_use]
    pub fn context(&self) -> &str {
        &self.context
    }

    /// The namespace shown, or `None` for all.
    #[must_use]
    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    /// The kind shown.
    #[must_use]
    pub const fn kind(&self) -> ResourceKind {
        self.kind
    }

    /// The objects, once they have arrived.
    #[must_use]
    pub const fn items(&self) -> &Loadable<KubeItems> {
        &self.items
    }

    /// Selection, filter and prompt state of the object list.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    fn query(&self) -> KubeQuery {
        KubeQuery {
            context: self.context.clone(),
            namespace: self.namespace.clone(),
            kind: self.kind,
        }
    }

    /// Show a different set of objects: fresh list state, and the old objects are dropped so
    /// nothing from another kind or namespace is ever shown under the new title.
    fn show(&mut self, kind: ResourceKind, namespace: Option<String>) -> KubeCommand {
        self.kind = kind;
        self.namespace = namespace;
        self.items = Loadable::Loading;
        self.list = ListState::default();
        KubeCommand::List(self.query())
    }
}

/// The Kubernetes page.
#[derive(Debug)]
pub struct KubeState {
    local: LocalCluster,
    config: Config,
    contexts: ListState,
    session: Option<Session>,
    forwards: Vec<Forward>,
    /// An edited object that the cluster did not take.
    unsaved: Option<EditFor>,
}

impl Default for KubeState {
    fn default() -> Self {
        Self {
            local: LocalCluster::default(),
            config: Config::NotLoaded,
            contexts: ListState::default(),
            session: None,
            forwards: Vec::new(),
            unsaved: None,
        }
    }
}

/// An object picked in the list, and what a command needs to know about it.
struct Selected {
    object: KubeObject,
    /// A deployment's desired replicas.
    replicas: Option<u32>,
    /// The TCP ports it says it has.
    ports: Vec<u16>,
    /// A pod's containers, the default one first.
    containers: Vec<String>,
}

/// What the Kubernetes page needs from a row.
trait KubeRow: Row {
    fn object(&self) -> KubeObject;

    fn replicas(&self) -> Option<u32> {
        None
    }

    fn ports(&self) -> Vec<u16> {
        Vec::new()
    }

    fn containers(&self) -> &[String] {
        &[]
    }
}

/// Run `$body` with `$rows` bound to the typed slice of whatever kind is loaded, or `$empty`.
macro_rules! with_rows {
    ($items:expr, $rows:ident => $body:expr, $empty:expr) => {
        match $items {
            Loadable::Ready(KubeItems::Pods($rows)) => $body,
            Loadable::Ready(KubeItems::Deployments($rows)) => $body,
            Loadable::Ready(KubeItems::Services($rows)) => $body,
            Loadable::Ready(KubeItems::Objects($rows)) => $body,
            Loadable::Ready(KubeItems::Nodes($rows)) => $body,
            Loadable::Ready(KubeItems::Namespaces($rows)) => $body,
            Loadable::Loading | Loadable::Failed(_) => $empty,
        }
    };
}

fn selected<T: KubeRow>(list: &ListState, all: &[T]) -> Option<Selected> {
    list.selected(all).map(|row| Selected {
        object: row.object(),
        replicas: row.replicas(),
        ports: row.ports(),
        containers: row.containers().to_vec(),
    })
}

fn find<T: KubeRow>(all: &[T], id: &str) -> Option<KubeObject> {
    all.iter().find(|row| row.id() == id).map(KubeRow::object)
}

/// `namespace/name`, or just the name for cluster-wide objects.
fn qualified(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_owned()
    } else {
        format!("{namespace}/{name}")
    }
}

fn matches_any(fields: &[&str], needle: &str) -> bool {
    fields
        .iter()
        .any(|field| field.to_lowercase().contains(needle))
}

impl Row for KubeContext {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        let server = self.server.as_deref().unwrap_or_default();
        matches_any(&[&self.name, &self.cluster, &self.user, server], needle)
    }
}

impl Row for Pod {
    fn id(&self) -> Cow<'_, str> {
        Cow::Owned(qualified(&self.namespace, &self.name))
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        matches_any(
            &[&self.name, &self.namespace, &self.status, &self.node],
            needle,
        )
    }
}

impl KubeRow for Pod {
    fn object(&self) -> KubeObject {
        KubeObject {
            kind: ResourceKind::Pod,
            namespace: Some(self.namespace.clone()),
            name: self.name.clone(),
        }
    }

    fn containers(&self) -> &[String] {
        &self.containers
    }
}

impl Row for Deployment {
    fn id(&self) -> Cow<'_, str> {
        Cow::Owned(qualified(&self.namespace, &self.name))
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        matches_any(&[&self.name, &self.namespace], needle)
    }
}

impl KubeRow for Deployment {
    fn object(&self) -> KubeObject {
        KubeObject {
            kind: ResourceKind::Deployment,
            namespace: Some(self.namespace.clone()),
            name: self.name.clone(),
        }
    }

    fn replicas(&self) -> Option<u32> {
        Some(self.desired)
    }
}

impl Row for Service {
    fn id(&self) -> Cow<'_, str> {
        Cow::Owned(qualified(&self.namespace, &self.name))
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        matches_any(
            &[
                &self.name,
                &self.namespace,
                &self.kind,
                &self.cluster_ip,
                &self.ports,
            ],
            needle,
        )
    }
}

impl KubeRow for Service {
    fn object(&self) -> KubeObject {
        KubeObject {
            kind: ResourceKind::Service,
            namespace: Some(self.namespace.clone()),
            name: self.name.clone(),
        }
    }

    fn ports(&self) -> Vec<u16> {
        tcp_ports(&self.ports)
            .into_iter()
            .map(|found| found.port)
            .collect()
    }
}

impl Row for Object {
    fn id(&self) -> Cow<'_, str> {
        Cow::Owned(qualified(&self.namespace, &self.name))
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        let status = self.status.as_ref().map_or("", |(label, _)| label);
        matches_any(&[&self.name, &self.namespace, status], needle)
            || self.facts.iter().any(|fact| match fact {
                Fact::Text(text) => matches_any(&[text], needle),
                Fact::Since(_) => false,
            })
    }
}

impl KubeRow for Object {
    fn object(&self) -> KubeObject {
        KubeObject {
            kind: self.kind,
            namespace: Some(self.namespace.clone()),
            name: self.name.clone(),
        }
    }
}

impl Row for Node {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        matches_any(&[&self.name, &self.roles, &self.version], needle)
    }
}

impl KubeRow for Node {
    fn object(&self) -> KubeObject {
        KubeObject {
            kind: ResourceKind::Node,
            namespace: None,
            name: self.name.clone(),
        }
    }
}

impl Row for Namespace {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        matches_any(&[&self.name, &self.status], needle)
    }
}

impl KubeRow for Namespace {
    fn object(&self) -> KubeObject {
        KubeObject {
            kind: ResourceKind::Namespace,
            namespace: None,
            name: self.name.clone(),
        }
    }
}

impl KubeState {
    /// Skie's own local cluster.
    #[must_use]
    pub const fn local(&self) -> &LocalCluster {
        &self.local
    }

    /// Skie's own local cluster, for the app to feed its reports to.
    pub const fn local_mut(&mut self) -> &mut LocalCluster {
        &mut self.local
    }

    /// What is known about the kubeconfig.
    #[must_use]
    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// Selection and filter state of the context list.
    #[must_use]
    pub const fn contexts(&self) -> &ListState {
        &self.contexts
    }

    /// Selection and filter state of whichever list is showing, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        match &mut self.session {
            Some(session) => &mut session.list,
            None => &mut self.contexts,
        }
    }

    /// The ports forwarded to this computer.
    #[must_use]
    pub fn forwards(&self) -> &[Forward] {
        &self.forwards
    }

    /// Take in the ports forwarded to this computer.
    pub fn apply_forwards(&mut self, forwards: Vec<Forward>) {
        self.forwards = forwards;
    }

    /// The open session, if a context has been chosen.
    #[must_use]
    pub const fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// The context that is open, else the kubeconfig's current one.
    #[must_use]
    pub fn context_in_use(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(|open| open.context.as_str())
            .or(match &self.config {
                Config::Loaded { current, .. } => current.as_deref(),
                _ => None,
            })
    }

    /// Called whenever the page is shown: the first time, this returns the command that reads the
    /// kubeconfig.
    pub fn on_show(&mut self) -> Option<Command> {
        if self.config == Config::NotLoaded {
            self.config = Config::Loading;
            return Some(Command::Kube(KubeCommand::LoadConfig));
        }
        None
    }

    /// Whether there is a `kubectl` now: it may have been installed since the kubeconfig was read.
    pub const fn kubectl_found(&mut self, found: bool) {
        if let Config::Loaded {
            kubectl_installed, ..
        } = &mut self.config
        {
            *kubectl_installed = found;
        }
    }

    /// The kubeconfig has been read.
    pub fn apply_config(
        &mut self,
        contexts: Vec<KubeContext>,
        current: Option<String>,
        warnings: Vec<String>,
        kubectl_installed: bool,
    ) {
        self.config = Config::Loaded {
            contexts,
            current,
            warnings,
            kubectl_installed,
        };
    }

    /// A context answered the namespace listing that opens a session. On success, returns the
    /// command that lists the first kind of objects.
    pub fn apply_namespaces(
        &mut self,
        context: &str,
        result: Result<Vec<Namespace>, String>,
    ) -> Option<Command> {
        let default = self.default_namespace(context);
        let session = self
            .session
            .as_mut()
            .filter(|open| open.context == context)?;
        match result {
            Err(error) => {
                session.items = Loadable::Failed(error);
                None
            }
            Ok(namespaces) => {
                session.namespaces = namespaces.iter().map(|found| found.name.clone()).collect();
                // Prefer the context's own default, then "default", then everything.
                let has = |wanted: &str| namespaces.iter().any(|found| found.name == wanted);
                let first = default
                    .filter(|name| has(name))
                    .or_else(|| has("default").then(|| "default".to_owned()));
                if let Some(name) = &first {
                    name.clone_into(&mut session.remembered_namespace);
                }
                let command = session.show(ResourceKind::Pod, first);
                Some(Command::Kube(command))
            }
        }
    }

    /// Keep an edited object that the cluster did not take, so the user can go on.
    pub fn keep_unsaved(&mut self, edit: EditFor) {
        self.unsaved = Some(edit);
    }

    /// The unsaved text is on its way to the cluster again.
    pub fn forget_unsaved(&mut self) {
        self.unsaved = None;
    }

    /// A list request was answered. Answers to anything but what is showing now are dropped.
    pub fn apply_items(&mut self, query: &KubeQuery, result: Result<KubeItems, String>) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if session.query() != *query {
            return;
        }
        if let Ok(KubeItems::Namespaces(found)) = &result {
            session.namespaces = found.iter().map(|found| found.name.clone()).collect();
        }
        session.items = match result {
            Ok(items) => Loadable::Ready(items),
            Err(error) => Loadable::Failed(error),
        };
    }

    fn default_namespace(&self, context: &str) -> Option<String> {
        let Config::Loaded { contexts, .. } = &self.config else {
            return None;
        };
        contexts
            .iter()
            .find(|found| found.name == context)
            .and_then(|found| found.namespace.clone())
    }

    /// Show what `query` asks for, if it is about the open session: a list was asked for from
    /// outside the page's own keys.
    pub fn follow(&mut self, query: &KubeQuery) {
        if let Some(session) = self
            .session
            .as_mut()
            .filter(|open| open.context == query.context && open.query() != *query)
        {
            session.show(query.kind, query.namespace.clone());
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageKey {
        if self.session.is_some() {
            self.session_key(key)
        } else {
            self.contexts_key(key)
        }
    }

    fn contexts_key(&mut self, key: KeyEvent) -> PageKey {
        // Typing a filter must never trigger the cluster keys.
        if matches!(self.contexts.mode(), Mode::Browsing)
            && let Some(handled) = self.local.handle_key(key)
        {
            return handled;
        }
        let Config::Loaded {
            contexts,
            kubectl_installed,
            ..
        } = &self.config
        else {
            return PageKey::Ignored;
        };
        match self.contexts.handle_key(key, contexts) {
            ListKey::Handled | ListKey::Submitted(_) | ListKey::Prune => PageKey::Handled,
            ListKey::Remove { id, .. } => {
                PageKey::Command(Command::Kube(KubeCommand::DeleteContext { context: id }))
            }
            ListKey::RemoveMarked(rows) => PageKey::Commands(
                rows.into_iter()
                    .map(|(context, _)| Command::Kube(KubeCommand::DeleteContext { context }))
                    .collect(),
            ),
            ListKey::Refresh => PageKey::Command(Command::Kube(KubeCommand::LoadConfig)),
            ListKey::Unhandled if key.code == KeyCode::Char('F') => pick_forward(&self.forwards),
            ListKey::Unhandled if key.code == KeyCode::Char('u') => self
                .contexts
                .selected(contexts)
                .map_or(PageKey::Handled, |found| PageKey::Confirm {
                    question: format!("Make {} the current context for every tool?", found.name),
                    commands: vec![Command::Kube(KubeCommand::UseContext {
                        context: found.name.clone(),
                    })],
                }),
            // Left to the app, such as Ctrl-C to quit.
            ListKey::Unhandled if key.modifiers.contains(KeyModifiers::CONTROL) => PageKey::Ignored,
            ListKey::Unhandled if key.code == KeyCode::Char('d') => {
                self.contexts.ask_remove(contexts);
                PageKey::Handled
            }
            ListKey::Unhandled if matches!(key.code, KeyCode::Char('r' | 'c')) => self
                .contexts
                .selected(contexts)
                .map_or(PageKey::Handled, |found| {
                    PageKey::Form(FormKind::Context {
                        context: Box::new(found.clone()),
                        copy: key.code == KeyCode::Char('c'),
                    })
                }),
            ListKey::Unhandled if key.code == KeyCode::Enter => {
                if !kubectl_installed {
                    return PageKey::Refused(
                        "kubectl was not found: install it on the Tools page".to_owned(),
                    );
                }
                let Some(chosen) = self
                    .contexts
                    .selected(contexts)
                    .map(|found| found.name.clone())
                else {
                    return PageKey::Handled;
                };
                self.session = Some(Session {
                    context: chosen.clone(),
                    namespace: None,
                    namespaces: Vec::new(),
                    remembered_namespace: "default".to_owned(),
                    kind: ResourceKind::Pod,
                    items: Loadable::Loading,
                    list: ListState::default(),
                });
                PageKey::Command(Command::Kube(KubeCommand::Connect { context: chosen }))
            }
            ListKey::Unhandled => PageKey::Ignored,
        }
    }

    fn session_key(&mut self, key: KeyEvent) -> PageKey {
        let Some(session) = self.session.as_mut() else {
            return PageKey::Ignored;
        };
        let outcome = with_rows!(
            &session.items,
            rows => session.list.handle_key(key, rows),
            session.list.handle_key::<Pod>(key, &[])
        );
        match outcome {
            ListKey::Handled | ListKey::Submitted(_) | ListKey::Prune => PageKey::Handled,
            ListKey::Refresh => PageKey::Command(Command::Kube(KubeCommand::List(session.query()))),
            ListKey::Remove { id, .. } => {
                let object = with_rows!(&session.items, rows => find(rows, &id), None);
                object.map_or(PageKey::Handled, |object| {
                    PageKey::Command(Command::Kube(KubeCommand::Delete {
                        refresh: session.query(),
                        object,
                    }))
                })
            }
            ListKey::RemoveMarked(rows) => PageKey::Commands(
                rows.iter()
                    .filter_map(|(id, _)| with_rows!(&session.items, rows => find(rows, id), None))
                    .filter(deletable)
                    .map(|object| {
                        Command::Kube(KubeCommand::Delete {
                            refresh: session.query(),
                            object,
                        })
                    })
                    .collect(),
            ),
            ListKey::Unhandled => self.session_own_key(key),
        }
    }

    fn session_own_key(&mut self, key: KeyEvent) -> PageKey {
        let Some(session) = self.session.as_mut() else {
            return PageKey::Ignored;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return PageKey::Ignored;
        }
        let picked = with_rows!(&session.items, rows => selected(&session.list, rows), None);
        match key.code {
            KeyCode::Char('[') => cycle(session, false),
            KeyCode::Char(']') => cycle(session, true),
            KeyCode::Char('a') => {
                let namespace = match &session.namespace {
                    Some(current) => {
                        current.clone_into(&mut session.remembered_namespace);
                        None
                    }
                    None => Some(session.remembered_namespace.clone()),
                };
                PageKey::Command(Command::Kube(session.show(session.kind, namespace)))
            }
            KeyCode::Char('b') | KeyCode::Backspace => {
                self.session = None;
                PageKey::Handled
            }
            KeyCode::Enter => match picked {
                Some(Selected { object, .. }) if object.kind == ResourceKind::Namespace => {
                    PageKey::Command(Command::Kube(
                        session.show(ResourceKind::Pod, Some(object.name)),
                    ))
                }
                Some(Selected { object, .. })
                    if matches!(object.kind, ResourceKind::Pod | ResourceKind::Job) =>
                {
                    text(session, object, TextView::Logs(LogSource::default()))
                }
                Some(Selected { object, .. }) => text(session, object, TextView::Describe),
                None => PageKey::Handled,
            },
            KeyCode::Char('i') => picked.map_or(PageKey::Handled, |found| {
                text(session, found.object, TextView::Describe)
            }),
            KeyCode::Char('y') => picked.map_or(PageKey::Handled, |found| {
                text(session, found.object, TextView::Yaml)
            }),
            KeyCode::Char('e') => picked.map_or(PageKey::Handled, |found| {
                edit(session, found.object, self.unsaved.as_ref())
            }),
            KeyCode::Char('d') => {
                if let Some(kept) = picked.as_ref().filter(|found| !deletable(&found.object)) {
                    return PageKey::Refused(format!(
                        "Skie does not delete {}: the cluster needs it",
                        kept.object.name
                    ));
                }
                with_rows!(&session.items, rows => session.list.ask_remove(rows), ());
                PageKey::Handled
            }
            KeyCode::Char('N') => pick_namespace(session),
            KeyCode::Char('n') => PageKey::Form(FormKind::Namespace {
                context: session.context.clone(),
            }),
            KeyCode::Char('A') => PageKey::Form(FormKind::Apply {
                target: session.query(),
            }),
            KeyCode::Char('t') => {
                picked.map_or(PageKey::Handled, |found| shell(&session.context, &found))
            }
            KeyCode::Char('o') => {
                picked.map_or(PageKey::Handled, |found| pick_logs(session, &found))
            }
            KeyCode::Char('F') => pick_forward(&self.forwards),
            KeyCode::Char('f') => picked.map_or(PageKey::Handled, |found| {
                if matches!(
                    found.object.kind,
                    ResourceKind::Pod | ResourceKind::Service | ResourceKind::Deployment
                ) {
                    PageKey::Form(FormKind::Forward {
                        context: session.context.clone(),
                        remote: found.ports.first().copied(),
                        object: found.object,
                    })
                } else {
                    PageKey::Refused(
                        "Only ports of pods, services and deployments can be forwarded".to_owned(),
                    )
                }
            }),
            KeyCode::Char('v') => picked
                .filter(|found| found.object.kind == ResourceKind::Secret)
                .map_or_else(
                    || PageKey::Refused("Only secrets have hidden values".to_owned()),
                    |found| text(session, found.object, TextView::Values),
                ),
            KeyCode::Char('+' | '=') => scale(session, picked, true),
            KeyCode::Char('-') => scale(session, picked, false),
            KeyCode::Char('r') => picked
                .filter(|found| found.object.kind == ResourceKind::Deployment)
                .map_or(PageKey::Handled, |found| {
                    PageKey::Command(Command::Kube(KubeCommand::Restart {
                        refresh: session.query(),
                        object: found.object,
                    }))
                }),
            _ => PageKey::Ignored,
        }
    }
}

/// Open a shell in a pod, after asking in which container if it has several.
fn shell(context: &str, pod: &Selected) -> PageKey {
    let object = &pod.object;
    if object.kind != ResourceKind::Pod {
        return PageKey::Refused("Only pods have a shell".to_owned());
    }
    let open = |container: Option<&str>| {
        Target::new(context, object.namespace.clone())
            .and_then(|at| shell_args(&at, &object.name, container))
            .map(|args| {
                Command::Local(Local::PodShell {
                    args,
                    name: container.map_or_else(
                        || object.name.clone(),
                        |container| format!("{} ({container})", object.name),
                    ),
                })
            })
    };
    let answer = if pod.containers.len() > 1 {
        pod.containers
            .iter()
            .map(|name| Ok(Item::new(name.clone(), "", Choice::Run(open(Some(name))?))))
            .collect::<skie_kube::Result<_>>()
            .map(|items| {
                PageKey::Pick(Picker::new(
                    format!("Open a shell in {}", object.name),
                    items,
                ))
            })
    } else {
        open(None).map(PageKey::Command)
    };
    answer.unwrap_or_else(|error| PageKey::Refused(error.to_string()))
}

/// Open an object in the editor, or ask whether to go on with what was not saved.
fn edit(session: &Session, object: KubeObject, unsaved: Option<&EditFor>) -> PageKey {
    let title = format!("{} has changes that were not saved", object.name);
    let left = unsaved.filter(|edit| {
        matches!(edit, EditFor::Object { refresh, object: edited, .. }
            if refresh.context == session.context && *edited == object)
    });
    let fresh = Command::Kube(KubeCommand::Source {
        refresh: session.query(),
        object,
    });
    let Some(left) = left else {
        return PageKey::Command(fresh);
    };
    let go_on = Command::Local(Local::Edit(left.clone()));
    PageKey::Pick(Picker::new(
        title,
        vec![
            Item::new("Go on editing", "", Choice::Run(go_on)),
            Item::new("Start again", "from the cluster", Choice::Run(fresh)),
        ],
    ))
}

/// Offer a pod's logs: of one container or all, now or from before the last restart.
fn pick_logs(session: &Session, pod: &Selected) -> PageKey {
    if pod.object.kind != ResourceKind::Pod {
        return PageKey::Refused("Only a pod's logs can be chosen".to_owned());
    }
    let several = pod.containers.len() > 1;
    let sources = std::iter::once(None).chain(pod.containers.iter().filter(|_| several).map(Some));
    let items = sources.flat_map(|container| {
        [false, true].map(|previous| {
            let name = match container {
                Some(name) => name.as_str(),
                None if several => "All containers",
                None => "Logs",
            };
            let source = LogSource {
                container: container.cloned(),
                previous,
            };
            let what = if previous {
                "before the last restart"
            } else {
                "now"
            };
            let asked = ask_text(session, pod.object.clone(), TextView::Logs(source));
            Item::new(
                name,
                what,
                Choice::Text {
                    id: asked.key,
                    name: asked.title,
                    label: asked.label,
                    command: Box::new(asked.command),
                },
            )
        })
    });
    PageKey::Pick(Picker::new(
        format!("Logs of {}", pod.object.name),
        items.collect(),
    ))
}

/// Offer the namespaces, and all of them at once.
fn pick_namespace(session: &Session) -> PageKey {
    let show = |namespace: Option<&String>| {
        Choice::Run(Command::Kube(KubeCommand::List(KubeQuery {
            namespace: namespace.cloned(),
            ..session.query()
        })))
    };
    let all = std::iter::once(Item::new("All namespaces", "", show(None)));
    let each = session
        .namespaces
        .iter()
        .map(|name| Item::new(name.clone(), "", show(Some(name))));
    PageKey::Pick(Picker::new("Show namespace", all.chain(each).collect()))
}

/// Offer to open or stop the forwarded ports.
fn pick_forward(forwards: &[Forward]) -> PageKey {
    if forwards.is_empty() {
        return PageKey::Refused("No port is forwarded: press f on a service or pod".to_owned());
    }
    let items = forwards
        .iter()
        .flat_map(|forward| {
            let what = format!(
                "{} port {} at {}",
                forward.label(),
                forward.remote,
                forward.url()
            );
            [
                Item::new(
                    format!("Open {}", forward.url()),
                    what.clone(),
                    Choice::Run(Command::Local(Local::OpenUrl(forward.url()))),
                ),
                Item::new(
                    format!("Stop {}", forward.url()),
                    what,
                    Choice::Run(Command::Kube(KubeCommand::StopForward { id: forward.id })),
                ),
            ]
        })
        .collect();
    PageKey::Pick(Picker::new("Forwarded ports", items))
}

/// Whether Skie offers to delete `object`: never nodes, and never the namespaces a cluster
/// cannot work without (`default` and the `kube-*` ones).
fn deletable(object: &KubeObject) -> bool {
    match object.kind {
        ResourceKind::Node => false,
        ResourceKind::Namespace => object.name != "default" && !object.name.starts_with("kube-"),
        _ => true,
    }
}

/// Switch to the next or previous kind.
fn cycle(session: &mut Session, forward: bool) -> PageKey {
    let position = KINDS
        .iter()
        .position(|kind| *kind == session.kind)
        .unwrap_or(0);
    let last = KINDS.len().saturating_sub(1);
    let next = if !forward {
        position.checked_sub(1).unwrap_or(last)
    } else if position >= last {
        0
    } else {
        position.saturating_add(1)
    };
    let kind = KINDS.get(next).copied().unwrap_or(ResourceKind::Pod);
    let namespace = session.namespace.clone();
    PageKey::Command(Command::Kube(session.show(kind, namespace)))
}

fn text(session: &Session, object: KubeObject, view: TextView) -> PageKey {
    let asked = ask_text(session, object, view);
    PageKey::Text {
        id: asked.key,
        name: asked.title,
        label: asked.label,
        command: asked.command,
    }
}

/// The request for an object's text, and the viewer for the answer.
struct AskText {
    key: String,
    title: String,
    label: &'static str,
    command: Command,
}

/// Ask for an object's text; the viewer is keyed by what was asked so a late answer for another
/// object cannot land in it.
fn ask_text(session: &Session, object: KubeObject, view: TextView) -> AskText {
    let mut title = object.name.clone();
    let (word, label) = match &view {
        TextView::Yaml => ("yaml", "YAML"),
        TextView::Describe => ("describe", "Describe"),
        TextView::Logs(source) => {
            if let Some(container) = &source.container {
                title = format!("{title} ({container})");
            }
            if source.previous {
                ("old-logs", "Logs before the last restart")
            } else {
                ("logs", "Logs")
            }
        }
        TextView::Values => ("values", "YAML with values"),
    };
    let key = format!(
        "{word}:{}/{}/{title}",
        session.context,
        object.namespace.as_deref().unwrap_or(""),
    );
    AskText {
        key: key.clone(),
        title,
        label,
        command: Command::Kube(KubeCommand::Text {
            context: session.context.clone(),
            object,
            view,
            key,
        }),
    }
}

/// Add or remove one replica of the selected deployment.
fn scale(session: &Session, picked: Option<Selected>, up: bool) -> PageKey {
    let Some(Selected {
        object,
        replicas: Some(current),
        ..
    }) = picked
    else {
        return PageKey::Handled;
    };
    let replicas = if up {
        current.saturating_add(1)
    } else {
        current.saturating_sub(1)
    };
    if replicas == current {
        return PageKey::Handled;
    }
    PageKey::Command(Command::Kube(KubeCommand::Scale {
        refresh: session.query(),
        object,
        replicas,
    }))
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_kube::resources::{Deployment, Health, Namespace, Node, Pod, Service};
    use skie_kube::{KubeContext, LogSource, ResourceKind};

    use super::{Config, KubeState, Loadable};
    use crate::engine::Command;
    use crate::forms::FormKind;
    use crate::kube_worker::{KubeCommand, KubeItems, KubeObject, KubeQuery, TextView};
    use crate::list::{Mode, PageKey, Row};
    use crate::local::{EditFor, Local};
    use crate::picker::Choice;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn context(name: &str, namespace: Option<&str>) -> KubeContext {
        KubeContext {
            name: name.to_owned(),
            cluster: format!("{name}-cluster"),
            user: format!("{name}-user"),
            namespace: namespace.map(str::to_owned),
            server: Some(format!("https://{name}.example:6443")),
        }
    }

    fn pod(namespace: &str, name: &str) -> Pod {
        Pod {
            name: name.to_owned(),
            namespace: namespace.to_owned(),
            status: "Running".to_owned(),
            health: Health::Ok,
            ready: "1/1".to_owned(),
            restarts: 0,
            node: "n1".to_owned(),
            created: String::new(),
            containers: vec!["app".to_owned()],
        }
    }

    fn deployment(namespace: &str, name: &str, desired: u32) -> Deployment {
        Deployment {
            name: name.to_owned(),
            namespace: namespace.to_owned(),
            desired,
            ready: desired,
            updated: desired,
            available: desired,
            health: Health::Ok,
            created: String::new(),
        }
    }

    fn loaded(kubectl: bool) -> KubeState {
        let mut state = KubeState::default();
        state.on_show();
        state.apply_config(
            vec![context("dev", Some("apps")), context("prod", None)],
            Some("dev".to_owned()),
            Vec::new(),
            kubectl,
        );
        state
    }

    fn namespaces(names: &[&str]) -> Vec<Namespace> {
        names
            .iter()
            .map(|name| Namespace {
                name: (*name).to_owned(),
                status: "Active".to_owned(),
            })
            .collect()
    }

    /// A state with a connected session on `dev`, namespace `apps`, showing `items`.
    fn connected(items: KubeItems) -> KubeState {
        let mut state = loaded(true);
        state.handle_key(key(KeyCode::Enter));
        state.apply_namespaces("dev", Ok(namespaces(&["default", "apps"])));
        let kind = match &items {
            KubeItems::Pods(_) => ResourceKind::Pod,
            KubeItems::Deployments(_) => ResourceKind::Deployment,
            KubeItems::Services(_) => ResourceKind::Service,
            KubeItems::Objects(objects) => objects[0].kind,
            KubeItems::Nodes(_) => ResourceKind::Node,
            KubeItems::Namespaces(_) => ResourceKind::Namespace,
        };
        if let Some(session) = state.session.as_mut() {
            session.kind = kind;
        }
        let query = state.session().expect("session").query();
        state.apply_items(&query, Ok(items));
        state
    }

    fn command(result: PageKey) -> KubeCommand {
        match result {
            PageKey::Command(Command::Kube(command)) => command,
            other => panic!("expected a kube command, got {other:?}"),
        }
    }

    #[test]
    fn the_kubeconfig_is_read_once_on_first_show_and_nothing_else_is_contacted() {
        let mut state = KubeState::default();
        assert_eq!(
            state.on_show(),
            Some(Command::Kube(KubeCommand::LoadConfig)),
            "first show reads the config"
        );
        assert_eq!(state.on_show(), None, "not again while loading");
        state.apply_config(Vec::new(), None, Vec::new(), true);
        assert_eq!(state.on_show(), None, "not again once loaded");
        assert!(
            state.session().is_none(),
            "no session, so no cluster was contacted"
        );
    }

    #[test]
    fn keys_do_nothing_until_the_config_is_loaded() {
        let mut state = KubeState::default();
        assert_eq!(
            state.handle_key(key(KeyCode::Enter)),
            PageKey::Ignored,
            "not loaded"
        );
        state.on_show();
        assert_eq!(
            state.handle_key(key(KeyCode::Enter)),
            PageKey::Ignored,
            "loading"
        );
    }

    #[test]
    fn enter_on_a_context_connects_to_exactly_that_context() {
        let mut state = loaded(true);
        state.handle_key(key(KeyCode::Char('j')));
        assert_eq!(
            command(state.handle_key(key(KeyCode::Enter))),
            KubeCommand::Connect {
                context: "prod".to_owned()
            },
            "the selected context, not the kubeconfig's current one"
        );
        assert_eq!(
            state.session().map(super::Session::context),
            Some("prod"),
            "session opened"
        );
    }

    #[test]
    fn contexts_can_be_changed_copied_and_deleted() {
        let mut state = KubeState::default();
        let dev = context("dev", Some("web"));
        state.apply_config(vec![dev.clone()], None, Vec::new(), true);
        for (letter, copy) in [('r', false), ('c', true)] {
            assert_eq!(
                state.handle_key(key(KeyCode::Char(letter))),
                PageKey::Form(FormKind::Context {
                    context: Box::new(dev.clone()),
                    copy
                })
            );
        }
        assert_eq!(state.handle_key(key(KeyCode::Char('d'))), PageKey::Handled);
        assert_eq!(
            state.handle_key(key(KeyCode::Char('y'))),
            PageKey::Command(Command::Kube(KubeCommand::DeleteContext {
                context: "dev".to_owned()
            })),
            "only after a yes"
        );
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(state.handle_key(ctrl_c), PageKey::Ignored, "still quits");
    }

    #[test]
    fn without_kubectl_a_context_cannot_be_opened() {
        let mut state = loaded(false);
        assert!(
            matches!(state.handle_key(key(KeyCode::Enter)), PageKey::Refused(_)),
            "refused, with the reason"
        );
        assert!(state.session().is_none(), "no session");
    }

    #[test]
    fn r_capital_rereads_the_config() {
        let mut state = loaded(true);
        assert_eq!(
            command(state.handle_key(key(KeyCode::Char('R')))),
            KubeCommand::LoadConfig,
            "refresh reloads the kubeconfig"
        );
    }

    #[test]
    fn connecting_prefers_the_contexts_default_namespace_then_default_then_all() {
        let mut state = loaded(true);
        state.handle_key(key(KeyCode::Enter));
        let list = state.apply_namespaces("dev", Ok(namespaces(&["default", "apps"])));
        assert_eq!(
            list,
            Some(Command::Kube(KubeCommand::List(KubeQuery {
                context: "dev".to_owned(),
                namespace: Some("apps".to_owned()),
                kind: ResourceKind::Pod,
            }))),
            "the context's own default namespace"
        );

        let mut state = loaded(true);
        state.handle_key(key(KeyCode::Char('j')));
        state.handle_key(key(KeyCode::Enter));
        let list = state.apply_namespaces("prod", Ok(namespaces(&["default", "kube-system"])));
        assert!(
            matches!(&list, Some(Command::Kube(KubeCommand::List(query))) if query.namespace.as_deref() == Some("default")),
            "falls back to \"default\": {list:?}"
        );

        let mut state = loaded(true);
        state.handle_key(key(KeyCode::Char('j')));
        state.handle_key(key(KeyCode::Enter));
        let list = state.apply_namespaces("prod", Ok(namespaces(&["only-this"])));
        assert!(
            matches!(&list, Some(Command::Kube(KubeCommand::List(query))) if query.namespace.is_none()),
            "otherwise all namespaces: {list:?}"
        );
    }

    #[test]
    fn a_context_that_cannot_be_reached_shows_why_and_can_be_left() {
        let mut state = loaded(true);
        state.handle_key(key(KeyCode::Enter));
        let none = state.apply_namespaces("dev", Err("connection refused".to_owned()));
        assert_eq!(none, None, "nothing more to ask");
        assert_eq!(
            state.session().map(|open| open.items().clone()),
            Some(Loadable::Failed("connection refused".to_owned())),
            "the reason is kept"
        );
        state.handle_key(key(KeyCode::Char('b')));
        assert!(state.session().is_none(), "b goes back to the contexts");
    }

    #[test]
    fn answers_for_something_no_longer_shown_are_dropped() {
        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        let outdated = KubeQuery {
            context: "dev".to_owned(),
            namespace: Some("other".to_owned()),
            kind: ResourceKind::Pod,
        };
        state.apply_items(
            &outdated,
            Ok(KubeItems::Pods(vec![pod("other", "intruder")])),
        );
        let Some(Loadable::Ready(KubeItems::Pods(pods))) =
            state.session().map(|open| open.items().clone())
        else {
            panic!("expected pods");
        };
        assert_eq!(
            pods[0].name, "web-1",
            "the outdated answer did not replace the current one"
        );

        // And an answer arriving after leaving the session is ignored without a panic.
        state.handle_key(key(KeyCode::Char('b')));
        state.apply_items(&outdated, Ok(KubeItems::Pods(Vec::new())));
        state.apply_namespaces("dev", Ok(Vec::new()));
        assert!(state.session().is_none(), "still out");
    }

    #[test]
    fn brackets_cycle_the_kinds_and_clear_the_old_objects() {
        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        let list = command(state.handle_key(key(KeyCode::Char(']'))));
        assert_eq!(
            list,
            KubeCommand::List(KubeQuery {
                context: "dev".to_owned(),
                namespace: Some("apps".to_owned()),
                kind: ResourceKind::Deployment,
            }),
            "next kind, same namespace"
        );
        assert_eq!(
            state.session().map(|open| open.items().clone()),
            Some(Loadable::Loading),
            "pods are not shown under the deployments title"
        );
        let back = command(state.handle_key(key(KeyCode::Char('['))));
        assert!(
            matches!(back, KubeCommand::List(query) if query.kind == ResourceKind::Pod),
            "previous"
        );
        let wrapped = command(state.handle_key(key(KeyCode::Char('['))));
        assert!(
            matches!(wrapped, KubeCommand::List(query) if query.kind == ResourceKind::Namespace),
            "wraps to the last kind"
        );
    }

    #[test]
    fn a_toggles_all_namespaces_and_remembers_the_one_it_left() {
        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        let all = command(state.handle_key(key(KeyCode::Char('a'))));
        assert!(
            matches!(all, KubeCommand::List(query) if query.namespace.is_none()),
            "all namespaces"
        );
        let back = command(state.handle_key(key(KeyCode::Char('a'))));
        assert!(
            matches!(back, KubeCommand::List(query) if query.namespace.as_deref() == Some("apps")),
            "back to the one it left"
        );
    }

    #[test]
    fn enter_on_a_namespace_selects_it_and_shows_its_pods() {
        let mut state = connected(KubeItems::Namespaces(namespaces(&["apps", "default"])));
        let list = command(state.handle_key(key(KeyCode::Enter)));
        assert_eq!(
            list,
            KubeCommand::List(KubeQuery {
                context: "dev".to_owned(),
                namespace: Some("apps".to_owned()),
                kind: ResourceKind::Pod,
            }),
            "the first namespace, listing pods"
        );
    }

    #[test]
    fn enter_on_a_pod_opens_its_logs_keyed_by_what_was_asked() {
        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        let PageKey::Text {
            id,
            name,
            label,
            command,
        } = state.handle_key(key(KeyCode::Enter))
        else {
            panic!("expected a text view");
        };
        assert_eq!(
            (name.as_str(), label),
            ("web-1", "Logs"),
            "title and tab label"
        );
        assert_eq!(
            id, "logs:dev/apps/web-1",
            "key names context, namespace and pod"
        );
        assert_eq!(
            command,
            Command::Kube(KubeCommand::Text {
                context: "dev".to_owned(),
                object: KubeObject {
                    kind: ResourceKind::Pod,
                    namespace: Some("apps".to_owned()),
                    name: "web-1".to_owned(),
                },
                view: TextView::Logs(LogSource::default()),
                key: id,
            }),
            "asks for the pod in its own namespace"
        );
    }

    #[test]
    fn t_opens_a_shell_in_a_pod_and_in_nothing_else() {
        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        let PageKey::Command(Command::Local(Local::PodShell { args, name })) =
            state.handle_key(key(KeyCode::Char('t')))
        else {
            panic!("expected a shell");
        };
        assert_eq!(name, "web-1", "the pod");
        assert_eq!(
            args.get(..3),
            Some(
                [
                    "--context=dev".to_owned(),
                    "--namespace=apps".to_owned(),
                    "exec".to_owned()
                ]
                .as_slice()
            ),
            "in its own place"
        );
        // With several containers it asks which; the default one is on top.
        let mut two = pod("apps", "web-1");
        two.containers = vec!["app".to_owned(), "log".to_owned()];
        let mut state = connected(KubeItems::Pods(vec![two]));
        let PageKey::Pick(picker) = state.handle_key(key(KeyCode::Char('t'))) else {
            panic!("expected a question");
        };
        let shells: Vec<_> = picker
            .visible()
            .iter()
            .filter_map(|item| match &item.choice {
                Choice::Run(Command::Local(Local::PodShell { args, name })) => {
                    Some((item.label.clone(), args.get(6).cloned(), name.clone()))
                }
                _ => None,
            })
            .collect();
        let shell = |name: &str| {
            (
                name.to_owned(),
                Some(format!("--container={name}")),
                format!("web-1 ({name})"),
            )
        };
        assert_eq!(shells, [shell("app"), shell("log")], "one for each");

        let mut state = connected(KubeItems::Namespaces(namespaces(&["apps"])));
        assert!(
            matches!(
                state.handle_key(key(KeyCode::Char('t'))),
                PageKey::Refused(_)
            ),
            "a namespace has none"
        );
    }

    #[test]
    fn o_offers_each_containers_logs_now_and_before_the_last_restart() {
        let offered = |pod: Pod| {
            let mut state = connected(KubeItems::Pods(vec![pod]));
            let PageKey::Pick(picker) = state.handle_key(key(KeyCode::Char('o'))) else {
                panic!("expected a question");
            };
            let found: Vec<_> = picker
                .visible()
                .iter()
                .filter_map(|item| match &item.choice {
                    Choice::Text {
                        id, name, command, ..
                    } => match &**command {
                        Command::Kube(KubeCommand::Text {
                            view: TextView::Logs(source),
                            key,
                            ..
                        }) if id == key => Some((id.clone(), name.clone(), source.clone())),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            found
        };
        let source = |container: Option<&str>, previous| LogSource {
            container: container.map(str::to_owned),
            previous,
        };
        let one = offered(pod("apps", "web-1"));
        assert_eq!(
            one.iter()
                .map(|(.., from)| from.clone())
                .collect::<Vec<_>>(),
            [source(None, false), source(None, true)],
            "nothing to choose but when"
        );
        let mut two = pod("apps", "web-1");
        two.containers = vec!["app".to_owned(), "log".to_owned()];
        let two = offered(two);
        assert_eq!(two.len(), 6, "all of them and each, now and before");
        assert_eq!(
            two.last(),
            Some(&(
                "old-logs:dev/apps/web-1 (log)".to_owned(),
                "web-1 (log)".to_owned(),
                source(Some("log"), true)
            )),
            "the viewer names the container"
        );

        let mut state = connected(KubeItems::Namespaces(namespaces(&["apps"])));
        let answer = state.handle_key(key(KeyCode::Char('o')));
        assert!(
            matches!(answer, PageKey::Refused(_)),
            "a namespace has none"
        );
    }

    #[test]
    fn e_edits_an_object_and_offers_what_was_not_saved() {
        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        let PageKey::Command(Command::Kube(KubeCommand::Source { refresh, object })) =
            state.handle_key(key(KeyCode::Char('e')))
        else {
            panic!("expected to read it from the cluster");
        };
        assert_eq!(object.name, "web-1");
        let left = EditFor::Object {
            refresh,
            object,
            yaml: "mine".to_owned(),
        };
        state.keep_unsaved(left.clone());
        let PageKey::Pick(picker) = state.handle_key(key(KeyCode::Char('e'))) else {
            panic!("expected a question");
        };
        assert_eq!(
            picker.visible().first().map(|item| &item.choice),
            Some(&Choice::Run(Command::Local(Local::Edit(left))))
        );
        state.forget_unsaved();
        assert!(matches!(
            state.handle_key(key(KeyCode::Char('e'))),
            PageKey::Command(_)
        ));
    }

    #[test]
    fn i_describes_and_y_shows_yaml_for_any_object_and_uses_its_own_namespace() {
        let mut state = connected(KubeItems::Pods(vec![pod("kube-system", "dns")]));
        // Listing all namespaces must not make a pod's text come from the wrong namespace.
        state.handle_key(key(KeyCode::Char('a')));
        let query = state.session().expect("session").query();
        state.apply_items(&query, Ok(KubeItems::Pods(vec![pod("kube-system", "dns")])));
        let PageKey::Text { command, label, .. } = state.handle_key(key(KeyCode::Char('y'))) else {
            panic!("expected a text view");
        };
        assert_eq!(label, "YAML", "label");
        assert!(
            matches!(&command, Command::Kube(KubeCommand::Text { object, view: TextView::Yaml, .. }) if object.namespace.as_deref() == Some("kube-system")),
            "{command:?}"
        );
        let PageKey::Text { label, .. } = state.handle_key(key(KeyCode::Char('i'))) else {
            panic!("expected a text view");
        };
        assert_eq!(label, "Describe", "i describes");
    }

    #[test]
    fn deleting_asks_first_and_names_the_selected_object_in_its_own_namespace() {
        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        assert_eq!(
            state.handle_key(key(KeyCode::Char('d'))),
            PageKey::Handled,
            "asks"
        );
        assert!(
            matches!(
                state.session().map(|open| open.list().mode().clone()),
                Some(Mode::ConfirmRemove { .. })
            ),
            "prompt open"
        );
        let expected = KubeCommand::Delete {
            refresh: state.session().expect("session").query(),
            object: KubeObject {
                kind: ResourceKind::Pod,
                namespace: Some("apps".to_owned()),
                name: "web-1".to_owned(),
            },
        };
        assert_eq!(
            command(state.handle_key(key(KeyCode::Char('y')))),
            expected,
            "y confirms"
        );
    }

    #[test]
    fn nodes_cannot_be_deleted_and_cancelling_deletes_nothing() {
        let node = Node {
            name: "n1".to_owned(),
            ready: true,
            health: Health::Ok,
            roles: "control-plane".to_owned(),
            version: "v1.31".to_owned(),
            created: String::new(),
        };
        let mut state = connected(KubeItems::Nodes(vec![node]));
        state.handle_key(key(KeyCode::Char('d')));
        assert_eq!(
            state.session().map(|open| open.list().mode().clone()),
            Some(Mode::Browsing),
            "no prompt for a node"
        );

        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        state.handle_key(key(KeyCode::Char('d')));
        assert_eq!(
            state.handle_key(key(KeyCode::Char('n'))),
            PageKey::Handled,
            "n cancels"
        );
    }

    #[test]
    fn system_namespaces_are_never_offered_for_deletion() {
        let mut state = connected(KubeItems::Namespaces(namespaces(&[
            "default",
            "kube-system",
            "kube-public",
            "apps",
        ])));
        // Sorted: apps, default, kube-public, kube-system.
        for protected in 1..4 {
            state.handle_key(key(KeyCode::Char('g')));
            for _ in 0..protected {
                state.handle_key(key(KeyCode::Char('j')));
            }
            state.handle_key(key(KeyCode::Char('d')));
            assert_eq!(
                state.session().map(|open| open.list().mode().clone()),
                Some(Mode::Browsing),
                "row {protected} must not be deletable"
            );
        }
        state.handle_key(key(KeyCode::Char('g')));
        state.handle_key(key(KeyCode::Char('d')));
        assert!(
            matches!(
                state.session().map(|open| open.list().mode().clone()),
                Some(Mode::ConfirmRemove { .. })
            ),
            "an ordinary namespace can be deleted after confirming"
        );
    }

    #[test]
    fn plus_and_minus_scale_a_deployment_by_one_and_stop_at_zero() {
        let mut state = connected(KubeItems::Deployments(vec![deployment("apps", "web", 2)]));
        let up = command(state.handle_key(key(KeyCode::Char('+'))));
        assert!(
            matches!(up, KubeCommand::Scale { replicas: 3, .. }),
            "{up:?}"
        );
        let down = command(state.handle_key(key(KeyCode::Char('-'))));
        assert!(
            matches!(down, KubeCommand::Scale { replicas: 1, .. }),
            "{down:?}"
        );

        let mut state = connected(KubeItems::Deployments(vec![deployment("apps", "web", 0)]));
        assert_eq!(
            state.handle_key(key(KeyCode::Char('-'))),
            PageKey::Handled,
            "cannot go below zero"
        );

        let mut state = connected(KubeItems::Pods(vec![pod("apps", "web-1")]));
        assert_eq!(
            state.handle_key(key(KeyCode::Char('+'))),
            PageKey::Handled,
            "pods do not scale"
        );
    }

    #[test]
    fn r_restarts_deployments_only() {
        let mut state = connected(KubeItems::Deployments(vec![deployment("apps", "web", 1)]));
        assert!(matches!(
            command(state.handle_key(key(KeyCode::Char('r')))),
            KubeCommand::Restart { .. }
        ));
        let service = Service {
            name: "web".to_owned(),
            namespace: "apps".to_owned(),
            kind: "ClusterIP".to_owned(),
            cluster_ip: "10.0.0.1".to_owned(),
            external: String::new(),
            ports: "80/TCP".to_owned(),
            created: String::new(),
        };
        let mut state = connected(KubeItems::Services(vec![service]));
        assert_eq!(
            state.handle_key(key(KeyCode::Char('r'))),
            PageKey::Handled,
            "services do not restart"
        );
    }

    #[test]
    fn the_filter_matches_namespaces_and_ids_are_namespaced() {
        let mut state = connected(KubeItems::Pods(vec![
            pod("apps", "web"),
            pod("other", "web"),
        ]));
        state.handle_key(key(KeyCode::Char('/')));
        for typed in "other".chars() {
            state.handle_key(key(KeyCode::Char(typed)));
        }
        let Some(session) = state.session() else {
            panic!("session");
        };
        let Loadable::Ready(KubeItems::Pods(pods)) = session.items() else {
            panic!("pods");
        };
        assert_eq!(session.list().visible(pods).len(), 1, "namespace matches");
        let ids: Vec<String> = pods
            .iter()
            .map(|found| Row::id(found).into_owned())
            .collect();
        assert_eq!(
            ids,
            ["apps/web", "other/web"],
            "same name in two namespaces stays distinguishable"
        );
    }

    #[test]
    fn config_exposes_what_the_page_needs_to_explain_itself() {
        let state = loaded(false);
        assert!(
            matches!(state.config(), Config::Loaded { kubectl_installed: false, contexts, .. } if contexts.len() == 2),
            "{:?}",
            state.config()
        );
    }
}
