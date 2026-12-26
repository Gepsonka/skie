//! Long-running image operations with live progress: pull, push and build.
//!
//! The blocking engine call runs on GPUI's background executor and writes into a mutex-guarded
//! snapshot; a foreground task copies that snapshot into the entity a few times per second, which
//! keeps repaint rate independent of how chatty the engine's stream is.

use std::{
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use gpui::{Context, Entity, ScrollHandle, Task};
use skie_podman::{BuildSpec, Client, PushOptions, TransferProgress};

use crate::engine::Engine;

const UI_TICK: Duration = Duration::from_millis(150);
/// Keeps the build log bounded; the tail is what matters while a build runs.
const MAX_LOG_BYTES: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Running,
    Succeeded,
    Failed(String),
}

impl Status {
    pub const fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    fn from_result(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::Succeeded,
            Err(e) => Self::Failed(e),
        }
    }
}

/// A pull or push as the UI sees it.
#[derive(Clone)]
pub struct TransferView {
    pub title: String,
    pub progress: TransferProgress,
    pub status: Status,
}

#[derive(Clone)]
pub struct BuildView {
    pub title: String,
    pub log: String,
    pub status: Status,
    pub image_id: Option<String>,
    /// First tag of the build, used for the "Run image" shortcut.
    pub tag: Option<String>,
}

#[derive(Clone, Default)]
struct BuildSnapshot {
    log: String,
    image_id: Option<String>,
}

pub struct Transfers {
    pub pull: Option<TransferView>,
    pub push: Option<TransferView>,
    pub build: Option<BuildView>,
    pub build_scroll: ScrollHandle,
    tasks: Vec<Task<()>>,
}

/// What a worker thread shares with the foreground poller.
struct Shared<T> {
    value: T,
    result: Option<Result<(), String>>,
}

type Slot<T> = Arc<Mutex<Shared<T>>>;

fn lock<T>(slot: &Slot<T>) -> MutexGuard<'_, Shared<T>> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Default for Transfers {
    fn default() -> Self {
        Self::new()
    }
}

impl Transfers {
    pub fn new() -> Self {
        Self {
            pull: None,
            push: None,
            build: None,
            build_scroll: ScrollHandle::new(),
            tasks: Vec::new(),
        }
    }

    /// Every kind of transfer with its title and state, always in the same order.
    pub fn jobs(&self) -> [Option<(&str, &Status)>; 3] {
        [
            self.pull.as_ref().map(|t| (t.title.as_str(), &t.status)),
            self.push.as_ref().map(|t| (t.title.as_str(), &t.status)),
            self.build.as_ref().map(|b| (b.title.as_str(), &b.status)),
        ]
    }

    pub fn running(&self) -> usize {
        self.jobs()
            .into_iter()
            .flatten()
            .filter(|(_, status)| status.is_running())
            .count()
    }

    pub fn pulling(&self) -> bool {
        self.pull.as_ref().is_some_and(|t| t.status.is_running())
    }

    pub fn pushing(&self) -> bool {
        self.push.as_ref().is_some_and(|t| t.status.is_running())
    }

    pub fn building(&self) -> bool {
        self.build.as_ref().is_some_and(|b| b.status.is_running())
    }

    pub fn dismiss_pull(&mut self, cx: &mut Context<'_, Self>) {
        if !self.pulling() {
            self.pull = None;
            cx.notify();
        }
    }

    pub fn dismiss_push(&mut self, cx: &mut Context<'_, Self>) {
        if !self.pushing() {
            self.push = None;
            cx.notify();
        }
    }

    pub fn clear_build(&mut self, cx: &mut Context<'_, Self>) {
        if !self.building() {
            self.build = None;
            cx.notify();
        }
    }

    pub fn start_pull(
        &mut self,
        engine: &Entity<Engine>,
        reference: String,
        cx: &mut Context<'_, Self>,
    ) {
        if self.pulling() {
            return;
        }
        let title = format!("Pulling {reference}");
        let Some(client) = engine.read(cx).client() else {
            self.pull = Some(failed(title, "Podman is not connected"));
            cx.notify();
            return;
        };
        self.pull = Some(TransferView {
            title,
            progress: TransferProgress::default(),
            status: Status::Running,
        });
        self.spawn_job(
            engine,
            TransferProgress::default(),
            cx,
            move |slot| {
                // Stored keychain credentials for this registry, if any.
                let auth = crate::keychain::credentials()
                    .auth_for_reference(&reference)
                    .ok()
                    .flatten();
                client
                    .pull_image_with_progress_auth(&reference, auth.as_ref(), |p| {
                        lock(&slot).value = p.clone();
                    })
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
            |this, progress, result| {
                if let Some(view) = &mut this.pull {
                    view.progress = progress;
                    if let Some(r) = result {
                        view.status = Status::from_result(r);
                    }
                }
            },
        );
    }

    pub fn start_push(
        &mut self,
        engine: &Entity<Engine>,
        source: String,
        options: PushOptions,
        cx: &mut Context<'_, Self>,
    ) {
        if self.pushing() {
            return;
        }
        let destination = if options.destination.trim().is_empty() {
            source.clone()
        } else {
            options.destination.trim().to_owned()
        };
        let title = format!("Pushing {destination}");
        let Some(client) = engine.read(cx).client() else {
            self.push = Some(failed(title, "Podman is not connected"));
            cx.notify();
            return;
        };
        self.push = Some(TransferView {
            title,
            progress: TransferProgress::default(),
            status: Status::Running,
        });
        self.spawn_job(
            engine,
            TransferProgress::default(),
            cx,
            move |slot| {
                client
                    .push_image(&source, &options, |p| lock(&slot).value = p.clone())
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            },
            |this, progress, result| {
                if let Some(view) = &mut this.push {
                    view.progress = progress;
                    if let Some(r) = result {
                        view.status = Status::from_result(r);
                    }
                }
            },
        );
    }

    pub fn start_build(
        &mut self,
        engine: &Entity<Engine>,
        spec: BuildSpec,
        cx: &mut Context<'_, Self>,
    ) {
        if self.building() {
            return;
        }
        let tag = spec.tags.first().cloned();
        let title = match &tag {
            Some(t) => format!("Building {t}"),
            None => format!("Building {}", spec.context.display()),
        };
        let Some(client) = engine.read(cx).client() else {
            self.build = Some(BuildView {
                title,
                log: String::new(),
                status: Status::Failed("Podman is not connected".into()),
                image_id: None,
                tag,
            });
            cx.notify();
            return;
        };
        self.build = Some(BuildView {
            title,
            log: String::new(),
            status: Status::Running,
            image_id: None,
            tag,
        });
        self.build_scroll = ScrollHandle::new();
        self.spawn_job(
            engine,
            BuildSnapshot::default(),
            cx,
            move |slot| run_build(&client, &spec, &slot),
            |this, snap, result| {
                let stick = this.build_scroll.max_offset().height + this.build_scroll.offset().y
                    <= gpui::px(24.);
                if let Some(view) = &mut this.build {
                    view.log = snap.log;
                    view.image_id = snap.image_id;
                    if let Some(r) = result {
                        view.status = Status::from_result(r);
                    }
                }
                if stick {
                    this.build_scroll.scroll_to_bottom();
                }
            },
        );
    }

    /// Runs `work` on a background thread and mirrors its shared snapshot into `self` via `apply`
    /// until it finishes, then asks the engine to refresh its image list.
    fn spawn_job<T: Clone + Send + 'static>(
        &mut self,
        engine: &Entity<Engine>,
        initial: T,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(Slot<T>) -> Result<(), String> + Send + 'static,
        apply: impl Fn(&mut Self, T, Option<Result<(), String>>) + 'static,
    ) {
        let slot: Slot<T> = Arc::new(Mutex::new(Shared {
            value: initial,
            result: None,
        }));
        let engine = engine.clone();
        let task = cx.spawn(async move |this, cx| {
            let worker_slot = Arc::clone(&slot);
            let worker = cx.background_executor().spawn(async move {
                let result = work(Arc::clone(&worker_slot));
                lock(&worker_slot).result = Some(result);
            });
            loop {
                cx.background_executor().timer(UI_TICK).await;
                let (value, result) = {
                    let g = lock(&slot);
                    (g.value.clone(), g.result.clone())
                };
                let done = result.is_some();
                let alive = this
                    .update(cx, |this, cx| {
                        apply(this, value, result);
                        cx.notify();
                    })
                    .is_ok();
                if done || !alive {
                    break;
                }
            }
            worker.await;
            engine.update(cx, Engine::refresh).ok();
        });
        self.tasks.push(task);
        cx.notify();
    }
}

fn run_build(client: &Client, spec: &BuildSpec, slot: &Slot<BuildSnapshot>) -> Result<(), String> {
    let outcome = client
        .build_image(spec, |text| {
            let mut g = lock(slot);
            g.value.log.push_str(text);
            if g.value.log.len() > MAX_LOG_BYTES {
                let cut = g.value.log.len() - MAX_LOG_BYTES / 2;
                let cut = (cut..g.value.log.len())
                    .find(|i| g.value.log.is_char_boundary(*i))
                    .unwrap_or(cut);
                g.value.log.drain(..cut);
            }
        })
        .map_err(|e| e.to_string())?;
    lock(slot).value.image_id = outcome.image_id;
    Ok(())
}

fn failed(title: String, message: &str) -> TransferView {
    TransferView {
        title,
        progress: TransferProgress::default(),
        status: Status::Failed(message.to_owned()),
    }
}
