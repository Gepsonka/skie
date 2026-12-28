//! Image workflows: pull progress, tag & push, build from a Containerfile, and the run form.
//!
//! State that survives across frames lives in `Transfers` (long-running jobs) and in the small
//! form structs below; rendering is `impl Skie` like the other pages.

use crate::ui::Clickable as _;
use std::path::{Path, PathBuf};

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, PathPromptOptions, Stateful, Window, div,
    prelude::*, px,
};
use gpui_component::input::{Input, InputState};
use skie_podman::{
    BuildSpec, Credentials, LayerState, NetworkMode, PushOptions, RestartPolicy, RunSpec,
    TransferProgress, split_image_name,
};

use crate::{
    app::{Page, Route, Skie},
    fmt, forms,
    registries::login_for,
    run_options::RunOptions,
    theme,
    transfers::{Status, TransferView},
    ui::{self, Kind, button, card, code_block, eid, empty, page, text_area},
};

// ---------------------------------------------------------------------------------------------
// Small widgets
// ---------------------------------------------------------------------------------------------

pub fn label(text: &str) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .child(text.to_owned())
}

pub fn hint(text: &str) -> Div {
    div()
        .text_xs()
        .text_color(theme::text_faint())
        .child(text.to_owned())
}

pub fn field(title: &str, help: &str, input: &Entity<InputState>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(label(title))
        .child(Input::new(input).border_2())
        .child(hint(help))
}

/// A selectable pill, used for small enumerations (network, restart policy, flags).
pub fn chip(id: impl Into<gpui::SharedString>, text: &str, selected: bool) -> Stateful<Div> {
    div()
        .id(eid(id))
        .px_3()
        .py_1()
        .rounded_md()
        .text_xs()
        .clickable_outlined()
        .border_2()
        .border_color(if selected {
            theme::accent()
        } else {
            theme::border()
        })
        .bg(if selected {
            theme::accent()
        } else {
            theme::surface_hover()
        })
        // A filled chip needs the label colour that goes with the fill (black on pastel neon).
        .when(selected, |d| d.text_color(theme::on_accent()))
        .when(theme::is_neon() && !selected, |d| {
            d.bg(gpui::rgba(0)).text_color(theme::text_dim())
        })
        .when(theme::is_neon(), |d| d.rounded(px(9.)))
        .hover(|s| s.border_color(theme::accent_hover()))
        .child(text.to_owned())
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a fraction clamped to 0..=1 fits f32 (only precision is lost)"
)]
fn progress_bar(fraction: Option<f64>, color: gpui::Rgba) -> Div {
    let bar = div()
        .flex_1()
        .h(px(6.))
        .rounded_full()
        .bg(theme::surface_hover())
        .overflow_hidden();
    match fraction {
        Some(f) => bar.child(
            div()
                .h_full()
                .w(gpui::relative(f.clamp(0.0, 1.0) as f32))
                .rounded_full()
                .bg(color),
        ),
        // Unknown size: a quiet full-width stripe instead of a misleading percentage.
        None => bar.child(div().h_full().w_full().bg(theme::border())),
    }
}

fn layer_label(layer: &skie_podman::Layer) -> String {
    match layer.state {
        LayerState::Pending => "waiting".into(),
        LayerState::Active if layer.total > 0 => format!(
            "{} / {}",
            fmt::bytes(layer.current),
            fmt::bytes(layer.total)
        ),
        LayerState::Active => "transferring…".into(),
        LayerState::Downloaded => "unpacking".into(),
        LayerState::Done if layer.total > 0 => fmt::bytes(layer.total),
        LayerState::Done => "done".into(),
    }
}

const MAX_LAYER_ROWS: usize = 40;

fn progress_summary(p: &TransferProgress) -> String {
    let layers = if p.layers.is_empty() {
        String::new()
    } else {
        format!("{}/{} layers", p.layers_done(), p.layers.len())
    };
    match p.fraction() {
        Some(f) if !p.layers.is_empty() => format!("{layers} · {:.0}%", f * 100.0),
        _ => layers,
    }
}

/// Last `n` lines of `text`, so the log view stays cheap to lay out during a long build.
fn tail_lines(text: &str, n: usize) -> &str {
    let mut count = 0;
    for (i, b) in text.bytes().enumerate().rev() {
        if b == b'\n' {
            count += 1;
            if count > n {
                return &text[i + 1..];
            }
        }
    }
    text
}

// ---------------------------------------------------------------------------------------------
// Run form
// ---------------------------------------------------------------------------------------------

pub struct RunForm {
    pub image: Entity<InputState>,
    pub name: Entity<InputState>,
    pub ports: Entity<InputState>,
    pub env: Entity<InputState>,
    pub command: Entity<InputState>,
    pub volumes: Entity<InputState>,
    pub memory: Entity<InputState>,
    pub cpus: Entity<InputState>,
    pub network: NetworkMode,
    pub restart: RestartPolicy,
    pub remove_on_exit: bool,
    pub interactive: bool,
    pub options: RunOptions,
}

impl RunForm {
    pub fn new(image: &str, window: &mut Window, cx: &mut Context<'_, Skie>) -> Self {
        let input = |window: &mut Window, cx: &mut Context<'_, Skie>, placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        Self {
            image: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(image.to_owned())
                    .placeholder("Image")
            }),
            name: input(window, cx, "optional, e.g. web"),
            ports: input(window, cx, "HOST:CONTAINER, e.g. 8080:80"),
            env: input(window, cx, "KEY=value, ANOTHER=value"),
            command: input(window, cx, "optional, overrides the image command"),
            volumes: input(
                window,
                cx,
                "/Users/me/site:/usr/share/nginx/html:ro, mydata:/var/lib/data",
            ),
            memory: input(window, cx, "optional, e.g. 512m or 2g"),
            cpus: input(window, cx, "optional, e.g. 0.5 or 2"),
            network: NetworkMode::Default,
            restart: RestartPolicy::No,
            remove_on_exit: false,
            interactive: false,
            options: RunOptions::new(window, cx),
        }
    }
}

impl Skie {
    pub fn submit_run(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.run else { return };
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let home = skie_podman::home_dir().map(|h| h.to_string_lossy().into_owned());
        let image = read(&form.image);
        let spec = (|| -> Result<RunSpec, String> {
            if image.is_empty() {
                return Err("Enter an image to run".into());
            }
            let mut spec = RunSpec {
                image: image.clone(),
                name: read(&form.name),
                ports: forms::parse_ports(&read(&form.ports))?,
                env: forms::parse_env(&read(&form.env))?,
                command: forms::split_command(&read(&form.command))?,
                remove_on_exit: form.remove_on_exit,
                mounts: forms::parse_mounts(&read(&form.volumes), home.as_deref())?,
                network: form.network.clone(),
                restart: form.restart,
                memory_bytes: forms::parse_memory(&read(&form.memory))?,
                cpus: forms::parse_cpus(&read(&form.cpus))?,
                interactive: form.interactive,
                ..RunSpec::default()
            };
            form.options.apply(&mut spec, cx)?;
            Ok(spec)
        })();
        match spec {
            Ok(spec) => {
                self.engine.update(cx, |e, cx| {
                    let title = format!("Run container from {}", spec.image);
                    e.run_task(title, vec!["run".into()], cx, move |c| {
                        c.run_container(&spec, true).map(|_| ())
                    });
                });
                self.go(Route::Page(Page::Containers), window, cx);
            }
            Err(msg) => self.engine.update(cx, |e, cx| {
                e.last_error = Some(msg);
                cx.notify();
            }),
        }
    }

    pub fn run_form(&self, cx: &Context<'_, Self>) -> Div {
        let Some(form) = &self.run else {
            return page("Run image", None, div(), empty("Nothing to run", ""));
        };
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("run-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Images), window, cx);
                    },
                )),
            )
            .child(
                button("run-go", "Run container", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.submit_run(window, cx)),
                ),
            );

        let mut networks: Vec<(String, NetworkMode)> = vec![
            ("Default".into(), NetworkMode::Default),
            ("Host".into(), NetworkMode::Host),
            ("None".into(), NetworkMode::None),
        ];
        // "podman" is the default bridge, already covered by "Default".
        networks.extend(
            self.engine
                .read(cx)
                .snapshot
                .networks
                .iter()
                .filter(|n| n.name != "podman")
                .map(|n| (n.name.clone(), NetworkMode::Named(n.name.clone()))),
        );
        let network_chips = networks.into_iter().enumerate().map(|(i, (text, mode))| {
            let selected = form.network == mode;
            chip(format!("run-net-{i}"), &text, selected).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if let Some(f) = &mut this.run {
                        f.network = mode.clone();
                        cx.notify();
                    }
                },
            ))
        });

        let restarts = [
            ("No", RestartPolicy::No),
            ("Always", RestartPolicy::Always),
            ("On failure", RestartPolicy::OnFailure(0)),
            ("Unless stopped", RestartPolicy::UnlessStopped),
        ];
        let restart_chips = restarts.into_iter().enumerate().map(|(i, (text, policy))| {
            chip(format!("run-restart-{i}"), text, form.restart == policy).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if let Some(f) = &mut this.run {
                        f.restart = policy;
                        cx.notify();
                    }
                },
            ))
        });

        let chips_row = |title: &str, help: &str, chips: Div| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(label(title))
                .child(chips)
                .child(hint(help))
        };

        let body = card()
            .max_w(px(640.))
            .gap_4()
            .child(field(
                "Image",
                "Short names like nginx:alpine resolve to docker.io/library/…",
                &form.image,
            ))
            .child(field(
                "Container name",
                "Leave empty for a random name.",
                &form.name,
            ))
            .child(field(
                "Port mappings",
                "Comma-separated HOST:CONTAINER pairs.",
                &form.ports,
            ))
            .child(field(
                "Volumes",
                "SOURCE:/container/path[:ro], comma-separated. /host/path binds; a bare name is a volume.",
                &form.volumes,
            ))
            .child(chips_row(
                "Network",
                "Which network the container joins.",
                div().flex().flex_wrap().gap_2().children(network_chips),
            ))
            .child(field(
                "Environment variables",
                "Comma-separated KEY=value pairs.",
                &form.env,
            ))
            .child(field(
                "Command",
                "Quotes are supported: sh -c 'echo hi'.",
                &form.command,
            ))
            .child(chips_row(
                "Terminal",
                "Keeps a shell such as sh or bash running, like podman run -it.",
                div().flex().child(
                    chip("run-interactive", "Interactive", form.interactive).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(f) = &mut this.run {
                                f.interactive = !f.interactive;
                                cx.notify();
                            }
                        }),
                    ),
                ),
            ))
            .child(chips_row(
                "Restart policy",
                "What Podman does when the container exits.",
                div().flex().flex_wrap().gap_2().children(restart_chips),
            ))
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(div().flex_1().min_w_0().child(field(
                        "Memory limit",
                        "Number with k, m or g.",
                        &form.memory,
                    )))
                    .child(div().flex_1().min_w_0().child(field(
                        "CPU limit",
                        "Number of cores.",
                        &form.cpus,
                    ))),
            )
            .child(chips_row(
                "Cleanup",
                "",
                div().flex().gap_2().child(
                    chip("run-rm", "Remove when it exits", form.remove_on_exit).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            if let Some(f) = &mut this.run {
                                f.remove_on_exit = !f.remove_on_exit;
                                cx.notify();
                            }
                        }),
                    ),
                ),
            ))
            .child(form.options.section(cx));

        page(
            "Run image",
            Some("Create and start a container".into()),
            actions,
            div()
                .id("run-form-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Pull / push progress card
// ---------------------------------------------------------------------------------------------

impl Skie {
    /// The card shown under the pull bar while a pull runs (and after, until dismissed).
    pub fn pull_card(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let view = self.transfers.read(cx).pull.clone()?;
        Some(transfer_card(
            "pull",
            &view,
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.transfers
                    .update(cx, super::transfers::Transfers::dismiss_pull);
            }),
        ))
    }
}

fn transfer_card(
    id: &'static str,
    view: &TransferView,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Div {
    let p = &view.progress;
    let (dot, status_text) = match &view.status {
        Status::Running => (theme::amber(), "In progress".to_owned()),
        Status::Succeeded => (theme::green(), "Done".to_owned()),
        Status::Failed(_) => (theme::red(), "Failed".to_owned()),
    };
    let rows = p.layers.iter().take(MAX_LAYER_ROWS).map(|l| {
        let color = if l.state == LayerState::Done {
            theme::green()
        } else {
            theme::accent()
        };
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(110.))
                    .flex_none()
                    .font_family(ui::MONO)
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child(l.id.clone()),
            )
            .child(progress_bar(l.fraction(), color))
            .child(
                div()
                    .w(px(150.))
                    .flex_none()
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child(layer_label(l)),
            )
    });
    let extra = p.layers.len().saturating_sub(MAX_LAYER_ROWS);
    let latest = p.messages.last().cloned();

    card()
        .flex_none()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .child(view.title.clone()),
                        )
                        .child(ui::badge(status_text, dot))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_dim())
                                .child(progress_summary(p)),
                        ),
                )
                .when(!view.status.is_running(), |d| {
                    d.child(
                        button(format!("dismiss-{id}"), "Dismiss", Kind::Subtle, false)
                            .on_click(on_dismiss),
                    )
                }),
        )
        .child(progress_bar(
            if view.status == Status::Succeeded {
                Some(1.0)
            } else {
                p.fraction()
            },
            if matches!(view.status, Status::Failed(_)) {
                theme::red()
            } else {
                theme::accent()
            },
        ))
        .when(!p.layers.is_empty(), |d| {
            d.child(
                div()
                    .id(eid(format!("{id}-layers")))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(extra > 0, |d| {
                        d.child(hint(&format!("…and {extra} more layers")))
                    }),
            )
        })
        .when_some(latest.filter(|_| view.status.is_running()), |d, m| {
            d.child(hint(&m))
        })
        .when_some(
            match &view.status {
                Status::Failed(e) => Some(e.clone()),
                _ => None,
            },
            |d, e| d.child(div().text_sm().text_color(theme::red()).child(e)),
        )
}

// ---------------------------------------------------------------------------------------------
// Tag & push
// ---------------------------------------------------------------------------------------------

pub struct OpsForm {
    /// The local image being tagged/pushed (a name, or an id for untagged images).
    pub source: String,
    pub tag: Entity<InputState>,
    pub destination: Entity<InputState>,
    pub username: Entity<InputState>,
    pub password: Entity<InputState>,
    pub insecure: bool,
}

impl OpsForm {
    pub fn new(source: &str, window: &mut Window, cx: &mut Context<'_, Skie>) -> Self {
        Self {
            source: source.to_owned(),
            tag: cx.new(|cx| {
                InputState::new(window, cx).placeholder("e.g. myapp:1.0 or quay.io/me/myapp:1.0")
            }),
            destination: cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(source.to_owned())
                    .placeholder("registry.example.com/me/app:tag")
            }),
            username: cx.new(|cx| InputState::new(window, cx).placeholder("optional")),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("optional")
                    .masked(true)
            }),
            insecure: false,
        }
    }
}

impl Skie {
    pub fn submit_tag(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.ops_form else { return };
        let source = form.source.clone();
        let name = form.tag.read(cx).value().trim().to_owned();
        match split_image_name(&name) {
            Ok((repo, tag)) => {
                self.engine.update(cx, |e, cx| {
                    let title = format!("Tag {source} as {repo}:{tag}");
                    e.run_task(title, vec![format!("tag:{source}")], cx, move |c| {
                        c.tag_image(&source, &repo, &tag)
                    });
                });
                self.go(Route::Page(Page::Images), window, cx);
            }
            Err(msg) => self.engine.update(cx, |e, cx| {
                e.last_error = Some(msg);
                cx.notify();
            }),
        }
    }

    pub fn submit_push(&self, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.ops_form else { return };
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let destination = read(&form.destination);
        let username = read(&form.username);
        // Passwords may legitimately start or end with spaces, so they are not trimmed.
        let password = form.password.read(cx).value().to_string();
        if split_image_name(&destination).is_err() {
            self.engine.update(cx, |e, cx| {
                e.last_error = Some("Enter a destination like quay.io/me/app:1.0".into());
                cx.notify();
            });
            return;
        }
        // Typed credentials win; otherwise use the ones saved for that registry on the
        // Registries page (password from the system keychain) or by an extension, else the engine's `podman login`.
        let credentials = if username.is_empty() {
            login_for(&destination, &self.extensions.read(cx).registry_logins()).map(|a| {
                Credentials {
                    username: a.username,
                    password: a.password,
                }
            })
        } else {
            Some(Credentials { username, password })
        };
        let options = PushOptions {
            destination,
            skip_tls_verify: form.insecure,
            credentials,
        };
        let source = form.source.clone();
        let engine = self.engine.clone();
        self.transfers
            .update(cx, |t, cx| t.start_push(&engine, source, options, cx));
    }

    pub fn image_ops(&self, cx: &Context<'_, Self>) -> Div {
        let Some(form) = &self.ops_form else {
            return page("Tag & push", None, div(), empty("No image selected", ""));
        };
        let t = self.transfers.read(cx);
        let pushing = t.pushing();
        let back = button("ops-back", "Back to images", Kind::Subtle, false).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Images), window, cx),
        ));

        let tag_card = card()
            .max_w(px(640.))
            .gap_3()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Tag"),
            )
            .child(field(
                "New name",
                "Adds another name to this image. Use registry/namespace/name:tag to prepare a push.",
                &form.tag,
            ))
            .child(
                div().flex().child(
                    button("ops-tag", "Tag image", Kind::Primary, false).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.submit_tag(window, cx),
                    )),
                ),
            );

        let push_card = card()
            .max_w(px(640.))
            .gap_3()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Push to a registry"),
            )
            .child(field(
                "Destination",
                "Full reference including the registry host. The image is pushed under this name.",
                &form.destination,
            ))
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(div().flex_1().min_w_0().child(field(
                        "Username",
                        "Empty: use the credentials saved on the Registries page, else the engine's `podman login`.",
                        &form.username,
                    )))
                    .child(
                        div()
                            .flex_1()
                            .child(field("Password", "Not stored.", &form.password)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        chip(
                            "ops-insecure",
                            "Skip TLS verification (plain HTTP / self-signed)",
                            form.insecure,
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                if let Some(f) = &mut this.ops_form {
                                    f.insecure = !f.insecure;
                                    cx.notify();
                                }
                            },
                        )),
                    )
                    .child(
                        button(
                            "ops-push",
                            if pushing { "Pushing…" } else { "Push image" },
                            Kind::Primary,
                            pushing,
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit_push(cx))),
                    ),
            );

        let (k8s_ready, k8s_busy, k8s_result) = {
            let k = self.kube.read(cx);
            (k.cluster_running(), k.cluster_busy(), k.last_result())
        };
        let k8s_source = form.source.clone();
        let k8s_card = card()
            .max_w(px(640.))
            .gap_3()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Kubernetes"),
            )
            .child(div().text_xs().text_color(theme::text_dim()).child(
                if k8s_ready {
                    "Loads this image into Skie's local cluster, so pods can use it without a registry (set imagePullPolicy to IfNotPresent or Never)."
                } else {
                    "Enable Kubernetes on the Kubernetes page to load images into the local cluster."
                },
            ))
            .child(
                div().flex().items_center().gap_3().child(
                    button(
                        "ops-load-k8s",
                        if k8s_busy { "Loading…" } else { "Load into Kubernetes" },
                        Kind::Subtle,
                        !k8s_ready || k8s_busy,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let image = k8s_source.clone();
                        this.kube.update(cx, |k, cx| k.load_image(image, cx));
                    })),
                ),
            )
            .children(k8s_result.map(|r| match r {
                Ok(t) => div().text_xs().text_color(theme::green()).child(t),
                Err(e) => div().text_xs().text_color(theme::red()).child(e),
            }));

        let progress = t.push.clone().map(|view| {
            transfer_card(
                "push",
                &view,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.transfers
                        .update(cx, super::transfers::Transfers::dismiss_push);
                }),
            )
            .max_w(px(640.))
        });

        page(
            "Tag & push",
            Some(form.source.clone()),
            back,
            div()
                .id("ops-scroll")
                .flex()
                .flex_col()
                .gap_4()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(tag_card)
                .child(push_card)
                .child(k8s_card)
                .children(progress),
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Build
// ---------------------------------------------------------------------------------------------

pub struct BuildForm {
    pub context: Entity<InputState>,
    pub containerfile: Entity<InputState>,
    pub tags: Entity<InputState>,
    pub args: Entity<InputState>,
    pub target: Entity<InputState>,
    pub platform: Entity<InputState>,
    pub no_cache: bool,
}

impl BuildForm {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Skie>) -> Self {
        let input = |window: &mut Window, cx: &mut Context<'_, Skie>, placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        Self {
            context: input(window, cx, "/path/to/folder containing the Containerfile"),
            containerfile: input(window, cx, "auto-detects Containerfile, then Dockerfile"),
            tags: input(window, cx, "e.g. myapp:1.0, myapp:latest"),
            args: cx.new(|cx| {
                InputState::new(window, cx)
                    .multi_line(true)
                    .placeholder("KEY=value, one per line")
            }),
            target: input(window, cx, "optional stage name"),
            platform: input(window, cx, "optional, e.g. linux/arm64, linux/amd64"),
            no_cache: false,
        }
    }
}

impl Skie {
    /// Opens the native folder chooser and fills in the build context.
    pub fn pick_build_folder(window: &Window, cx: &Context<'_, Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose build context".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(path) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| {
                    this.set_build_context(&path, window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn set_build_context(&self, path: &Path, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.build_form else { return };
        form.context.update(cx, |s, cx| {
            s.set_value(path.display().to_string(), window, cx);
        });
        // Suggest a name from the folder when none was typed yet.
        if form.tags.read(cx).value().trim().is_empty()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
        {
            let slug: String = name
                .to_lowercase()
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                        c
                    } else {
                        '-'
                    }
                })
                .collect();
            if !slug.trim_matches('-').is_empty() {
                form.tags.update(cx, |s, cx| {
                    s.set_value(format!("{slug}:latest"), window, cx);
                });
            }
        }
        cx.notify();
    }

    pub fn submit_build(&self, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.build_form else { return };
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let spec = (|| -> Result<BuildSpec, String> {
            let context = read(&form.context);
            if context.is_empty() {
                return Err("Choose a build context folder".into());
            }
            let context = PathBuf::from(context);
            if !context.is_dir() {
                return Err(format!("{} is not a folder", context.display()));
            }
            let tags = forms::parse_names(&read(&form.tags));
            for t in &tags {
                split_image_name(t).map_err(|e| format!("{t}: {e}"))?;
            }
            let containerfile = read(&form.containerfile);
            let spec = BuildSpec {
                context,
                containerfile: (!containerfile.is_empty()).then(|| PathBuf::from(containerfile)),
                tags,
                build_args: forms::parse_lines_env(&form.args.read(cx).value())?,
                target: Some(read(&form.target)).filter(|t| !t.is_empty()),
                platform: Some(read(&form.platform)).filter(|t| !t.is_empty()),
                no_cache: form.no_cache,
            };
            // Fail fast with a readable message instead of after the engine round trip.
            spec.resolve_containerfile().map_err(|e| e.to_string())?;
            if spec.platforms().len() > 1 && spec.tags.is_empty() {
                return Err("An image for several platforms needs a name".into());
            }
            Ok(spec)
        })();
        match spec {
            Ok(spec) => {
                let engine = self.engine.clone();
                self.transfers
                    .update(cx, |t, cx| t.start_build(&engine, spec, cx));
            }
            Err(msg) => self.engine.update(cx, |e, cx| {
                e.last_error = Some(msg);
                cx.notify();
            }),
        }
    }

    pub fn build_page(&self, cx: &Context<'_, Self>) -> Div {
        let t = self.transfers.read(cx);
        match (&t.build, &self.build_form) {
            (Some(view), _) => {
                let view = view.clone();
                let scroll = t.build_scroll.clone();
                Self::build_log(&view, &scroll, cx)
            }
            (None, Some(form)) => Self::build_form_page(form, cx),
            (None, None) => page("Build image", None, div(), empty("Nothing to build", "")),
        }
    }

    fn build_form_page(form: &BuildForm, cx: &Context<'_, Self>) -> Div {
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("build-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Images), window, cx);
                    },
                )),
            )
            .child(
                button("build-go", "Build image", Kind::Primary, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit_build(cx))),
            );
        let context_row = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(label("Build context"))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&form.context).border_2()))
                    .child(
                        button("build-browse", "Choose folder…", Kind::Subtle, false).on_click(
                            cx.listener(|_, _: &ClickEvent, window, cx| {
                                Self::pick_build_folder(window, cx);
                            }),
                        ),
                    ),
            )
            .child(hint(
                "The folder sent to Podman. Files matched by .containerignore / .dockerignore are left out.",
            ));
        let body = card()
            .max_w(px(640.))
            .gap_4()
            .child(context_row)
            .child(field(
                "Containerfile",
                "Path inside the context. Leave empty to use Containerfile or Dockerfile.",
                &form.containerfile,
            ))
            .child(field(
                "Image name(s)",
                "Comma-separated name:tag values. Untagged builds only get an id.",
                &form.tags,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label("Build arguments"))
                    .child(text_area("build-args", &form.args).h(px(80.)))
                    .child(hint("ARG values, one KEY=value per line.")),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(div().flex_1().min_w_0().child(field(
                        "Target stage",
                        "Stops at this stage of a multi-stage build.",
                        &form.target,
                    )))
                    .child(div().flex_1().min_w_0().child(field(
                        "Platform",
                        "Defaults to the engine's. Several make one multi-platform image.",
                        &form.platform,
                    ))),
            )
            .child(div().flex().child(
                chip("build-nocache", "Ignore the build cache", form.no_cache).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        if let Some(f) = &mut this.build_form {
                            f.no_cache = !f.no_cache;
                            cx.notify();
                        }
                    }),
                ),
            ));
        page(
            "Build image",
            Some("From a Containerfile or Dockerfile".into()),
            actions,
            div()
                .id("build-form-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        )
    }

    fn build_log(
        view: &crate::transfers::BuildView,
        scroll: &gpui::ScrollHandle,
        cx: &Context<'_, Self>,
    ) -> Div {
        let (dot, status_text) = match &view.status {
            Status::Running => (theme::amber(), "Building…".to_owned()),
            Status::Succeeded => (theme::green(), "Build finished".to_owned()),
            Status::Failed(_) => (theme::red(), "Build failed".to_owned()),
        };
        let running = view.status.is_running();
        let run_ref = view.tag.clone();
        let actions = div()
            .flex()
            .gap_2()
            .when(!running, |d| {
                d.child(
                    button("build-again", "Edit & rebuild", Kind::Subtle, false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.transfers
                                .update(cx, super::transfers::Transfers::clear_build);
                        }),
                    ),
                )
            })
            .when_some(
                run_ref.filter(|_| view.status == Status::Succeeded),
                |d, tag| {
                    d.child(
                        button("build-run", "Run image", Kind::Primary, false).on_click(
                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.go(Route::Run(tag.clone()), window, cx);
                            }),
                        ),
                    )
                },
            )
            .child(
                button("build-images", "Images", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Images), window, cx);
                    },
                )),
            );
        let footer = match &view.status {
            Status::Failed(e) => Some((theme::red(), e.clone())),
            Status::Succeeded => view
                .image_id
                .as_ref()
                .map(|id| (theme::green(), format!("Image {}", &id[..12.min(id.len())]))),
            Status::Running => None,
        };
        let text = if view.log.is_empty() {
            "Sending build context to Podman…"
        } else {
            tail_lines(&view.log, 2000)
        };
        page(
            "Build image",
            Some(view.title.clone()),
            actions,
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .child(ui::badge(status_text, dot))
                .child(code_block("build-log", text, scroll))
                .children(footer.map(|(color, text)| {
                    div().flex_none().text_sm().text_color(color).child(text)
                })),
        )
    }
}
