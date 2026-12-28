//! State and helpers shared by the pod, volume and network pages (forms, detail tabs, async
//! loading, clipboard/save). The pages themselves live in `pods.rs`, `volumes.rs`, `networks.rs`.

use crate::ui::Clickable as _;
use std::{collections::HashSet, path::PathBuf};

use gpui::{
    ClickEvent, ClipboardItem, Context, Div, Entity, FontWeight, PathPromptOptions, ScrollHandle,
    Stateful, Task, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use skie_extensions::ImageReport;
use skie_podman::{Client, DiskUsage, HistoryEntry, PlatformImage, models::Image};

use crate::{
    app::{Route, Skie},
    archives::ImportForm,
    container_tools::NameForm,
    copy_files::CopyForm,
    limits::LimitsForm,
    secrets::SecretForm,
    sort::List,
    theme,
    ui::{Kind, button, card, code_block, eid, empty},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum ResTab {
    #[default]
    Summary,
    Kube,
    /// How an image was built.
    History,
    /// What extensions think of an image.
    Checks,
    Inspect,
}

pub struct PodForm {
    pub name: Entity<InputState>,
    pub ports: Entity<InputState>,
    /// Ids of existing containers to move into the new pod.
    pub selected: HashSet<String>,
}

pub struct KubeForm {
    pub yaml: Entity<InputState>,
    pub start: bool,
}

pub struct VolumeForm {
    pub name: Entity<InputState>,
    pub driver: Entity<InputState>,
    pub labels: Entity<InputState>,
}

pub struct NetworkForm {
    pub name: Entity<InputState>,
    pub driver: Entity<InputState>,
    pub subnet: Entity<InputState>,
    pub gateway: Entity<InputState>,
    pub labels: Entity<InputState>,
    pub dns_servers: Entity<InputState>,
    pub dns: bool,
    pub internal: bool,
    pub ipv6: bool,
}

/// Everything the three resource sections keep between frames. Reset on every navigation.
#[derive(Default)]
pub struct Resources {
    pub pod_form: Option<PodForm>,
    pub kube_form: Option<KubeForm>,
    pub volume_form: Option<VolumeForm>,
    /// The archive picked to be unpacked into the volume being viewed, until it is confirmed.
    pub volume_import: Option<PathBuf>,
    pub network_form: Option<NetworkForm>,
    /// The DNS servers of the open network, while they are being changed.
    pub dns_form: Option<Entity<InputState>>,
    pub import_form: Option<ImportForm>,
    pub secret_form: Option<SecretForm>,
    pub name_form: Option<NameForm>,
    pub copy_form: Option<CopyForm>,
    pub limits_form: Option<LimitsForm>,
    pub disk: Option<Result<DiskUsage, String>>,
    pub disk_loading: bool,
    pub tab: ResTab,
    pub inspect: Option<Result<String, String>>,
    pub history: Option<Result<Vec<HistoryEntry>, String>>,
    /// What a multi-platform image has images for; empty for an ordinary one.
    pub platforms: Option<Result<Vec<PlatformImage>, String>>,
    /// The long history step that is shown in full, by row.
    pub history_open: Option<usize>,
    /// What each extension that checks images found; `None` until all have answered.
    pub checks: Option<Vec<ImageReport>>,
    pub kube: Option<Result<String, String>>,
    /// Include a Service object when generating Kubernetes YAML.
    pub kube_service: bool,
    /// `(container id, name)` of the containers using the volume / network being viewed.
    pub users: Option<Result<Vec<(String, String)>, String>>,
    pub inspect_scroll: ScrollHandle,
    pub kube_scroll: ScrollHandle,
    /// One-line result of the last action (prune, play kube, save…), shown above the content.
    pub notice: Option<String>,
    /// The list whose prune question is open (see `prune.rs`).
    pub prune: Option<List>,
    tasks: Vec<Task<()>>,
}

/// The image `key` stands for: an id, or a name as Podman lists it.
pub fn find_image<'a>(images: &'a [Image], key: &str) -> Option<&'a Image> {
    images
        .iter()
        .find(|image| image.id == key || image.repo_tags.iter().any(|tag| tag == key))
}

pub fn input(
    window: &mut Window,
    cx: &mut Context<'_, Skie>,
    placeholder: &str,
) -> Entity<InputState> {
    let placeholder = placeholder.to_owned();
    cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
}

/// A labelled input with a hint line underneath (same look as the Run image form).
pub fn form_field(label: &str, hint: &str, input: &Entity<InputState>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .child(label.to_owned()),
        )
        .child(Input::new(input).border_2())
        .child(
            div()
                .text_xs()
                .text_color(theme::text_faint())
                .child(hint.to_owned()),
        )
}

/// A checkbox-style toggle row; the caller attaches `on_click`.
pub fn check(id: impl Into<String>, label: &str, on: bool) -> Stateful<Div> {
    let id = id.into();
    let selector = id.clone();
    div()
        .id(eid(id))
        .debug_selector(move || selector)
        .flex()
        .items_center()
        .gap_2()
        .clickable()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size_4()
                .flex_none()
                .rounded_sm()
                .border_2()
                .border_color(if on { theme::accent() } else { theme::border() })
                .bg(if on {
                    theme::accent()
                } else {
                    theme::surface()
                })
                .text_xs()
                .child(if on { "✓" } else { "" }),
        )
        .child(div().text_sm().child(label.to_owned()))
}

pub fn form_card() -> Div {
    card().max_w(px(640.)).gap_4()
}

impl Skie {
    /// Called from `go()`: builds the forms for a create route and starts loading detail data.
    pub(crate) fn enter_resource_route(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match self.route.clone() {
            Route::PodCreate => {
                self.res.pod_form = Some(PodForm {
                    name: input(window, cx, "e.g. web"),
                    ports: input(window, cx, "HOST:CONTAINER, e.g. 8080:80"),
                    selected: HashSet::new(),
                });
            }
            Route::PlayKube => {
                let yaml = cx.new(|cx| {
                    InputState::new(window, cx).multi_line(true).placeholder(
                        "Paste Kubernetes YAML (Pod, Deployment, PersistentVolumeClaim…) here",
                    )
                });
                self.res.kube_form = Some(KubeForm { yaml, start: true });
            }
            Route::VolumeCreate => {
                self.res.volume_form = Some(VolumeForm {
                    name: input(window, cx, "optional; Podman picks a random name if empty"),
                    driver: input(window, cx, "local"),
                    labels: input(window, cx, "key=value, another=value"),
                });
            }
            Route::NetworkCreate => {
                self.res.network_form = Some(NetworkForm {
                    name: input(window, cx, "e.g. backend"),
                    driver: input(window, cx, "bridge"),
                    subnet: input(window, cx, "optional, e.g. 10.89.0.0/24"),
                    gateway: input(window, cx, "optional, e.g. 10.89.0.1"),
                    labels: input(window, cx, "key=value, another=value"),
                    dns_servers: input(window, cx, "optional, e.g. 1.1.1.1, 9.9.9.9"),
                    dns: true,
                    internal: false,
                    ipv6: false,
                });
            }
            Route::SecretCreate(_) => self.res.secret_form = Some(SecretForm::new(window, cx)),
            Route::ImageLoad => self.res.import_form = Some(ImportForm::new(window, cx)),
            Route::ImageDetail(id) => {
                let (i, h) = (id.clone(), id.clone());
                let p = id.clone();
                self.load(
                    cx,
                    move |c| {
                        if c.is_multi_platform(&i) {
                            c.inspect_multi_platform(&i)
                        } else {
                            c.inspect_image(&i)
                        }
                    },
                    |r, v| r.inspect = Some(v),
                );
                self.load(
                    cx,
                    move |c| {
                        if c.is_multi_platform(&p) {
                            c.platforms(&p)
                        } else {
                            Ok(Vec::new())
                        }
                    },
                    |r, v| r.platforms = Some(v),
                );
                self.load(cx, move |c| c.image_history(&h), |r, v| r.history = Some(v));
                self.load(
                    cx,
                    move |c| {
                        // The route may hold a name; containers only say which id they run.
                        let images = c.images()?;
                        let image = images
                            .iter()
                            .find(|i| i.id == id || i.repo_tags.contains(&id));
                        let users = c.containers()?.into_iter().filter(|c| {
                            image.is_some_and(|i| {
                                i.id.trim_start_matches("sha256:")
                                    == c.image_id.trim_start_matches("sha256:")
                            })
                        });
                        Ok(users.map(|c| (c.id.clone(), c.name().to_owned())).collect())
                    },
                    |r, v| r.users = Some(v),
                );
            }
            Route::Pod(id) => {
                let i = id;
                self.load(cx, move |c| c.inspect_pod(&i), |r, v| r.inspect = Some(v));
            }
            Route::Volume(name) => {
                let n = name.clone();
                self.load(
                    cx,
                    move |c| c.inspect_volume(&n),
                    |r, v| r.inspect = Some(v),
                );
                self.load(
                    cx,
                    move |c| {
                        c.containers_using_volume(&name).map(|cs| {
                            cs.iter()
                                .map(|c| (c.id.clone(), c.name().to_owned()))
                                .collect()
                        })
                    },
                    |r, v| r.users = Some(v),
                );
            }
            Route::Network(name) => {
                let n = name.clone();
                self.load(
                    cx,
                    move |c| c.inspect_network(&n),
                    |r, v| r.inspect = Some(v),
                );
                self.load(
                    cx,
                    move |c| {
                        c.containers_on_network(&name).map(|cs| {
                            cs.iter()
                                .map(|c| (c.id.clone(), c.name().to_owned()))
                                .collect()
                        })
                    },
                    |r, v| r.users = Some(v),
                );
            }
            _ => {}
        }
    }

    /// Runs blocking `work` on a background thread and stores the result via `store`.
    /// The task is dropped (cancelled) on the next navigation.
    pub(crate) fn load<T: Send + 'static>(
        &mut self,
        cx: &Context<'_, Self>,
        work: impl FnOnce(Client) -> skie_podman::Result<T> + Send + 'static,
        store: impl FnOnce(&mut Resources, Result<T, String>) + 'static,
    ) {
        let task = cx.spawn(async move |this, cx| {
            // The engine may still be connecting (e.g. right after startup): wait a few seconds.
            let mut client = None;
            for _ in 0..40 {
                client = this
                    .update(cx, |this, cx| this.engine.read(cx).client())
                    .ok()
                    .flatten();
                if client.is_some() {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
            }
            let result = match client {
                Some(client) => cx
                    .background_executor()
                    .spawn(async move { work(client) })
                    .await
                    .map_err(|e| e.to_string()),
                None => Err("Podman is not connected".to_owned()),
            };
            this.update(cx, |this, cx| {
                store(&mut this.res, result);
                cx.notify();
            })
            .ok();
        });
        self.res.tasks.push(task);
    }

    /// An engine operation with a result: marks `key` busy, runs `work` in the background,
    /// reports failures as a toast, refreshes the snapshot, and calls `done` on success.
    pub(crate) fn res_op<T: Send + 'static, E: std::fmt::Display + Send + 'static>(
        &self,
        key: impl Into<String>,
        window: &Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(Client) -> Result<T, E> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<'_, Self>) + 'static,
    ) {
        let Some(client) = self.engine.read(cx).client() else {
            self.toast_error("Podman is not connected", cx);
            return;
        };
        let key = key.into();
        let fresh = self.engine.update(cx, |e, cx| {
            let fresh = e.busy.insert(key.clone());
            cx.notify();
            fresh
        });
        if !fresh {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { work(client) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.engine.update(cx, |e, cx| {
                    e.busy.remove(&key);
                    if let Err(err) = &result {
                        e.last_error = Some(err.to_string());
                    }
                    e.refresh(cx);
                    cx.notify();
                });
                if let Ok(value) = result {
                    done(this, value, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn toast_error(&self, msg: impl Into<String>, cx: &mut Context<'_, Self>) {
        let msg = msg.into();
        self.engine.update(cx, |e, cx| {
            e.last_error = Some(msg);
            cx.notify();
        });
    }

    pub fn set_res_tab(&mut self, tab: ResTab, cx: &mut Context<'_, Self>) {
        self.res.tab = tab;
        if tab == ResTab::Kube && self.res.kube.is_none() {
            self.load_kube(cx);
        }
        if tab == ResTab::Checks && self.res.checks.is_none() {
            self.check_image(cx);
        }
        cx.notify();
    }

    /// Has the extensions look at the image being viewed.
    pub fn check_image(&mut self, cx: &mut Context<'_, Self>) {
        let Route::ImageDetail(key) = &self.route else {
            return;
        };
        let Some(image) = find_image(&self.engine.read(cx).snapshot.images, key).cloned() else {
            return;
        };
        self.res.checks = None;
        let host = self.extensions.read(cx).host();
        let task = cx.spawn(async move |this, cx| {
            let reports = cx
                .background_executor()
                .spawn(async move { host.check_image(&image) })
                .await;
            this.update(cx, |this, cx| {
                this.res.checks = Some(reports);
                cx.notify();
            })
            .ok();
        });
        self.res.tasks.push(task);
        cx.notify();
    }

    /// Kubernetes YAML of the pod or container `name`, to copy or save.
    pub fn kube_panel(&self, name: &str, cx: &Context<'_, Self>) -> Div {
        let service = check("kube-service", "Include a Service", self.res.kube_service).on_click(
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.res.kube_service = !this.res.kube_service;
                this.load_kube(cx);
                cx.notify();
            }),
        );
        Self::text_panel(
            cx,
            "kube",
            &self.res.kube,
            &self.res.kube_scroll,
            "Kubernetes YAML",
            format!("{name}.yaml"),
            Some(service),
        )
    }

    /// (Re)generates Kubernetes YAML for the pod or container being viewed.
    pub fn load_kube(&mut self, cx: &Context<'_, Self>) {
        let (Route::Pod(id) | Route::Container(id)) = self.route.clone() else {
            return;
        };
        let service = self.res.kube_service;
        self.res.kube = None;
        self.load(
            cx,
            move |c| c.generate_kube(&id, service),
            |r, v| r.kube = Some(v),
        );
    }

    pub fn copy_text(&mut self, text: String, cx: &mut Context<'_, Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.res.notice = Some("Copied to the clipboard.".into());
        cx.notify();
    }

    /// Asks where to save `text` and writes it there.
    pub fn save_text(&mut self, suggested: &str, text: String, cx: &Context<'_, Self>) {
        let dir = skie_podman::home_dir().unwrap_or_else(std::env::temp_dir);
        let picked = cx.prompt_for_new_path(&dir, Some(suggested));
        let task = cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            let target = path.clone();
            let written = cx
                .background_executor()
                .spawn(async move { std::fs::write(&target, text) })
                .await;
            this.update(cx, |this, cx| {
                match written {
                    Ok(()) => this.res.notice = Some(format!("Saved {}", path.display())),
                    Err(e) => {
                        this.toast_error(format!("Couldn't save {}: {e}", path.display()), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.res.tasks.push(task);
    }

    /// Lets the user pick a YAML file and loads it into the Play Kube editor.
    pub fn pick_kube_file(&mut self, window: &Window, cx: &Context<'_, Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let p = path.clone();
            let text = cx
                .background_executor()
                .spawn(async move { std::fs::read_to_string(&p) })
                .await;
            this.update_in(cx, |this, window, cx| {
                match text {
                    Ok(text) => {
                        if let Some(form) = &this.res.kube_form {
                            form.yaml.update(cx, |s, cx| s.set_value(text, window, cx));
                        }
                    }
                    Err(e) => {
                        this.toast_error(format!("Couldn't read {}: {e}", path.display()), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self.res.tasks.push(task);
    }

    /// The result banner shown above a page's content, if any.
    pub fn notice_bar(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let text = self.res.notice.clone()?;
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .rounded_lg()
                .bg(theme::surface())
                .border_2()
                .border_color(theme::accent())
                .text_sm()
                .child(div().flex_1().min_w_0().child(text))
                .child(
                    button("dismiss-notice", "Dismiss", Kind::Subtle, false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.res.notice = None;
                            cx.notify();
                        },
                    )),
                ),
        )
    }

    /// Tab strip for the detail pages.
    pub fn res_tabs(&self, cx: &Context<'_, Self>, tabs: &[(ResTab, &'static str)]) -> Div {
        div()
            .flex()
            .gap_1()
            .children(tabs.iter().map(|&(tab, name)| {
                let active = self.res.tab == tab;
                div()
                    .id(eid(format!("res-tab-{name}")))
                    .debug_selector(move || format!("res-tab-{name}"))
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .text_sm()
                    .clickable()
                    .text_color(if active {
                        theme::text()
                    } else {
                        theme::text_dim()
                    })
                    .when(active, |d| d.bg(theme::surface_hover()))
                    .hover(|s| s.bg(theme::surface_hover()))
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.set_res_tab(tab, cx)),
                    )
                    .child(name)
            }))
    }

    /// A code viewer for loaded text with Copy / Save… buttons. `left` goes at the start of the
    /// toolbar (e.g. an options toggle). `empty_hint` explains an empty result.
    #[allow(
        clippy::too_many_arguments,
        clippy::ref_option,
        reason = "a view builder: every argument is a distinct piece of page state held by reference"
    )]
    pub fn text_panel(
        cx: &Context<'_, Self>,
        id: &'static str,
        data: &Option<Result<String, String>>,
        scroll: &ScrollHandle,
        what: &str,
        file_name: String,
        left: Option<Stateful<Div>>,
    ) -> Div {
        let text = match data {
            None => Err((format!("Loading {what}…"), String::new())),
            Some(Err(e)) => Err((format!("Couldn't load {what}"), e.clone())),
            Some(Ok(t)) => Ok(t.clone()),
        };
        let ready = text.is_ok();
        let (copy_text, save_text) = (
            text.clone().unwrap_or_default(),
            text.clone().unwrap_or_default(),
        );
        let toolbar = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .child(div().children(left))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(format!("{id}-copy"), "Copy", Kind::Subtle, !ready).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.copy_text(copy_text.clone(), cx);
                            }),
                        ),
                    )
                    .child(
                        button(format!("{id}-save"), "Save…", Kind::Subtle, !ready).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.save_text(&file_name, save_text.clone(), cx);
                            }),
                        ),
                    ),
            );
        let body = match text {
            Ok(t) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(code_block(id, &t, scroll)),
            Err((title, hint)) => empty(&title, &hint),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(toolbar)
            .child(body)
    }

    /// "Used by" list for volume / network details: containers link to their detail page.
    pub fn used_by(
        &self,
        cx: &Context<'_, Self>,
        engine: &crate::engine::Engine,
        what: &str,
    ) -> Div {
        let body = match &self.res.users {
            None => div()
                .text_sm()
                .text_color(theme::text_faint())
                .child("Loading…"),
            Some(Err(e)) => div().text_sm().text_color(theme::red()).child(e.clone()),
            Some(Ok(users)) if users.is_empty() => div()
                .text_sm()
                .text_color(theme::text_faint())
                .child(format!(
                    "Not used by any container — safe to prune or delete this {what}."
                )),
            Some(Ok(users)) => {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(users.iter().map(|(id, name)| {
                        let known = engine.snapshot.containers.iter().any(|c| &c.id == id);
                        let open = id.clone();
                        if known {
                            div()
                                .id(eid(format!("user-{id}")))
                                .clickable()
                                .text_color(theme::accent_text())
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.go(Route::Container(open.clone()), window, cx);
                                }))
                                .child(name.clone())
                                .into_any_element()
                        } else {
                            // Pod infra containers aren't listed in the app.
                            div()
                                .text_color(theme::text_dim())
                                .child(format!("{name} (infra)"))
                                .into_any_element()
                        }
                    }))
            }
        };
        card()
            .flex_none()
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child("USED BY"),
            )
            .child(body)
    }
}
