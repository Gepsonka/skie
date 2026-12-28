//! Managing what the Kubernetes page lists: inspect (YAML / describe / logs), delete, scale,
//! restart, create and delete namespaces, and apply arbitrary manifests.
//!
//! Same safety rules as the rest of the page: every call pins the context the user picked and
//! the object's own namespace, destructive actions need a second click, and applying needs a
//! namespace chosen in the UI.

use crate::ui::Clickable as _;
use std::{collections::BTreeMap, sync::Arc};

use gpui::{ClickEvent, Context, Div, Entity, FontWeight, Stateful, Window, div, prelude::*};
use gpui_component::input::Input;
use skie_kube::{
    Kubectl, LogSource, ResourceKind, Runner, Target, kubectl::shell_args, portforward, resources,
};
use skie_terminal::{Program, Source, TerminalView};

use super::{KubeView, health, list_or_state, now_unix};
use crate::{
    theme,
    ui::{
        Kind, W, badge, button, card, cell, code_block, eid, empty, table, table_header, table_row,
        terminal, terminal_palette, text_area, text_cell,
    },
};

/// How many log lines the inspector fetches.
const LOG_LINES: u32 = 500;

/// Runs the real `kubectl`, or a stand-in under test.
#[derive(Clone)]
pub struct DynRunner(pub Arc<dyn Runner>);

impl Runner for DynRunner {
    fn run(&self, args: &[String], stdin: Option<&str>) -> skie_kube::Result<String> {
        self.0.run(args, stdin)
    }
}

#[cfg(test)]
pub struct KubectlOverride(pub Arc<dyn Runner>);
#[cfg(test)]
impl gpui::Global for KubectlOverride {}
/// Stands in for the `kubectl` program where that is started directly. It is a shell script.
#[cfg(all(test, unix))]
pub struct KubectlBinary(pub std::path::PathBuf);
#[cfg(all(test, unix))]
impl gpui::Global for KubectlBinary {}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Yaml,
    Describe,
    Logs,
    /// A shell in a pod.
    Terminal,
    /// A secret's YAML with its values.
    Values,
}

impl View {
    const fn label(self) -> &'static str {
        match self {
            Self::Yaml => "YAML",
            Self::Describe => "Describe",
            Self::Logs => "Logs",
            Self::Terminal => "Terminal",
            Self::Values => "Show values",
        }
    }
}

/// The object whose details are open.
pub struct Inspect {
    pub kind: ResourceKind,
    pub name: String,
    pub namespace: Option<String>,
    pub view: View,
    /// `None` while loading.
    pub text: Option<Result<String, String>>,
    /// The YAML is being edited, in [`KubeView::object_yaml`].
    pub editing: bool,
    /// The containers of a pod with several, which its terminal and logs let the user choose from.
    pub containers: Vec<String>,
    /// The one the terminal is in. Empty leaves it to kubectl.
    pub container: String,
    /// Which of the pod's logs to show.
    pub logs: LogSource,
    /// By container. They stay open while the other views of the object are shown.
    pub terminals: BTreeMap<String, Entity<TerminalView>>,
}

#[derive(Default)]
pub struct ApplyState {
    pub namespace: Option<String>,
    /// First click on Apply arms it; the second applies.
    pub armed: bool,
    pub running: bool,
    pub result: Option<Result<String, String>>,
}

fn key(kind: ResourceKind, ns: &str, name: &str) -> String {
    format!("{}:{ns}/{name}", kind.kubectl())
}

impl KubeView {
    pub(super) fn runner(cx: &Context<'_, Self>) -> DynRunner {
        #[cfg(test)]
        if let Some(o) = cx.try_global::<KubectlOverride>() {
            return DynRunner(Arc::clone(&o.0));
        }
        let _ = cx;
        DynRunner(Arc::new(skie_kube::kubectl::SystemRunner))
    }

    pub(super) fn kubectl_installed(cx: &Context<'_, Self>) -> bool {
        #[cfg(test)]
        if cx.has_global::<KubectlOverride>() {
            return true;
        }
        let _ = cx;
        Kubectl::is_installed()
    }

    // ---- inspector ----------------------------------------------------------------------

    pub(super) fn open_inspect(
        &mut self,
        kind: ResourceKind,
        name: String,
        namespace: Option<String>,
        view: View,
        cx: &mut Context<'_, Self>,
    ) {
        let containers = match &self.pods {
            Some(Ok(pods)) if kind == ResourceKind::Pod => pods
                .iter()
                .find(|p| p.name == name && Some(&p.namespace) == namespace.as_ref())
                .map(|p| p.containers.clone())
                .filter(|all| all.len() > 1)
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        self.inspect = Some(Inspect {
            kind,
            name,
            namespace,
            view,
            text: None,
            editing: false,
            container: containers.first().cloned().unwrap_or_default(),
            containers,
            logs: LogSource::default(),
            terminals: BTreeMap::new(),
        });
        self.armed = None;
        self.fetch_inspect(cx);
        cx.notify();
    }

    fn set_inspect_view(&mut self, view: View, cx: &mut Context<'_, Self>) {
        if let Some(i) = &mut self.inspect {
            i.view = view;
            i.text = None;
        }
        if view == View::Terminal {
            self.open_pod_shell(cx);
        } else {
            self.fetch_inspect(cx);
        }
        cx.notify();
    }

    /// Shows a shell in another container of the pod.
    fn choose_container(&mut self, container: String, cx: &mut Context<'_, Self>) {
        if let Some(i) = &mut self.inspect {
            i.container = container;
            i.text = None;
        }
        self.open_pod_shell(cx);
        cx.notify();
    }

    /// Lets the user edit the YAML that is shown.
    fn edit_object(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(i) = &mut self.inspect else {
            return;
        };
        let Some(Ok(shown)) = &i.text else {
            return;
        };
        let yaml = skie_kube::edit::editable(shown);
        i.editing = true;
        self.notice = None;
        self.object_yaml.update(cx, |s, cx| {
            s.set_value(yaml, window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Back to the YAML as it is in the cluster.
    fn stop_editing(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(i) = &mut self.inspect {
            i.editing = false;
            i.text = None;
        }
        self.fetch_inspect(cx);
        cx.notify();
    }

    fn save_object(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(ctx), Some(i)) = (self.context.clone(), &self.inspect) else {
            return;
        };
        let (kind, name, ns) = (i.kind, i.name.clone(), i.namespace.clone());
        let yaml = self.object_yaml.read(cx).value().to_string();
        // If the cluster does not take it, the text stays as it is and the notice says why.
        self.act(
            cx,
            move |k| k.replace(&Target::new(ctx, ns)?, kind, &name, &yaml),
            Self::stop_editing,
        );
    }

    fn choose_logs(&mut self, logs: LogSource, cx: &mut Context<'_, Self>) {
        if let Some(i) = &mut self.inspect {
            i.logs = logs;
            i.text = None;
        }
        self.fetch_inspect(cx);
        cx.notify();
    }

    /// Opens a shell in the pod's chosen container, unless there is one already.
    fn open_pod_shell(&mut self, cx: &mut Context<'_, Self>) {
        let (Some(ctx), Some(i)) = (self.context.clone(), &mut self.inspect) else {
            return;
        };
        if i.terminals.contains_key(&i.container) {
            return;
        }
        let container = Some(i.container.as_str()).filter(|name| !name.is_empty());
        let program = Target::new(ctx, i.namespace.clone())
            .and_then(|target| shell_args(&target, &i.name, container))
            .and_then(|args| {
                let path = Self::kubectl_binary(cx).ok_or(skie_kube::Error::KubectlNotFound)?;
                Ok(Program { path, args })
            });
        match program {
            Ok(program) => {
                let terminal = cx
                    .new(|cx| TerminalView::new(Source::Program(program), terminal_palette(), cx));
                i.terminals.insert(i.container.clone(), terminal);
            }
            Err(e) => i.text = Some(Err(e.to_string())),
        }
    }

    #[cfg(all(test, unix))]
    pub fn pod_shell(&self) -> Option<Entity<TerminalView>> {
        let i = self.inspect.as_ref()?;
        i.terminals.get(&i.container).cloned()
    }

    /// The program itself, for what a [`Runner`] cannot do.
    fn kubectl_binary(cx: &gpui::App) -> Option<std::path::PathBuf> {
        #[cfg(all(test, unix))]
        if let Some(binary) = cx.try_global::<KubectlBinary>() {
            return Some(binary.0.clone());
        }
        let _ = cx;
        skie_kube::kubectl::find_kubectl()
    }

    fn close_inspect(&mut self, cx: &mut Context<'_, Self>) {
        self.inspect = None;
        self.armed = None;
        cx.notify();
    }

    fn fetch_inspect(&self, cx: &Context<'_, Self>) {
        let (Some(ctx), Some(i)) = (self.context.clone(), &self.inspect) else {
            return;
        };
        let (kind, name, ns, view) = (i.kind, i.name.clone(), i.namespace.clone(), i.view);
        let (n2, ns2) = (name.clone(), ns.clone());
        let logs = i.logs.clone();
        let asked = logs.clone();
        self.spawn_kube(
            cx,
            move |k| {
                let target = Target::new(ctx, ns)?;
                match view {
                    View::Yaml => k.yaml(&target, kind, &name),
                    View::Describe => k.describe(&target, kind, &name),
                    View::Logs => k.logs(&target, kind, &name, LOG_LINES, &logs),
                    // This one has no text.
                    View::Terminal => Ok(String::new()),
                    View::Values => k.full_yaml(&target, kind, &name),
                }
            },
            move |this, r, _| {
                // Drop answers for something the user has since navigated away from.
                if let Some(i) = &mut this.inspect
                    && i.kind == kind
                    && i.name == n2
                    && i.namespace == ns2
                    && i.view == view
                    && i.logs == asked
                {
                    i.text = Some(r);
                }
            },
        );
    }

    // ---- actions ------------------------------------------------------------------------

    /// Runs a mutation, reports its output, then reloads the lists.
    fn act(
        &mut self,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(Kubectl<DynRunner>) -> skie_kube::Result<String> + Send + 'static,
        after: impl FnOnce(&mut Self, &mut Context<'_, Self>) + 'static,
    ) {
        if self.acting || self.context.is_none() {
            return;
        }
        self.acting = true;
        self.armed = None;
        self.notice = None;
        self.spawn_kube(cx, work, move |this, r, cx| {
            this.acting = false;
            let ok = r.is_ok();
            this.notice = Some(r.map(|out| out.trim().to_owned()));
            if ok {
                after(this, cx);
            }
            this.clear_lists();
            this.refresh(cx);
        });
        cx.notify();
    }

    /// Delete needs two clicks: the first arms, the second sends.
    pub(super) fn delete(
        &mut self,
        kind: ResourceKind,
        name: String,
        ns: Option<String>,
        cx: &mut Context<'_, Self>,
    ) {
        let armed_key = key(kind, ns.as_deref().unwrap_or(""), &name);
        if self.armed.as_deref() != Some(armed_key.as_str()) {
            self.armed = Some(armed_key);
            cx.notify();
            return;
        }
        let Some(ctx) = self.context.clone() else {
            return;
        };
        let was_open = self
            .inspect
            .as_ref()
            .is_some_and(|i| i.kind == kind && i.name == name);
        self.act(
            cx,
            move |k| match kind {
                ResourceKind::Namespace => k.delete_namespace(&ctx, &name),
                _ => k.delete(&Target::new(ctx, ns)?, kind, &name),
            },
            move |this, _| {
                if was_open {
                    this.inspect = None;
                }
            },
        );
    }

    pub(super) fn scale(
        &mut self,
        name: String,
        ns: String,
        replicas: u32,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(ctx) = self.context.clone() else {
            return;
        };
        self.act(
            cx,
            move |k| k.scale(&Target::new(ctx, Some(ns))?, &name, replicas),
            |_, _| {},
        );
    }

    pub(super) fn restart(&mut self, name: String, ns: String, cx: &mut Context<'_, Self>) {
        let Some(ctx) = self.context.clone() else {
            return;
        };
        self.act(
            cx,
            move |k| k.restart(&Target::new(ctx, Some(ns))?, &name),
            |_, _| {},
        );
    }

    pub(super) fn create_namespace(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(ctx), name) = (
            self.context.clone(),
            self.new_ns.read(cx).value().trim().to_owned(),
        ) else {
            return;
        };
        self.new_ns.update(cx, |s, cx| s.set_value("", window, cx));
        self.act(cx, move |k| k.create_namespace(&ctx, &name), |_, _| {});
    }

    // ---- port forwarding ----------------------------------------------------------------

    /// Forwards `remote` of a service or pod to a local port and records it.
    pub(super) fn start_forward(
        &mut self,
        kind: ResourceKind,
        name: String,
        ns: String,
        remote: u16,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(ctx) = self.context.clone() else {
            return;
        };
        if self
            .forwards
            .read(cx)
            .list()
            .iter()
            .any(|f| f.kind == kind && f.name == name && f.namespace == ns && f.remote == remote)
        {
            return;
        }
        let id = self.forwards.update(cx, |f, _| f.next_id());
        let bin = Self::kubectl_binary(cx);
        self.notice = None;
        let (n2, ns2) = (name.clone(), ns.clone());
        self.spawn_kube(
            cx,
            move |_| {
                let bin = bin.ok_or(skie_kube::Error::KubectlNotFound)?;
                let target = Target::new(ctx, Some(ns))?;
                portforward::spawn(
                    &bin,
                    id,
                    &target,
                    kind,
                    &name,
                    remote,
                    portforward::suggested_local(remote),
                )
            },
            move |this, r, cx| match r {
                Ok((forward, child)) => {
                    this.notice = Some(Ok(format!(
                        "Forwarding {} → {}",
                        forward.label(),
                        forward.url()
                    )));
                    this.forwards.update(cx, |f, _| f.add(forward, child));
                }
                Err(e) => {
                    this.notice = Some(Err(format!("Could not forward {kind:?} {ns2}/{n2}: {e}")));
                }
            },
        );
        cx.notify();
    }

    /// The text the inspector shows.
    #[cfg(test)]
    pub fn inspected(&self) -> Option<String> {
        self.inspect.as_ref()?.text.clone()?.ok()
    }

    /// How many port-forwards are running.
    #[cfg(all(test, unix))]
    pub fn forward_count(&self, cx: &gpui::App) -> usize {
        self.forwards.read(cx).list().len()
    }

    pub(super) fn forward_strip(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let list = self.forwards.read(cx).list();
        if list.is_empty() {
            return None;
        }
        Some(
            card()
                .flex_none()
                .gap_1p5()
                .children(list.into_iter().map(|f| {
                    let (id, url) = (f.id, f.url());
                    let open_url = url.clone();
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(badge("forwarding", theme::green()))
                                .child(div().text_sm().child(format!(
                                    "{}/{} · {}",
                                    f.namespace,
                                    f.label(),
                                    url
                                ))),
                        )
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    button(
                                        format!("kube-fwd-open-{id}"),
                                        "Open",
                                        Kind::Primary,
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |_, _: &ClickEvent, _, _| {
                                            crate::ui::open_url(&open_url);
                                        },
                                    )),
                                )
                                .child(
                                    button(
                                        format!("kube-fwd-stop-{id}"),
                                        "Stop",
                                        Kind::Subtle,
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, _, cx| {
                                            this.forwards.update(cx, |f, _| f.stop(id));
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                })),
        )
    }

    // ---- apply YAML ---------------------------------------------------------------------

    pub(super) fn choose_apply_namespace(&mut self, ns: String, cx: &mut Context<'_, Self>) {
        self.apply.namespace = Some(ns);
        self.apply.armed = false;
        self.apply.result = None;
        cx.notify();
    }

    pub(super) fn apply_manifest(&mut self, dry_run: bool, cx: &mut Context<'_, Self>) {
        let (Some(ctx), Some(ns)) = (self.context.clone(), self.apply.namespace.clone()) else {
            return;
        };
        let yaml = self.manifest.read(cx).value().to_string();
        if self.apply.running || yaml.trim().is_empty() {
            return;
        }
        if !dry_run && !self.apply.armed {
            self.apply.armed = true;
            cx.notify();
            return;
        }
        self.apply.armed = false;
        self.apply.running = true;
        self.apply.result = None;
        self.spawn_kube(
            cx,
            move |k| k.apply(&Target::new(ctx, Some(ns))?, &yaml, dry_run),
            move |this, r, cx| {
                this.apply.running = false;
                let ok = r.is_ok();
                this.apply.result = Some(r.map(|out| {
                    if dry_run {
                        format!("Dry run passed (nothing was changed):\n{out}")
                    } else {
                        out
                    }
                }));
                if ok && !dry_run {
                    this.pods = None;
                    this.deployments = None;
                    this.services = None;
                    this.refresh(cx);
                }
            },
        );
        cx.notify();
    }

    // ---- row pieces ---------------------------------------------------------------------

    /// A name that opens the inspector.
    pub(super) fn name_link(
        w: W,
        kind: ResourceKind,
        name: &str,
        ns: &str,
        cx: &Context<'_, Self>,
    ) -> Div {
        let id = format!("kube-open-{}-{name}", kind.kubectl());
        let selector = id.clone();
        let (n, ns) = (name.to_owned(), ns.to_owned());
        cell(
            w,
            div()
                .id(eid(id))
                .debug_selector(move || selector)
                .truncate()
                .clickable()
                .text_color(theme::accent_text())
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let ns = (!ns.is_empty()).then(|| ns.clone());
                    this.open_inspect(kind, n.clone(), ns, View::Yaml, cx);
                }))
                .child(name.to_owned()),
        )
    }

    pub(super) fn delete_button(
        &self,
        kind: ResourceKind,
        name: &str,
        ns: &str,
        cx: &Context<'_, Self>,
    ) -> Stateful<Div> {
        let armed = self.armed.as_deref() == Some(key(kind, ns, name).as_str());
        let (n, ns2) = (name.to_owned(), ns.to_owned());
        button(
            format!("kube-delete-{}-{name}", kind.kubectl()),
            if armed { "Sure?" } else { "Delete" },
            Kind::Danger,
            self.acting,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            let ns = (!ns2.is_empty()).then(|| ns2.clone());
            this.delete(kind, n.clone(), ns, cx);
        }))
    }

    pub(super) fn logs_button(
        kind: ResourceKind,
        name: &str,
        ns: &str,
        cx: &Context<'_, Self>,
    ) -> Stateful<Div> {
        let (n, ns) = (name.to_owned(), ns.to_owned());
        button(format!("kube-logs-{name}"), "Logs", Kind::Subtle, false).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.open_inspect(kind, n.clone(), Some(ns.clone()), View::Logs, cx);
            },
        ))
    }

    pub(super) fn deployment_actions(
        &self,
        name: &str,
        ns: &str,
        desired: u32,
        cx: &Context<'_, Self>,
    ) -> Div {
        let (n1, ns1) = (name.to_owned(), ns.to_owned());
        let (n2, ns2) = (name.to_owned(), ns.to_owned());
        let (n3, ns3) = (name.to_owned(), ns.to_owned());
        div()
            .flex()
            .gap_1p5()
            .child(
                button(
                    format!("kube-scale-down-{name}"),
                    "−",
                    Kind::Subtle,
                    self.acting || desired == 0,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.scale(n1.clone(), ns1.clone(), desired.saturating_sub(1), cx);
                })),
            )
            .child(
                button(
                    format!("kube-scale-up-{name}"),
                    "+",
                    Kind::Subtle,
                    self.acting,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.scale(n2.clone(), ns2.clone(), desired + 1, cx);
                })),
            )
            .child(
                button(
                    format!("kube-restart-{name}"),
                    "Restart",
                    Kind::Subtle,
                    self.acting,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.restart(n3.clone(), ns3.clone(), cx);
                })),
            )
            .child(self.delete_button(ResourceKind::Deployment, name, ns, cx))
    }

    // ---- panels -------------------------------------------------------------------------

    pub(super) fn inspect_panel(&self, cx: &Context<'_, Self>) -> Div {
        let Some(i) = &self.inspect else {
            return div();
        };
        let title = i.namespace.as_ref().map_or_else(
            || format!("{} {}", i.kind.label(), i.name),
            |ns| format!("{} {ns}/{}", i.kind.label(), i.name),
        );
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        button("kube-inspect-back", "← Back", Kind::Subtle, i.editing).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.close_inspect(cx)),
                        ),
                    )
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title)),
            )
            .child(if i.editing {
                self.edit_buttons(cx)
            } else {
                self.inspect_buttons(i, cx)
            });
        let shell = i
            .terminals
            .get(&i.container)
            .filter(|_| i.view == View::Terminal);
        let body = match &i.text {
            _ if i.editing => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_2()
                .child(
                    text_area("kube-edit-yaml", &self.object_yaml)
                        .flex_1()
                        .min_h_0(),
                )
                .child(div().text_xs().text_color(theme::text_faint()).child(
                    "Saving replaces the object in the cluster, unless somebody else changed it \
                     meanwhile. Its status is left out, as only the cluster writes it.",
                )),
            _ if shell.is_some() => div()
                .children(shell.map(terminal))
                .flex()
                .flex_1()
                .min_h_0(),
            None => empty("Loading…", ""),
            Some(Err(e)) => div().text_sm().text_color(theme::red()).child(e.clone()),
            Some(Ok(t)) if t.trim().is_empty() => empty("Nothing to show", "The output is empty."),
            Some(Ok(t)) => div().flex().flex_1().min_h_0().child(code_block(
                "kube-inspect-text",
                t,
                &self.inspect_scroll,
            )),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(header)
            .children(Self::inspect_choices(i, cx))
            .child(body)
    }

    fn inspect_buttons(&self, i: &Inspect, cx: &Context<'_, Self>) -> Div {
        let views: &[View] = match i.kind {
            ResourceKind::Pod => &[View::Yaml, View::Describe, View::Logs, View::Terminal],
            ResourceKind::Job => &[View::Yaml, View::Describe, View::Logs],
            ResourceKind::Secret => &[View::Yaml, View::Describe, View::Values],
            _ => &[View::Yaml, View::Describe],
        };
        // A secret can only be edited while its values are shown, or they would be lost.
        let whole = match i.kind {
            ResourceKind::Secret => i.view == View::Values,
            _ => i.view == View::Yaml,
        };
        let edit = (whole && matches!(i.text, Some(Ok(_)))).then(|| {
            button("kube-inspect-edit", "Edit", Kind::Subtle, false).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.edit_object(window, cx)),
            )
        });
        div()
            .flex()
            .gap_2()
            .children(views.iter().map(|&v| {
                button(
                    format!("kube-view-{}", v.label().to_lowercase().replace(' ', "-")),
                    v.label(),
                    if v == i.view {
                        Kind::Primary
                    } else {
                        Kind::Subtle
                    },
                    false,
                )
                .on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_inspect_view(v, cx)),
                )
            }))
            .children(edit)
            .when(i.view != View::Terminal, |d| {
                d.child(
                    button("kube-inspect-reload", "Reload", Kind::Subtle, false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(i) = &mut this.inspect {
                                i.text = None;
                            }
                            this.fetch_inspect(cx);
                            cx.notify();
                        }),
                    ),
                )
            })
            .when(i.kind != ResourceKind::Node, |d| {
                d.child(self.delete_button(
                    i.kind,
                    &i.name,
                    i.namespace.as_deref().unwrap_or(""),
                    cx,
                ))
            })
    }

    fn edit_buttons(&self, cx: &Context<'_, Self>) -> Div {
        div()
            .flex()
            .gap_2()
            .child(
                button(
                    "kube-edit-save",
                    if self.acting { "Saving…" } else { "Save" },
                    Kind::Primary,
                    self.acting,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_object(cx))),
            )
            .child(
                button("kube-edit-cancel", "Cancel", Kind::Subtle, self.acting)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop_editing(cx))),
            )
    }

    /// The buttons that choose a pod's container for its terminal, or which logs to show.
    fn inspect_choices(i: &Inspect, cx: &Context<'_, Self>) -> Option<Div> {
        let choice = |id: String, label: &str, chosen: bool| {
            let kind = if chosen { Kind::Primary } else { Kind::Subtle };
            button(id, label, kind, false)
        };
        let row = div().flex().flex_wrap().gap_1p5().items_center();
        let row = if i.containers.is_empty() {
            row
        } else {
            row.child(
                div()
                    .text_xs()
                    .text_color(theme::text_faint())
                    .child("CONTAINER"),
            )
        };
        match i.view {
            View::Terminal if !i.containers.is_empty() => {
                Some(row.children(i.containers.iter().map(|name| {
                    let chosen = name.clone();
                    choice(format!("kube-container-{name}"), name, *name == i.container).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.choose_container(chosen.clone(), cx);
                        }),
                    )
                })))
            }
            View::Logs if i.kind == ResourceKind::Pod => {
                let show = |logs: LogSource| {
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.choose_logs(logs.clone(), cx);
                    })
                };
                let of = |container: Option<String>| LogSource {
                    container,
                    previous: i.logs.previous,
                };
                let all = (!i.containers.is_empty()).then(|| {
                    choice(
                        "kube-logs-of-all".to_owned(),
                        "All",
                        i.logs.container.is_none(),
                    )
                    .on_click(show(of(None)))
                });
                let each = i.containers.iter().map(|name| {
                    let chosen = i.logs.container.as_ref() == Some(name);
                    choice(format!("kube-logs-of-{name}"), name, chosen)
                        .on_click(show(of(Some(name.clone()))))
                });
                let previous = choice(
                    "kube-logs-previous".to_owned(),
                    "Before the last restart",
                    i.logs.previous,
                )
                .on_click(show(LogSource {
                    container: i.logs.container.clone(),
                    previous: !i.logs.previous,
                }));
                // Set apart: it goes with whichever container is chosen.
                let several = !i.containers.is_empty();
                let previous = div().when(several, Styled::ml_4).child(previous);
                Some(row.children(all).children(each).child(previous))
            }
            _ => None,
        }
    }

    pub(super) fn namespaces_panel(&self, cx: &Context<'_, Self>) -> Div {
        let create = card().flex_none().child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().child(Input::new(&self.new_ns).border_2()))
                .child(
                    button(
                        "kube-ns-create",
                        "Create namespace",
                        Kind::Primary,
                        self.acting,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.create_namespace(window, cx),
                    )),
                ),
        );
        let table = list_or_state(
            "namespaces",
            self.namespaces.as_ref(),
            self.pending,
            |items| {
                let cols = [
                    ("Status", W::Fixed(120.)),
                    ("Name", W::Flex),
                    ("", W::Fixed(110.)),
                ];
                let rows = items
                    .iter()
                    .map(|n| {
                        let system = n.name == "default" || n.name.starts_with("kube-");
                        table_row()
                            .child(cell(
                                cols[0].1,
                                badge(
                                    n.status.clone(),
                                    if n.status == "Active" {
                                        theme::green()
                                    } else {
                                        theme::amber()
                                    },
                                ),
                            ))
                            .child(Self::name_link(
                                cols[1].1,
                                ResourceKind::Namespace,
                                &n.name,
                                "",
                                cx,
                            ))
                            .child(cell(
                                cols[2].1,
                                div().when(!system, |d| {
                                    d.child(self.delete_button(
                                        ResourceKind::Namespace,
                                        &n.name,
                                        "",
                                        cx,
                                    ))
                                }),
                            ))
                    })
                    .collect();
                table("kube-namespaces", table_header(&cols), rows)
            },
        );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(create)
            .child(table)
    }

    pub(super) fn apply_panel(&self, ctx: &str, cx: &Context<'_, Self>) -> Div {
        let ns_chips = match &self.namespaces {
            Some(Ok(list)) if !list.is_empty() => {
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1p5()
                    .children(list.iter().map(|n| {
                        let name = n.name.clone();
                        button(
                            format!("kube-apply-ns-{}", n.name),
                            &n.name,
                            if self.apply.namespace.as_deref() == Some(n.name.as_str()) {
                                Kind::Primary
                            } else {
                                Kind::Subtle
                            },
                            false,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.choose_apply_namespace(name.clone(), cx);
                            },
                        ))
                    }))
            }
            Some(Err(_)) => div()
                .text_sm()
                .text_color(theme::red())
                .child("Could not list namespaces on this cluster."),
            _ => div()
                .text_sm()
                .text_color(theme::text_dim())
                .child("Loading namespaces…"),
        };
        let has_text = !self.manifest.read(cx).value().trim().is_empty();
        let ready = self.apply.namespace.is_some() && has_text && !self.apply.running;
        let go_label = if self.apply.armed {
            format!("Confirm: apply to {ctx}")
        } else {
            "Apply".to_owned()
        };
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                button("kube-apply-dry", "Dry run", Kind::Subtle, !ready).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        if ready {
                            this.apply_manifest(true, cx);
                        }
                    },
                )),
            )
            .child(
                button(
                    "kube-apply-go",
                    &go_label,
                    if self.apply.armed {
                        Kind::Danger
                    } else {
                        Kind::Primary
                    },
                    !ready,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if ready {
                        this.apply_manifest(false, cx);
                    }
                })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child(if self.apply.running {
                        "Applying…".to_owned()
                    } else {
                        self.apply.namespace.as_ref().map_or_else(
                            || "Choose a namespace to apply into".to_owned(),
                            |ns| format!("Apply to {ctx} / {ns}"),
                        )
                    }),
            );
        let result = self.apply.result.as_ref().map(|r| match r {
            Ok(out) => div()
                .text_sm()
                .text_color(theme::green())
                .child(out.trim().to_owned()),
            Err(e) => div().text_sm().text_color(theme::red()).child(e.clone()),
        });
        let section = |t: &str| {
            div()
                .text_xs()
                .text_color(theme::text_faint())
                .child(t.to_uppercase())
        };
        card()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                div().text_sm().text_color(theme::text_dim()).child(
                    "Paste any manifest (Deployment, Service, ConfigMap…) and apply it with kubectl apply -f -.",
                ),
            )
            .child(section("1 · Namespace"))
            .child(ns_chips)
            .child(section("2 · Manifest"))
            .child(
                text_area("kube-manifest", &self.manifest)
                    .flex_1()
                    .min_h_0(),
            )
            .child(actions)
            .children(result)
    }

    // ---- list tables --------------------------------------------------------------------

    pub(super) fn pods_table(&self, cx: &Context<'_, Self>) -> Div {
        list_or_state("pods", self.pods.as_ref(), self.pending, |items| {
            let cols = [
                ("Status", W::Fixed(105.)),
                ("Name", W::Flex),
                ("Namespace", W::Fixed(100.)),
                ("Ready", W::Fixed(50.)),
                ("Restarts", W::Fixed(72.)),
                ("Age", W::Fixed(45.)),
                ("", W::Fixed(128.)),
            ];
            let now = now_unix();
            let rows = items
                .iter()
                .map(|p| {
                    table_row()
                        .child(cell(cols[0].1, badge(p.status.clone(), health(p.health))))
                        .child(Self::name_link(
                            cols[1].1,
                            ResourceKind::Pod,
                            &p.name,
                            &p.namespace,
                            cx,
                        ))
                        .child(text_cell(cols[2].1, p.namespace.clone()))
                        .child(text_cell(cols[3].1, p.ready.clone()))
                        .child(text_cell(cols[4].1, p.restarts.to_string()))
                        .child(text_cell(cols[5].1, resources::age(&p.created, now)))
                        .child(cell(
                            cols[6].1,
                            div()
                                .flex()
                                .gap_1p5()
                                .child(Self::logs_button(
                                    ResourceKind::Pod,
                                    &p.name,
                                    &p.namespace,
                                    cx,
                                ))
                                .child(self.delete_button(
                                    ResourceKind::Pod,
                                    &p.name,
                                    &p.namespace,
                                    cx,
                                )),
                        ))
                })
                .collect();
            table("kube-pods", table_header(&cols), rows)
        })
    }

    pub(super) fn deployments_table(&self, cx: &Context<'_, Self>) -> Div {
        list_or_state(
            "deployments",
            self.deployments.as_ref(),
            self.pending,
            |items| {
                let cols = [
                    ("Status", W::Fixed(105.)),
                    ("Name", W::Flex),
                    ("Namespace", W::Fixed(100.)),
                    ("Ready", W::Fixed(55.)),
                    ("Age", W::Fixed(45.)),
                    ("", W::Fixed(230.)),
                ];
                let now = now_unix();
                let rows = items
                    .iter()
                    .map(|d| {
                        let label = match d.health {
                            resources::Health::Ok => "Available",
                            resources::Health::Warn => "Progressing",
                            resources::Health::Bad => "Unavailable",
                            resources::Health::Unknown => "Unknown",
                        };
                        table_row()
                            .child(cell(cols[0].1, badge(label, health(d.health))))
                            .child(Self::name_link(
                                cols[1].1,
                                ResourceKind::Deployment,
                                &d.name,
                                &d.namespace,
                                cx,
                            ))
                            .child(text_cell(cols[2].1, d.namespace.clone()))
                            .child(text_cell(cols[3].1, format!("{}/{}", d.ready, d.desired)))
                            .child(text_cell(cols[4].1, resources::age(&d.created, now)))
                            .child(cell(
                                cols[5].1,
                                self.deployment_actions(&d.name, &d.namespace, d.desired, cx),
                            ))
                    })
                    .collect();
                table("kube-deployments", table_header(&cols), rows)
            },
        )
    }

    pub(super) fn services_table(&self, cx: &Context<'_, Self>) -> Div {
        list_or_state("services", self.services.as_ref(), self.pending, |items| {
            let cols = [
                ("Name", W::Flex),
                ("Namespace", W::Fixed(100.)),
                ("Cluster IP", W::Fixed(100.)),
                ("Ports", W::Fixed(120.)),
                ("Age", W::Fixed(45.)),
                ("", W::Fixed(140.)),
            ];
            let now = now_unix();
            let rows = items
                .iter()
                .map(|s| {
                    let forward = portforward::tcp_ports(&s.ports).first().map(|p| {
                        let (name, ns, port) = (s.name.clone(), s.namespace.clone(), p.port);
                        button(
                            format!("kube-forward-{}", s.name),
                            "Forward",
                            Kind::Subtle,
                            false,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.start_forward(
                                    ResourceKind::Service,
                                    name.clone(),
                                    ns.clone(),
                                    port,
                                    cx,
                                );
                            },
                        ))
                    });
                    table_row()
                        .child(Self::name_link(
                            cols[0].1,
                            ResourceKind::Service,
                            &s.name,
                            &s.namespace,
                            cx,
                        ))
                        .child(text_cell(cols[1].1, s.namespace.clone()))
                        .child(text_cell(cols[2].1, s.cluster_ip.clone()))
                        .child(text_cell(cols[3].1, s.ports.clone()))
                        .child(text_cell(cols[4].1, resources::age(&s.created, now)))
                        .child(cell(
                            cols[5].1,
                            div()
                                .flex()
                                .gap_1p5()
                                .children(forward)
                                .child(self.delete_button(
                                    ResourceKind::Service,
                                    &s.name,
                                    &s.namespace,
                                    cx,
                                )),
                        ))
                })
                .collect();
            table("kube-services", table_header(&cols), rows)
        })
    }

    /// Any kind that is a name, perhaps a state, and a few facts.
    pub(super) fn objects_table(&self, kind: ResourceKind, cx: &Context<'_, Self>) -> Div {
        let what = kind.plural().to_lowercase();
        list_or_state(&what, self.objects.get(&kind), self.pending, |items| {
            let mut cols = Vec::new();
            if kind.has_status() {
                cols.push(("Status", W::Fixed(105.)));
            }
            cols.extend([("Name", W::Flex), ("Namespace", W::Fixed(100.))]);
            let facts = kind.columns().iter().map(|&title| {
                let width = match title {
                    "Keys" | "Hosts" => W::Flex,
                    "Done" | "Access" | "Capacity" => W::Fixed(75.),
                    _ => W::Fixed(120.),
                };
                (title, width)
            });
            cols.extend(facts.clone());
            let actions = if kind == ResourceKind::Job { 128. } else { 75. };
            let (age, last) = (W::Fixed(45.), W::Fixed(actions));
            cols.extend([("Age", age), ("", last)]);
            let now = now_unix();
            let rows = items
                .iter()
                .map(|o| {
                    let status = kind.has_status().then(|| {
                        let badge = o.status.as_ref().map(|(l, h)| badge(l.clone(), health(*h)));
                        cell(W::Fixed(105.), div().children(badge))
                    });
                    let logs = (kind == ResourceKind::Job)
                        .then(|| Self::logs_button(kind, &o.name, &o.namespace, cx));
                    let values = o.facts.iter().zip(facts.clone());
                    table_row()
                        .children(status)
                        .child(Self::name_link(W::Flex, kind, &o.name, &o.namespace, cx))
                        .child(text_cell(W::Fixed(100.), o.namespace.clone()))
                        .children(values.map(|(fact, (_, width))| text_cell(width, fact.text(now))))
                        .child(text_cell(age, resources::age(&o.created, now)))
                        .child(cell(
                            last,
                            div()
                                .flex()
                                .gap_1p5()
                                .children(logs)
                                .child(self.delete_button(kind, &o.name, &o.namespace, cx)),
                        ))
                })
                .collect();
            table("kube-objects", table_header(&cols), rows)
        })
    }

    pub(super) fn nodes_table(&self, cx: &Context<'_, Self>) -> Div {
        list_or_state("nodes", self.nodes.as_ref(), self.pending, |items| {
            let cols = [
                ("Status", W::Fixed(110.)),
                ("Name", W::Flex),
                ("Roles", W::Fixed(160.)),
                ("Version", W::Fixed(120.)),
                ("Age", W::Fixed(60.)),
            ];
            let now = now_unix();
            let rows = items
                .iter()
                .map(|n| {
                    let label = if n.ready { "Ready" } else { "NotReady" };
                    table_row()
                        .child(cell(cols[0].1, badge(label, health(n.health))))
                        .child(Self::name_link(
                            cols[1].1,
                            ResourceKind::Node,
                            &n.name,
                            "",
                            cx,
                        ))
                        .child(text_cell(cols[2].1, n.roles.clone()))
                        .child(text_cell(cols[3].1, n.version.clone()))
                        .child(text_cell(cols[4].1, resources::age(&n.created, now)))
                })
                .collect();
            table("kube-nodes", table_header(&cols), rows)
        })
    }
}
