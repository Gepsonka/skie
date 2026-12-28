//! The Kubernetes page: kubeconfig contexts, core resources, and "deploy a Podman pod".
//!
//! Safety: Skie never talks to a cluster until the user clicks a context here, every kubectl call
//! pins that context explicitly, and deploying needs a namespace picked in the UI plus a second
//! confirming click. Nothing polls — data is fetched on selection, tab/namespace changes and
//! when the user presses Refresh.

use crate::ui::Clickable as _;
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, IntoElement, Render, ScrollHandle, Window, div,
    prelude::*, px,
};
use gpui_component::input::InputState;
use skie_kube::{
    KubeContext, Kubeconfig, Kubectl, ResourceKind, Target,
    objects::Object,
    portforward::Forwards,
    resources::{Deployment, Health, Namespace, Node, Pod, Service},
};

mod contexts;
mod local;
mod manage;
#[cfg(test)]
pub use local::ClusterOverride;
use local::Local;
#[cfg(all(test, unix))]
pub use manage::KubectlBinary;
#[cfg(test)]
pub use manage::KubectlOverride;
use manage::{ApplyState, DynRunner, Inspect};

use crate::{
    engine::Engine,
    theme,
    ui::{Kind, badge, button, card, code_block, eid, empty, page},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Pods,
    Deployments,
    Services,
    /// Jobs, config maps, …: the kinds that need no table of their own.
    Objects(ResourceKind),
    Nodes,
    Namespaces,
    Apply,
    Deploy,
}

impl Tab {
    const ALL: [Self; 13] = [
        Self::Pods,
        Self::Deployments,
        Self::Objects(ResourceKind::Job),
        Self::Objects(ResourceKind::CronJob),
        Self::Services,
        Self::Objects(ResourceKind::Ingress),
        Self::Objects(ResourceKind::ConfigMap),
        Self::Objects(ResourceKind::Secret),
        Self::Objects(ResourceKind::VolumeClaim),
        Self::Nodes,
        Self::Namespaces,
        Self::Apply,
        Self::Deploy,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Pods => "Pods",
            Self::Deployments => "Deployments",
            Self::Services => "Services",
            Self::Objects(kind) => kind.plural(),
            Self::Nodes => "Nodes",
            Self::Namespaces => "Namespaces",
            Self::Apply => "Apply YAML",
            Self::Deploy => "Deploy a Podman pod",
        }
    }

    const fn namespaced(self) -> bool {
        matches!(
            self,
            Self::Pods | Self::Deployments | Self::Services | Self::Objects(_)
        )
    }
}

/// `None` = not loaded yet.
type Loaded<T> = Option<Result<Vec<T>, String>>;

#[derive(Default)]
struct Deploy {
    pod: Option<String>,
    namespace: Option<String>,
    include_service: bool,
    yaml: Option<Result<String, String>>,
    generating: bool,
    /// First click on "Deploy" arms it; the second click applies.
    armed: bool,
    running: bool,
    result: Option<Result<String, String>>,
}

pub struct KubeView {
    engine: Entity<Engine>,
    config: Kubeconfig,
    warnings: Vec<String>,
    /// The context the user picked. Never defaulted from kubeconfig.
    context: Option<String>,
    /// Namespace filter for the list tabs; `None` = all namespaces.
    namespace: Option<String>,
    namespaces: Loaded<Namespace>,
    tab: Tab,
    pods: Loaded<Pod>,
    deployments: Loaded<Deployment>,
    services: Loaded<Service>,
    nodes: Loaded<Node>,
    objects: HashMap<ResourceKind, Result<Vec<Object>, String>>,
    /// In-flight cluster requests for the current epoch.
    pending: u32,
    /// Bumped whenever the context changes so late answers from the old cluster are dropped.
    epoch: u64,
    notice: Option<Result<String, String>>,
    deploy: Deploy,
    yaml_scroll: ScrollHandle,
    /// The object whose YAML / describe / logs are open, replacing the list.
    inspect: Option<Inspect>,
    inspect_scroll: ScrollHandle,
    /// Key of the object whose Delete button has been clicked once.
    armed: Option<String>,
    /// A mutation (delete, scale, restart, namespace) is in flight.
    acting: bool,
    pub(crate) new_ns: Entity<InputState>,
    pub(crate) manifest: Entity<InputState>,
    /// The YAML of the object being edited.
    pub(crate) object_yaml: Entity<InputState>,
    apply: ApplyState,
    local: Local,
    context_edit: contexts::ContextEdit,
    /// Running `kubectl port-forward` processes. They outlive the window.
    forwards: Entity<Forwards>,
}

impl KubeView {
    pub fn new(
        engine: Entity<Engine>,
        forwards: Entity<Forwards>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        cx.observe(&engine, |_, _, cx| cx.notify()).detach();
        let new_ns =
            cx.new(|cx| InputState::new(window, cx).placeholder("New namespace, e.g. staging"));
        let manifest = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("Paste a Kubernetes manifest here")
        });
        let object_yaml = cx.new(|cx| InputState::new(window, cx).multi_line(true));
        let (config, warnings) = Kubeconfig::load();
        Self {
            engine,
            config,
            warnings,
            context: None,
            namespace: None,
            namespaces: None,
            tab: Tab::Pods,
            pods: None,
            deployments: None,
            services: None,
            nodes: None,
            objects: HashMap::new(),
            pending: 0,
            epoch: 0,
            notice: None,
            deploy: Deploy {
                include_service: true,
                ..Deploy::default()
            },
            yaml_scroll: ScrollHandle::new(),
            inspect: None,
            inspect_scroll: ScrollHandle::new(),
            armed: None,
            acting: false,
            new_ns,
            manifest,
            object_yaml,
            apply: ApplyState::default(),
            local: Local::default(),
            context_edit: contexts::ContextEdit::new(window, cx),
            forwards,
        }
    }

    // ---- state changes ------------------------------------------------------------------

    fn reload_config(&mut self, cx: &mut Context<'_, Self>) {
        let (config, warnings) = Kubeconfig::load();
        self.config = config;
        self.warnings = warnings;
        if self
            .context
            .as_deref()
            .is_some_and(|c| self.config.context(c).is_none())
        {
            self.deselect(cx);
        }
        cx.notify();
    }

    fn clear_data(&mut self, cx: &mut Context<'_, Self>) {
        self.epoch += 1;
        self.pending = 0;
        self.namespace = None;
        self.namespaces = None;
        self.clear_lists();
        self.nodes = None;
        self.deploy.namespace = None;
        self.deploy.armed = false;
        self.deploy.running = false;
        self.deploy.result = None;
        self.inspect = None;
        self.armed = None;
        self.acting = false;
        self.apply = ApplyState::default();
        // Forwards belong to the cluster they were started against.
        let context = self.context.clone();
        self.forwards
            .update(cx, |f, _| f.stop_other_contexts(context.as_deref()));
    }

    /// Forgets what was listed of the chosen namespace.
    fn clear_lists(&mut self) {
        self.pods = None;
        self.deployments = None;
        self.services = None;
        self.objects.clear();
    }

    fn deselect(&mut self, cx: &mut Context<'_, Self>) {
        self.context = None;
        self.clear_data(cx);
        cx.notify();
    }

    fn select_context(&mut self, name: String, cx: &mut Context<'_, Self>) {
        self.context = Some(name);
        self.notice = None;
        self.clear_data(cx);
        self.refresh(cx);
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<'_, Self>) {
        self.tab = tab;
        self.inspect = None;
        self.armed = None;
        self.deploy.armed = false;
        if self.tab_data_missing() {
            self.fetch_tab(cx);
        }
        cx.notify();
    }

    fn set_namespace(&mut self, ns: Option<String>, cx: &mut Context<'_, Self>) {
        if self.namespace == ns {
            return;
        }
        self.namespace = ns;
        self.clear_lists();
        self.fetch_tab(cx);
        cx.notify();
    }

    fn tab_data_missing(&self) -> bool {
        match self.tab {
            Tab::Pods => self.pods.is_none(),
            Tab::Deployments => self.deployments.is_none(),
            Tab::Services => self.services.is_none(),
            Tab::Objects(kind) => !self.objects.contains_key(&kind),
            Tab::Nodes => self.nodes.is_none(),
            Tab::Namespaces | Tab::Apply | Tab::Deploy => false,
        }
    }

    /// Re-fetches the namespace list and the active tab.
    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        let Some(ctx) = self.context.clone() else {
            return;
        };
        self.pending += 1;
        self.spawn_kube(
            cx,
            move |k| k.namespaces(&ctx),
            |this, r, _| {
                this.pending = this.pending.saturating_sub(1);
                this.namespaces = Some(r);
            },
        );
        self.fetch_tab(cx);
        cx.notify();
    }

    fn fetch_tab(&mut self, cx: &Context<'_, Self>) {
        let Some(ctx) = self.context.clone() else {
            return;
        };
        let ns = if self.tab.namespaced() {
            self.namespace.clone()
        } else {
            None
        };
        let asked = ns.clone();
        macro_rules! fetch {
            ($field:ident, $method:ident) => {{
                self.pending += 1;
                self.spawn_kube(
                    cx,
                    move |k| k.$method(&Target::new(ctx, ns)?),
                    move |this, r, _| {
                        this.pending = this.pending.saturating_sub(1);
                        // Another namespace may have been picked meanwhile.
                        if this.namespace == asked {
                            this.$field = Some(r);
                        }
                    },
                );
            }};
        }
        match self.tab {
            Tab::Pods => fetch!(pods, pods),
            Tab::Deployments => fetch!(deployments, deployments),
            Tab::Services => fetch!(services, services),
            Tab::Objects(kind) => {
                self.pending += 1;
                self.spawn_kube(
                    cx,
                    move |k| k.objects(&Target::new(ctx, ns)?, kind),
                    move |this, r, _| {
                        this.pending = this.pending.saturating_sub(1);
                        if this.namespace == asked {
                            this.objects.insert(kind, r);
                        }
                    },
                );
            }
            Tab::Nodes => {
                self.pending += 1;
                self.spawn_kube(
                    cx,
                    move |k| k.nodes(&ctx),
                    |this, r, _| {
                        this.pending = this.pending.saturating_sub(1);
                        this.nodes = Some(r);
                    },
                );
            }
            Tab::Namespaces | Tab::Apply | Tab::Deploy => {}
        }
    }

    /// Runs kubectl work on the background executor; `done` only runs if the context hasn't
    /// changed in the meantime.
    fn spawn_kube<T: Send + 'static>(
        &self,
        cx: &Context<'_, Self>,
        work: impl FnOnce(Kubectl<DynRunner>) -> skie_kube::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, String>, &mut Context<'_, Self>) + 'static,
    ) {
        let epoch = self.epoch;
        let runner = Self::runner(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { work(Kubectl::with_runner(runner)).map_err(|e| e.to_string()) })
                .await;
            this.update(cx, |this, cx| {
                if this.epoch == epoch {
                    done(this, result, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn make_default(&self, name: String, cx: &Context<'_, Self>) {
        let ctx = name.clone();
        self.spawn_kube(
            cx,
            move |k| k.use_context(&ctx),
            move |this, r, cx| {
                this.notice = Some(r.map(|()| format!("kubectl's default context is now {name}")));
                this.reload_config(cx);
            },
        );
    }

    // ---- deploy -------------------------------------------------------------------------

    fn choose_pod(&mut self, name: String, cx: &mut Context<'_, Self>) {
        self.deploy.pod = Some(name);
        self.deploy.armed = false;
        self.deploy.result = None;
        self.generate_yaml(cx);
    }

    fn toggle_service(&mut self, cx: &mut Context<'_, Self>) {
        self.deploy.include_service = !self.deploy.include_service;
        self.deploy.armed = false;
        self.deploy.result = None;
        self.generate_yaml(cx);
    }

    fn generate_yaml(&mut self, cx: &mut Context<'_, Self>) {
        let Some(pod) = self.deploy.pod.clone() else {
            return;
        };
        let service = self.deploy.include_service;
        let Some(client) = self.engine.read(cx).client() else {
            self.deploy.yaml = Some(Err("Podman is not connected".into()));
            cx.notify();
            return;
        };
        self.deploy.yaml = None;
        self.deploy.generating = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let wanted = pod.clone();
            let result = cx
                .background_executor()
                .spawn(async move { client.generate_kube_yaml(&pod, service) })
                .await
                .map_err(|e| e.to_string());
            this.update(cx, |this, cx| {
                // Ignore answers for a selection the user has since changed.
                if this.deploy.pod.as_deref() == Some(wanted.as_str())
                    && this.deploy.include_service == service
                {
                    this.deploy.generating = false;
                    this.deploy.yaml = Some(result);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn choose_deploy_namespace(&mut self, ns: String, cx: &mut Context<'_, Self>) {
        self.deploy.namespace = Some(ns);
        self.deploy.armed = false;
        self.deploy.result = None;
        cx.notify();
    }

    fn deploy_now(&mut self, dry_run: bool, cx: &mut Context<'_, Self>) {
        let (Some(ctx), Some(ns), Some(Ok(yaml))) = (
            self.context.clone(),
            self.deploy.namespace.clone(),
            self.deploy.yaml.clone(),
        ) else {
            return;
        };
        if self.deploy.running {
            return;
        }
        if !dry_run && !self.deploy.armed {
            self.deploy.armed = true;
            cx.notify();
            return;
        }
        self.deploy.armed = false;
        self.deploy.running = true;
        self.deploy.result = None;
        self.spawn_kube(
            cx,
            move |k| k.apply(&Target::new(ctx, Some(ns))?, &yaml, dry_run),
            move |this, r, cx| {
                this.deploy.running = false;
                let ok = r.is_ok();
                this.deploy.result = Some(r.map(|out| {
                    if dry_run {
                        format!("Dry run passed (nothing was changed):\n{out}")
                    } else {
                        out
                    }
                }));
                if ok && !dry_run {
                    // Make the new workload visible on the list tabs.
                    this.pods = None;
                    this.deployments = None;
                    this.services = None;
                    this.refresh(cx);
                }
            },
        );
        cx.notify();
    }

    // ---- rendering ----------------------------------------------------------------------

    fn contexts_panel(&self, cx: &Context<'_, Self>) -> Div {
        let rows = self.config.contexts.iter().map(|c| self.context_row(c, cx));
        card()
            .w(px(210.))
            .flex_none()
            .min_h_0()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("Contexts ({})", self.config.contexts.len())),
            )
            .child(
                div()
                    .id("kube-contexts")
                    .flex()
                    .flex_col()
                    .gap_2()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows),
            )
    }

    fn context_row(&self, c: &KubeContext, cx: &Context<'_, Self>) -> Div {
        let selected = self.context.as_deref() == Some(c.name.as_str());
        let is_default = self.config.current_context.as_deref() == Some(c.name.as_str());
        let name = c.name.clone();
        let default_name = c.name.clone();
        let edited = c.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_md()
            .border_2()
            .border_color(if selected {
                theme::accent()
            } else {
                theme::border()
            })
            .bg(if selected {
                theme::surface_hover()
            } else {
                theme::surface()
            })
            .child(
                div()
                    .id(eid(format!("ctx-{}", c.name)))
                    .debug_selector({
                        let s = format!("ctx-{}", c.name);
                        move || s
                    })
                    .clickable()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select_context(name.clone(), cx);
                    }))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(c.name.clone()),
                    )
                    .children(c.server.clone().map(|s| {
                        div()
                            .text_xs()
                            .text_color(theme::text_dim())
                            .truncate()
                            .child(s)
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .truncate()
                            .child(c.namespace.as_ref().map_or_else(
                                || format!("user {}", c.user),
                                |ns| format!("user {} · namespace {ns}", c.user),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1p5()
                    .children(is_default.then(|| badge("kubectl default", theme::accent_text())))
                    .when(!is_default, |row| {
                        row.child(
                            button(
                                format!("ctx-default-{}", c.name),
                                "Make default",
                                Kind::Subtle,
                                false,
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, _, cx| {
                                    this.make_default(default_name.clone(), cx);
                                },
                            )),
                        )
                    })
                    .child(
                        button(format!("ctx-edit-{}", c.name), "Edit", Kind::Subtle, false)
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.edit_context(edited.clone(), window, cx);
                            })),
                    ),
            )
    }

    fn tab_bar(&self, cx: &Context<'_, Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(Tab::ALL.into_iter().map(|t| {
                button(
                    format!("kube-tab-{}", t.label()),
                    t.label(),
                    if t == self.tab {
                        Kind::Primary
                    } else {
                        Kind::Subtle
                    },
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_tab(t, cx)))
            }))
    }

    fn namespace_chips(&self, cx: &Context<'_, Self>) -> Div {
        let mut row = div().flex().flex_wrap().gap_1p5().items_center().child(
            div()
                .text_xs()
                .text_color(theme::text_faint())
                .child("NAMESPACE"),
        );
        row = row.child(
            button(
                "kube-ns-all",
                "All",
                if self.namespace.is_none() {
                    Kind::Primary
                } else {
                    Kind::Subtle
                },
                false,
            )
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_namespace(None, cx))),
        );
        if let Some(Ok(list)) = &self.namespaces {
            row = row.children(list.iter().map(|n| {
                let name = n.name.clone();
                button(
                    format!("kube-ns-{}", n.name),
                    &n.name,
                    if self.namespace.as_deref() == Some(n.name.as_str()) {
                        Kind::Primary
                    } else {
                        Kind::Subtle
                    },
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_namespace(Some(name.clone()), cx);
                }))
            }));
        }
        row
    }

    fn status_line(&self) -> Div {
        let text = match (&self.namespaces, self.pending) {
            (_, n) if n > 0 => "Loading…".to_owned(),
            (Some(Err(e)), _) => e.clone(),
            _ => String::new(),
        };
        div()
            .text_xs()
            .text_color(if matches!(self.namespaces, Some(Err(_))) {
                theme::red()
            } else {
                theme::text_dim()
            })
            .child(text)
    }

    fn workspace(&self, ctx: &str, cx: &Context<'_, Self>) -> Div {
        let server = self
            .config
            .context(ctx)
            .and_then(|c| c.server.clone())
            .unwrap_or_default();
        let mut col = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap_3()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(ctx.to_owned()),
                    )
                    .child(div().text_xs().text_color(theme::text_dim()).child(server))
                    .child(self.status_line()),
            )
            .child(self.tab_bar(cx));
        if self.tab.namespaced() {
            col = col.child(self.namespace_chips(cx));
        }
        if let Some(strip) = self.forward_strip(cx) {
            col = col.child(strip);
        }
        if self.inspect.is_some() {
            return col.child(self.inspect_panel(cx));
        }
        col.child(match self.tab {
            Tab::Pods => self.pods_table(cx),
            Tab::Deployments => self.deployments_table(cx),
            Tab::Services => self.services_table(cx),
            Tab::Objects(kind) => self.objects_table(kind, cx),
            Tab::Nodes => self.nodes_table(cx),
            Tab::Namespaces => self.namespaces_panel(cx),
            Tab::Apply => self.apply_panel(ctx, cx),
            Tab::Deploy => self.deploy_panel(ctx, cx),
        })
    }

    fn deploy_panel(&self, ctx: &str, cx: &Context<'_, Self>) -> Div {
        let engine = self.engine.read(cx);
        let section = |title: &str| {
            div()
                .text_xs()
                .text_color(theme::text_faint())
                .child(title.to_uppercase())
        };

        // 1. Pod
        let pods: Vec<_> = engine.snapshot.pods.iter().collect();
        let pod_chips = if pods.is_empty() {
            div()
                .text_sm()
                .text_color(theme::text_dim())
                .child(if engine.is_running() {
                    "No Podman pods yet. Create one first."
                } else {
                    "Podman is not connected."
                })
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap_1p5()
                .children(pods.iter().map(|p| {
                    let name = p.name.clone();
                    button(
                        format!("deploy-pod-{}", p.id),
                        &p.name,
                        if self.deploy.pod.as_deref() == Some(p.name.as_str()) {
                            Kind::Primary
                        } else {
                            Kind::Subtle
                        },
                        false,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.choose_pod(name.clone(), cx);
                        },
                    ))
                }))
        };

        // 2. Namespace
        let ns_chips = match &self.namespaces {
            Some(Ok(list)) if !list.is_empty() => {
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1p5()
                    .children(list.iter().map(|n| {
                        let name = n.name.clone();
                        button(
                            format!("deploy-ns-{}", n.name),
                            &n.name,
                            if self.deploy.namespace.as_deref() == Some(n.name.as_str()) {
                                Kind::Primary
                            } else {
                                Kind::Subtle
                            },
                            false,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.choose_deploy_namespace(name.clone(), cx);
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

        // 3. Review + act
        let yaml_ok = matches!(self.deploy.yaml, Some(Ok(_)));
        let ready = yaml_ok && self.deploy.namespace.is_some() && !self.deploy.running;
        let preview = match &self.deploy.yaml {
            _ if self.deploy.pod.is_none() => None,
            None => Some(
                div()
                    .text_sm()
                    .text_color(theme::text_dim())
                    .child("Generating Kubernetes YAML…"),
            ),
            Some(Err(e)) => Some(div().text_sm().text_color(theme::red()).child(e.clone())),
            Some(Ok(yaml)) => Some(div().flex().flex_col().h(px(200.)).child(code_block(
                "deploy-yaml",
                yaml,
                &self.yaml_scroll,
            ))),
        };
        let target_label = self.deploy.namespace.as_ref().map_or_else(
            || "Choose a namespace to deploy".to_owned(),
            |ns| format!("Deploy to {ctx} / {ns}"),
        );
        let deploy_label = if self.deploy.armed {
            format!("Confirm: apply to {ctx}")
        } else {
            "Deploy".to_owned()
        };
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                button(
                    "deploy-service",
                    if self.deploy.include_service {
                        "Service: included"
                    } else {
                        "Service: none"
                    },
                    Kind::Subtle,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_service(cx))),
            )
            .child(
                button("deploy-dry", "Dry run", Kind::Subtle, !ready).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        if ready {
                            this.deploy_now(true, cx);
                        }
                    },
                )),
            )
            .child(
                button(
                    "deploy-go",
                    &deploy_label,
                    if self.deploy.armed {
                        Kind::Danger
                    } else {
                        Kind::Primary
                    },
                    !ready,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if ready {
                        this.deploy_now(false, cx);
                    }
                })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child(if self.deploy.running {
                        "Applying…".to_owned()
                    } else {
                        target_label
                    }),
            );
        let result = self.deploy.result.as_ref().map(|r| match r {
            Ok(out) => div()
                .text_sm()
                .text_color(theme::green())
                .child(out.trim().to_owned()),
            Err(e) => div().text_sm().text_color(theme::red()).child(e.clone()),
        });

        card()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(theme::text_dim())
                    .child("Generates Kubernetes YAML from a Podman pod and applies it to the chosen namespace. Local-only images must be available to the cluster."),
            )
            .child(section("1 · Podman pod"))
            .child(pod_chips)
            .child(section("2 · Namespace"))
            .child(ns_chips)
            .child(section("3 · Review and deploy"))
            .children(preview)
            .child(actions)
            .children(result)
    }
}

fn health(h: Health) -> gpui::Rgba {
    match h {
        Health::Ok => theme::green(),
        Health::Warn => theme::amber(),
        Health::Bad => theme::red(),
        Health::Unknown => theme::gray(),
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Renders loading / error / empty states around a resource list.
fn list_or_state<T>(
    what: &str,
    data: Option<&Result<Vec<T>, String>>,
    pending: u32,
    table: impl FnOnce(&[T]) -> Div,
) -> Div {
    match data {
        None if pending > 0 => empty(&format!("Loading {what}…"), ""),
        None => empty(&format!("No {what} loaded"), "Press Refresh to try again."),
        Some(Err(e)) => empty(&format!("Could not list {what}"), e),
        Some(Ok(items)) if items.is_empty() => {
            empty(&format!("No {what}"), "Nothing here for this selection.")
        }
        Some(Ok(items)) => table(items),
    }
}

impl Render for KubeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.ensure_local_loaded(cx);
        for gone in self.forwards.update(cx, |f, _| f.reap()) {
            self.notice = Some(Err(format!(
                "Port-forward to {} ended (127.0.0.1:{}).",
                gone.label(),
                gone.local
            )));
        }
        let subtitle = self.context.as_ref().map_or_else(
            || "No context selected".to_owned(),
            |c| format!("Connected to {c}"),
        );
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("kube-reload", "Reload kubeconfig", Kind::Subtle, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reload_config(cx))),
            )
            .child(
                button(
                    "kube-refresh",
                    "Refresh",
                    Kind::Subtle,
                    self.context.is_none() || self.pending > 0,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.refresh_local(cx);
                    this.refresh(cx);
                })),
            );

        let body = if !Self::kubectl_installed(cx) {
            empty(
                "kubectl was not found",
                "Install kubectl (https://kubernetes.io/docs/tasks/tools/) to browse clusters.",
            )
        } else if self.config.contexts.is_empty() {
            empty(
                "No Kubernetes contexts",
                "Add a cluster to ~/.kube/config (kind, minikube, a cloud provider…) or set KUBECONFIG, then reload.",
            )
            .children(self.warnings.iter().map(|w| {
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(theme::amber())
                    .child(w.clone())
            }))
        } else {
            let right = self.context.as_ref().map_or_else(
                || {
                    // Forwards started from a window that has since been closed are still running.
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap_3()
                        .children(self.forward_strip(cx))
                        .child(empty(
                            "Choose a context",
                            "Skie only connects to a cluster after you pick one.",
                        ))
                },
                |ctx| self.workspace(ctx, cx),
            );
            let mut col = div()
                .flex()
                .flex_col()
                .size_full()
                .min_h_0()
                .gap_2()
                .children(
                    self.warnings
                        .iter()
                        .map(|w| div().text_xs().text_color(theme::amber()).child(w.clone())),
                )
                .children(self.notice.as_ref().map(|n| match n {
                    Ok(t) => div().text_xs().text_color(theme::green()).child(t.clone()),
                    Err(e) => div().text_xs().text_color(theme::red()).child(e.clone()),
                }));
            col = col.children(self.context_editor(cx)).child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap_4()
                    .child(self.contexts_panel(cx))
                    .child(right),
            );
            col
        };

        // The local-cluster card sits above everything, including the "no contexts" state: that
        // is exactly when you want to enable it.
        let body = div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .gap_3()
            .child(self.local_card(cx))
            .child(div().flex_1().min_h_0().child(body));
        page("Kubernetes", Some(subtitle), actions, body)
    }
}
