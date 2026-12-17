//! Skie's own Kubernetes cluster: enable, start, stop and delete a single-node k3s that runs
//! inside the Podman machine (see `skie_kube::cluster`). Enabling adds a `skie` context to your
//! kubeconfig and selects it, so the rest of the page just works.
//!
//! Nothing here runs until a button is clicked, except reading the container's state when the
//! page opens.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui::{ClickEvent, Context, Div, FontWeight, div, prelude::*};
use skie_kube::{
    Kubeconfig,
    cluster::{self, Cluster, Podman, State, SystemPodman},
    local::{self, Enabled, enable, kubeconfig_path, remove_context},
};
use skie_quadlet::{Backend, Shell, SystemShell};

use super::KubeView;
use crate::{
    engine::Engine,
    theme,
    ui::{Kind, badge, button, card},
};

/// A `Shell` behind an `Arc`, so tests can substitute one.
#[derive(Clone)]
pub struct DynShell(pub Arc<dyn Shell>);

impl Shell for DynShell {
    fn sh(
        &self,
        script: &str,
        stdin: Option<&str>,
    ) -> skie_quadlet::Result<skie_quadlet::shell::Output> {
        self.0.sh(script, stdin)
    }
}

type Handle = Cluster<Arc<dyn Podman>, DynShell>;

#[cfg(test)]
pub struct ClusterOverride(pub Arc<dyn Podman>, pub Arc<dyn Shell>);
#[cfg(test)]
impl gpui::Global for ClusterOverride {}

/// What the user must confirm before the next step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Confirm {
    /// The machine needs a config change and a restart (running containers stop).
    Restart,
    Delete,
}

#[derive(Default)]
pub struct Local {
    /// `None` until first read.
    pub state: Option<Result<State, String>>,
    loading: bool,
    /// What the running operation is doing; `Some` while one is in flight.
    pub step: Option<String>,
    pub error: Option<String>,
    pub confirm: Option<Confirm>,
    progress: Arc<Mutex<String>>,
}

impl KubeView {
    /// The cluster handle for the engine's machine, plus that machine's name.
    fn cluster_handle(&self, cx: &Context<'_, Self>) -> Option<(Handle, Option<String>)> {
        #[cfg(test)]
        if let Some(o) = cx.try_global::<ClusterOverride>() {
            return Some((
                Cluster::new(Arc::clone(&o.0), DynShell(Arc::clone(&o.1))),
                None,
            ));
        }
        let (backend, machine) = backend_of(self.engine.read(cx))?;
        let podman: Arc<dyn Podman> = Arc::new(SystemPodman);
        let vm = DynShell(Arc::new(SystemShell::new(backend)));
        Some((Cluster::new(podman, vm), machine))
    }

    /// Reads the container's state (cheap; runs when the page opens and after each action).
    pub(super) fn refresh_local(&mut self, cx: &mut Context<'_, Self>) {
        let Some((handle, _)) = self.cluster_handle(cx) else {
            return;
        };
        self.local.loading = true;
        cx.spawn(async move |this, cx| {
            let state = cx
                .background_executor()
                .spawn(async move { handle.state().map_err(|e| e.to_string()) })
                .await;
            this.update(cx, |this, cx| {
                this.local.loading = false;
                this.local.state = Some(state);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub(super) fn ensure_local_loaded(&mut self, cx: &mut Context<'_, Self>) {
        if self.local.state.is_none() && !self.local.loading && self.local.step.is_none() {
            self.refresh_local(cx);
        }
    }

    /// Runs `work` as a tracked operation: shows its progress, records a task, and refreshes.
    fn run_local<T: Send + 'static>(
        &mut self,
        title: &'static str,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(Handle, Option<String>, Arc<Mutex<String>>) -> Result<T, String>
        + Send
        + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<'_, Self>) + 'static,
    ) {
        if self.local.step.is_some() {
            return;
        }
        let Some((handle, machine)) = self.cluster_handle(cx) else {
            return;
        };
        let progress = Arc::clone(&self.local.progress);
        *progress
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = format!("{title}…");
        self.local.step = Some(format!("{title}…"));
        self.local.error = None;
        self.local.confirm = None;
        let task = self.engine.update(cx, |e, cx| {
            let id = e.tasks.start(title);
            cx.notify();
            id
        });
        let engine = self.engine.clone();
        // Mirrors the worker's progress text into the UI while it runs.
        let ticker = Arc::clone(&progress);
        cx.spawn(async move |this, cx| {
            let work_progress = Arc::clone(&progress);
            let worker = cx
                .background_executor()
                .spawn(async move { work(handle, machine, work_progress) });
            let tick = cx.spawn({
                let this = this.clone();
                async move |cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(400))
                            .await;
                        let text = ticker
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        if this
                            .update(cx, |t, cx| {
                                if t.local.step.is_some() {
                                    t.local.step = Some(text);
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            });
            let result = worker.await;
            drop(tick);
            engine
                .update(cx, |e, cx| {
                    e.tasks
                        .finish(task, result.as_ref().map(|_| ()).map_err(Clone::clone));
                    cx.notify();
                })
                .ok();
            this.update(cx, |this, cx| {
                this.local.step = None;
                match result {
                    Ok(v) => done(this, v, cx),
                    Err(e) => this.local.error = Some(e),
                }
                this.refresh_local(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Enable (or start) the cluster. `restart_approved` lets it restart the machine if needed.
    pub(super) fn enable_cluster(&mut self, restart_approved: bool, cx: &mut Context<'_, Self>) {
        let path = kubeconfig_path();
        self.run_local(
            "Enable Kubernetes",
            cx,
            move |handle, machine, progress| {
                let Some(path) = path else {
                    return Err("could not locate a kubeconfig file".to_owned());
                };
                let report = |s: &str| {
                    s.clone_into(
                        &mut progress
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner),
                    );
                };
                let restart = || -> skie_kube::Result<()> {
                    let name = machine.as_deref().ok_or_else(|| {
                        skie_kube::Error::Invalid("no Podman machine to restart".into())
                    })?;
                    local::restart_machine(name)
                };
                enable(&handle, restart_approved, &restart, &report, &path)
                    .map_err(|e| e.to_string())
            },
            |this, outcome, cx| match outcome {
                Enabled::NeedsRestart => this.local.confirm = Some(Confirm::Restart),
                Enabled::Done => {
                    this.reload_config(cx);
                    this.select_context(cluster::CONTEXT.to_owned(), cx);
                    this.notice = Some(Ok(
                        "Kubernetes is running. The skie context is added to your kubeconfig."
                            .into(),
                    ));
                }
            },
        );
    }

    pub(super) fn stop_cluster(&mut self, cx: &mut Context<'_, Self>) {
        let selected_skie = self.context.as_deref() == Some(cluster::CONTEXT);
        self.run_local(
            "Stop Kubernetes",
            cx,
            |handle, _, _| handle.stop().map_err(|e| e.to_string()),
            move |this, (), cx| {
                if selected_skie {
                    this.deselect(cx);
                }
            },
        );
    }

    /// Delete is two clicks: the first asks, the second removes the cluster, its data and context.
    pub(super) fn delete_cluster(&mut self, cx: &mut Context<'_, Self>) {
        if self.local.confirm != Some(Confirm::Delete) {
            self.local.confirm = Some(Confirm::Delete);
            cx.notify();
            return;
        }
        let path = kubeconfig_path();
        self.run_local(
            "Delete Kubernetes cluster",
            cx,
            move |handle, _, _| {
                handle.delete(true).map_err(|e| e.to_string())?;
                if let Some(p) = path {
                    remove_context(&p).map_err(|e| e.to_string())?;
                }
                Ok(())
            },
            |this, (), cx| {
                if this.context.as_deref() == Some(cluster::CONTEXT) {
                    this.deselect(cx);
                }
                this.reload_config(cx);
                this.notice = Some(Ok("Kubernetes cluster deleted.".into()));
            },
        );
    }

    /// Whether the local cluster is up (so images can be loaded into it).
    pub const fn cluster_running(&self) -> bool {
        matches!(self.local.state, Some(Ok(State::Running)))
    }

    /// True while a cluster operation (enable, load image…) is in flight.
    pub const fn cluster_busy(&self) -> bool {
        self.local.step.is_some()
    }

    /// The outcome of the last operation, for places outside this page.
    pub fn last_result(&self) -> Option<Result<String, String>> {
        match (&self.local.error, &self.notice) {
            (Some(e), _) => Some(Err(e.clone())),
            (None, Some(n)) => Some(n.clone()),
            _ => None,
        }
    }

    /// Imports a local image into the cluster's containerd, so pods can use it with
    /// `imagePullPolicy: IfNotPresent` (or `Never`) and no registry.
    pub fn load_image(&mut self, reference: String, cx: &mut Context<'_, Self>) {
        let shown = reference.clone();
        self.notice = None;
        self.run_local(
            "Load image into Kubernetes",
            cx,
            move |handle, _, _| handle.import_image(&reference).map_err(|e| e.to_string()),
            move |this, _, _| {
                this.notice = Some(Ok(format!("Loaded {shown} into the cluster.")));
            },
        );
    }

    pub(super) fn cancel_confirm(&mut self, cx: &mut Context<'_, Self>) {
        self.local.confirm = None;
        cx.notify();
    }

    // ---- rendering ----------------------------------------------------------------------

    pub(super) fn local_card(&self, cx: &Context<'_, Self>) -> Div {
        if self.cluster_handle(cx).is_none() {
            return card().child(
                div()
                    .text_sm()
                    .text_color(theme::text_dim())
                    .child("Start a Podman machine to run a local Kubernetes cluster."),
            );
        }
        let busy = self.local.step.is_some();
        let (dot, status) = match (&self.local.step, &self.local.state) {
            (Some(step), _) => (theme::amber(), step.clone()),
            (None, Some(Ok(State::Running))) => (theme::green(), "Running".to_owned()),
            (None, Some(Ok(State::Starting))) => (theme::amber(), "Starting…".to_owned()),
            (None, Some(Ok(State::Stopped))) => (theme::gray(), "Stopped".to_owned()),
            (None, Some(Ok(State::Missing))) => (theme::gray(), "Not enabled".to_owned()),
            (None, Some(Err(e))) => (theme::red(), e.clone()),
            (None, None) => (theme::gray(), "Checking…".to_owned()),
        };
        let state = self.local.state.as_ref().and_then(|s| s.as_ref().ok());

        // Busy (or no known state yet): no buttons, via the final arm.
        let buttons: Vec<gpui::AnyElement> = match (busy, state, self.local.confirm) {
            (false, _, Some(Confirm::Restart)) => vec![
                button(
                    "k8s-confirm-restart",
                    "Update machine and restart",
                    Kind::Danger,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.enable_cluster(true, cx)))
                .into_any_element(),
                button("k8s-cancel", "Cancel", Kind::Subtle, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_confirm(cx)))
                    .into_any_element(),
            ],
            (false, _, Some(Confirm::Delete)) => vec![
                button(
                    "k8s-delete",
                    "Delete cluster and its data?",
                    Kind::Danger,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.delete_cluster(cx)))
                .into_any_element(),
                button("k8s-cancel", "Cancel", Kind::Subtle, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_confirm(cx)))
                    .into_any_element(),
            ],
            (false, Some(State::Missing), None) => vec![
                button("k8s-enable", "Enable Kubernetes", Kind::Primary, false)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.enable_cluster(false, cx)),
                    )
                    .into_any_element(),
            ],
            (false, Some(State::Stopped | State::Starting), None) => vec![
                button("k8s-start", "Start", Kind::Primary, false)
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.enable_cluster(false, cx)),
                    )
                    .into_any_element(),
                button("k8s-delete", "Delete", Kind::Danger, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.delete_cluster(cx)))
                    .into_any_element(),
            ],
            (false, Some(State::Running), None) => vec![
                button("k8s-open", "Open", Kind::Primary, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.select_context(cluster::CONTEXT.to_owned(), cx);
                    }))
                    .into_any_element(),
                button("k8s-stop", "Stop", Kind::Subtle, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop_cluster(cx)))
                    .into_any_element(),
                button("k8s-delete", "Delete", Kind::Danger, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.delete_cluster(cx)))
                    .into_any_element(),
            ],
            _ => vec![],
        };

        let note = match self.local.confirm {
            Some(Confirm::Restart) => Some(
                "Kubernetes needs the Podman machine to delegate the cpuset cgroup controller to your user. Skie will update the machine's systemd config and restart the machine; running containers will stop.".to_owned(),
            ),
            Some(Confirm::Delete) => Some(
                "This removes the cluster, everything deployed in it, its data volume and the skie kubeconfig context.".to_owned(),
            ),
            None => None,
        };
        let in_config = Kubeconfig::load().0.context(cluster::CONTEXT).is_some();

        card()
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("Local Kubernetes cluster"),
                                    )
                                    .child(badge(status, dot))
                                    .children(
                                        (in_config && matches!(state, Some(State::Running)))
                                            .then(|| badge("context skie", theme::accent_text())),
                                    ),
                            )
                            .child(
                                div().text_xs().text_color(theme::text_dim()).child(
                                    "A single-node k3s cluster inside your Podman machine, reachable at 127.0.0.1:6443. Local images can be loaded into it.",
                                ),
                            ),
                    )
                    .child(div().flex().gap_2().children(buttons)),
            )
            .children(note.map(|n| div().text_xs().text_color(theme::amber()).child(n)))
            .children(
                self.local
                    .error
                    .clone()
                    .map(|e| div().text_xs().text_color(theme::red()).child(e)),
            )
    }
}

/// The backend for the engine's running machine, plus that machine's name.
pub fn backend_of(engine: &Engine) -> Option<(Backend, Option<String>)> {
    local::backend_for(&engine.machines)
}
