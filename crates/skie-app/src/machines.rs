//! The Podman Machines page: list, create, edit resources, set default, remove — plus the
//! first-run onboarding pieces (install guidance, "create your first machine").
//!
//! State lives in its own `MachinesView` entity so the shared `Skie` root only needs one field.

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, IntoElement, PathPromptOptions, Render,
    Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    checkbox::Checkbox,
    input::{Input, InputState},
};
use skie_podman::machine::{self, Machine, MachineResources, MachineSpec, machine_image};

use crate::{
    engine::{Connection, Engine},
    fmt, theme,
    ui::{Kind, badge, button, card, empty, page},
};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// Prefix of the engine busy keys used while a machine is being created.
const CREATE_KEY: &str = "machine-create:";

/// Which form is open: creating a new machine, or editing an existing one.
#[derive(Clone, PartialEq)]
enum FormKind {
    Create,
    Edit { name: String, current_disk_gib: u64 },
}

pub struct MachinesView {
    engine: Entity<Engine>,
    form: Option<FormKind>,
    name: Entity<InputState>,
    cpus: Entity<InputState>,
    memory: Entity<InputState>,
    disk: Entity<InputState>,
    image: Entity<InputState>,
    rootful: bool,
    start_now: bool,
    user_mode_networking: bool,
    form_error: Option<String>,
    confirm_remove: Option<String>,
    _sub: Subscription,
}

impl MachinesView {
    pub fn new(engine: Entity<Engine>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let input = |cx: &mut Context<'_, Self>, window: &mut Window, ph: &str| {
            let ph = ph.to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(ph))
        };
        let defaults = MachineSpec::default();
        Self {
            name: input(cx, window, "e.g. podman-machine-default"),
            cpus: input(cx, window, "CPUs"),
            memory: input(cx, window, "MiB"),
            disk: input(cx, window, "GiB"),
            image: input(cx, window, "optional, e.g. quay.io/podman/machine-os:5.8"),
            rootful: defaults.rootful,
            start_now: defaults.start_now,
            user_mode_networking: defaults.user_mode_networking,
            form: None,
            form_error: None,
            confirm_remove: None,
            _sub: cx.observe(&engine, |_, _, cx| cx.notify()),
            engine,
        }
    }

    /// Fills the open form and submits it, as typing the fields and pressing Create would.
    #[cfg(test)]
    pub(crate) fn fill_and_submit(
        &mut self,
        name: &str,
        cpus: u32,
        memory_mib: u64,
        disk_gib: u64,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.set_inputs(name, cpus, memory_mib, disk_gib, window, cx);
        self.submit(cx);
    }

    #[cfg(test)]
    pub(crate) fn form_error(&self) -> Option<&str> {
        self.form_error.as_deref()
    }

    #[cfg(test)]
    pub(crate) const fn form_is_open(&self) -> bool {
        self.form.is_some()
    }

    fn set_inputs(
        &self,
        name: &str,
        cpus: u32,
        memory_mib: u64,
        disk_gib: u64,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let set = |input: &Entity<InputState>, v: String, window: &mut Window, cx: &mut _| {
            input.update(cx, |s, cx| s.set_value(v, window, cx));
        };
        set(&self.name, name.to_owned(), window, cx);
        set(&self.cpus, cpus.to_string(), window, cx);
        set(&self.memory, memory_mib.to_string(), window, cx);
        set(&self.disk, disk_gib.to_string(), window, cx);
    }

    pub(crate) fn set_image(&self, image: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        let image = image.to_owned();
        self.image
            .update(cx, |input, cx| input.set_value(image, window, cx));
    }

    /// Lets the user pick the file a machine starts from.
    fn choose_image(window: &Window, cx: &Context<'_, Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.first()
            {
                this.update_in(cx, |this, window, cx| {
                    this.set_image(&path.display().to_string(), window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// Opens the "create machine" form with sensible defaults. Also used by onboarding.
    #[allow(
        clippy::maybe_infinite_iter,
        reason = "`find` stops at the first free machine name"
    )]
    pub fn open_create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let d = MachineSpec::default();
        // Suggest a free name if the default one is taken.
        let taken = |n: &str| self.engine.read(cx).machines.iter().any(|m| m.name == n);
        let name = if taken(&d.name) {
            (2..)
                .map(|i| format!("podman-machine-{i}"))
                .find(|n| !taken(n))
                .unwrap_or_default()
        } else {
            d.name.clone()
        };
        self.set_inputs(&name, d.cpus, d.memory_mib, d.disk_gib, window, cx);
        self.rootful = d.rootful;
        self.start_now = d.start_now;
        self.user_mode_networking = d.user_mode_networking;
        self.set_image("", window, cx);
        self.form_error = None;
        self.confirm_remove = None;
        self.form = Some(FormKind::Create);
        cx.notify();
    }

    fn open_edit(&mut self, m: &Machine, window: &mut Window, cx: &mut Context<'_, Self>) {
        let disk_gib = m.disk_size / GIB;
        self.set_inputs(&m.name, m.cpus, m.memory / MIB, disk_gib, window, cx);
        self.rootful = m.rootful;
        self.form_error = None;
        self.confirm_remove = None;
        self.form = Some(FormKind::Edit {
            name: m.name.clone(),
            current_disk_gib: disk_gib,
        });
        cx.notify();
    }

    fn close_form(&mut self, cx: &mut Context<'_, Self>) {
        self.form = None;
        self.form_error = None;
        cx.notify();
    }

    fn read(input: &Entity<InputState>, cx: &Context<'_, Self>) -> String {
        input.read(cx).value().trim().to_owned()
    }

    /// Reads and validates the numeric fields shared by both forms.
    fn read_resources(&self, cx: &Context<'_, Self>) -> Result<(u32, u64, u64), String> {
        let num = |input: &Entity<InputState>, label: &str| {
            Self::read(input, cx)
                .parse::<u64>()
                .map_err(|_err| format!("{label} must be a whole number"))
        };
        let cpus = u32::try_from(num(&self.cpus, "CPUs")?).map_err(|_err| "Too many CPUs")?;
        Ok((
            cpus,
            num(&self.memory, "Memory")?,
            num(&self.disk, "Disk size")?,
        ))
    }

    fn submit(&mut self, cx: &mut Context<'_, Self>) {
        let Some(kind) = self.form.clone() else {
            return;
        };
        let result = self
            .read_resources(cx)
            .and_then(|(cpus, memory_mib, disk_gib)| match kind {
                FormKind::Create => {
                    let spec = MachineSpec {
                        name: Self::read(&self.name, cx),
                        cpus,
                        memory_mib,
                        disk_gib,
                        rootful: self.rootful,
                        start_now: self.start_now,
                        image: machine_image(&Self::read(&self.image, cx))?,
                        user_mode_networking: self.user_mode_networking,
                    };
                    spec.validate()?;
                    if self
                        .engine
                        .read(cx)
                        .machines
                        .iter()
                        .any(|m| m.name == spec.name)
                    {
                        return Err(format!("A machine named “{}” already exists", spec.name));
                    }
                    Ok((format!("{CREATE_KEY}{}", spec.name), Op::Create(spec)))
                }
                FormKind::Edit {
                    name,
                    current_disk_gib,
                } => {
                    if disk_gib < current_disk_gib {
                        return Err(format!(
                            "Disk size can only grow (currently {current_disk_gib} GiB)"
                        ));
                    }
                    let res = MachineResources {
                        cpus,
                        memory_mib,
                        disk_gib,
                        rootful: self.rootful,
                    };
                    res.validate()?;
                    Ok((format!("machine:{name}"), Op::Set(name, res)))
                }
            });
        match result {
            Err(e) => {
                self.form_error = Some(e);
                cx.notify();
            }
            Ok((key, op)) => {
                self.close_form(cx);
                self.engine.update(cx, |e, cx| {
                    e.machine_op(key, cx, move || match op {
                        Op::Create(spec) => machine::create_machine(&spec),
                        Op::Set(name, res) => machine::set_machine_resources(&name, &res),
                    });
                });
            }
        }
    }

    fn remove(&mut self, name: String, cx: &mut Context<'_, Self>) {
        self.confirm_remove = None;
        self.engine.update(cx, |e, cx| {
            e.machine_op(format!("machine:{name}"), cx, move || {
                machine::remove_machine(&name)
            });
        });
        cx.notify();
    }

    fn make_default(&self, m: &Machine, cx: &mut Context<'_, Self>) {
        let (name, rootful) = (m.name.clone(), m.rootful);
        self.engine.update(cx, |e, cx| {
            e.machine_op(format!("machine:{name}"), cx, move || {
                machine::set_default_connection(&name, rootful)
            });
        });
    }

    fn field(label: &str, hint: &str, input: &Entity<InputState>) -> Div {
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

    fn form_view(&self, kind: &FormKind, cx: &Context<'_, Self>) -> Div {
        let creating = *kind == FormKind::Create;
        let title = match kind {
            FormKind::Create => "Create a Podman machine".to_owned(),
            FormKind::Edit { name, .. } => format!("Edit “{name}”"),
        };
        let this = cx.entity();
        let toggle =
            |id: &'static str, label: &'static str, checked: bool, set: fn(&mut Self, bool)| {
                let this = this.clone();
                Checkbox::new(id)
                    .label(label)
                    .checked(checked)
                    .on_click(move |v, _, cx| {
                        let v = *v;
                        this.update(cx, |t, cx| {
                            set(t, v);
                            cx.notify();
                        });
                    })
            };
        card()
            .max_w(px(640.))
            .gap_4()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .children(
                creating
                    .then(|| Self::field("Name", "Letters, digits, `_`, `.` and `-`.", &self.name)),
            )
            .child(Self::field(
                "CPUs",
                "Virtual CPUs given to the machine.",
                &self.cpus,
            ))
            .child(Self::field(
                "Memory (MiB)",
                "4096 MiB = 4 GiB.",
                &self.memory,
            ))
            .child(Self::field(
                "Disk size (GiB)",
                if creating {
                    "Allocated lazily; can be increased later but never shrunk."
                } else {
                    "Can only be increased."
                },
                &self.disk,
            ))
            .children(creating.then(|| {
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .child(
                        Self::field(
                            "Image",
                            "A file, a URL or an image in a registry. Empty for the one that goes with your Podman.",
                            &self.image,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(
                        button("machine-image-choose", "Choose file…", Kind::Subtle, false)
                            .mt_6()
                            .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                                Self::choose_image(window, cx);
                            })),
                    )
            }))
            .child(toggle(
                "machine-rootful",
                "Rootful (run containers as root inside the VM)",
                self.rootful,
                |t, v| t.rootful = v,
            ))
            .children(creating.then(|| {
                toggle(
                    "machine-now",
                    "Start the machine after creating it",
                    self.start_now,
                    |t, v| t.start_now = v,
                )
            }))
            .children((creating && cfg!(windows)).then(|| {
                toggle(
                    "machine-user-mode",
                    "User-mode networking (helps with some VPNs)",
                    self.user_mode_networking,
                    |t, v| t.user_mode_networking = v,
                )
            }))
            .children(
                self.form_error
                    .clone()
                    .map(|e| div().text_sm().text_color(theme::red()).child(e)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "machine-form-submit",
                            if creating {
                                "Create machine"
                            } else {
                                "Save changes"
                            },
                            Kind::Primary,
                            false,
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx))),
                    )
                    .child(
                        button("machine-form-cancel", "Cancel", Kind::Subtle, false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.close_form(cx)),
                        ),
                    ),
            )
    }

    fn machine_card(&self, m: &Machine, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let name = m.name.clone();
        let working = engine.is_busy(&format!("machine:{name}"));
        let busy = working || m.starting;
        let (color, label) = if working {
            (theme::amber(), "Working…")
        } else if m.starting {
            (theme::amber(), "Starting")
        } else if m.running {
            (theme::green(), "Running")
        } else {
            (theme::gray(), "Stopped")
        };
        let running = m.running;
        let confirming = self.confirm_remove.as_deref() == Some(name.as_str());

        let actions = if confirming {
            let (n1, n2) = (name.clone(), name);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::red())
                        .child("Delete this VM and everything in it?"),
                )
                .child(
                    button(
                        format!("machine-confirm-{n1}"),
                        "Remove",
                        Kind::Danger,
                        false,
                    )
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.remove(n1.clone(), cx)),
                    ),
                )
                .child(
                    button(format!("machine-keep-{n2}"), "Cancel", Kind::Subtle, false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.confirm_remove = None;
                            cx.notify();
                        }),
                    ),
                )
        } else {
            let toggle_name = name.clone();
            let remove_name = name.clone();
            let edit = m.clone();
            let default = m.clone();
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    button(
                        format!("machine-toggle-{name}"),
                        if running { "Stop" } else { "Start" },
                        if running { Kind::Subtle } else { Kind::Primary },
                        busy,
                    )
                    .when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let name = toggle_name.clone();
                            this.engine
                                .update(cx, |e, cx| e.set_machine_running(name, !running, cx));
                        }))
                    }),
                )
                .child(
                    button(
                        format!("machine-edit-{name}"),
                        "Edit",
                        Kind::Subtle,
                        busy || running,
                    )
                    .when(!(busy || running), |b| {
                        b.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_edit(&edit, window, cx);
                        }))
                    }),
                )
                .children((!m.default).then(|| {
                    button(
                        format!("machine-default-{name}"),
                        "Set default",
                        Kind::Subtle,
                        busy,
                    )
                    .when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.make_default(&default, cx);
                        }))
                    })
                }))
                .child(
                    button(
                        format!("machine-remove-{name}"),
                        "Remove",
                        Kind::Danger,
                        busy,
                    )
                    .when(!busy, |b| {
                        b.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.confirm_remove = Some(remove_name.clone());
                            cx.notify();
                        }))
                    }),
                )
        };

        if theme::is_neon() {
            return neon_machine_card(m, color, label, actions);
        }
        card().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(m.name.clone()),
                                )
                                .child(badge(label, color))
                                .children(m.default.then(|| {
                                    div()
                                        .text_xs()
                                        .text_color(theme::text_faint())
                                        .child("default")
                                })),
                        )
                        .child(div().text_xs().text_color(theme::text_dim()).child(format!(
                            "{} · {} CPUs · {} memory · {} disk{}",
                            m.vm_type,
                            m.cpus,
                            fmt::bytes(m.memory),
                            fmt::bytes(m.disk_size),
                            if m.rootful { " · rootful" } else { "" },
                        ))),
                )
                .child(actions),
        )
    }
}

/// Pastel neon's machine card, as in the design: a status dot (glowing while running) and the
/// name in monospace, a row of pills (state, default, rootless or rootful, VM type), the resources
/// as three small tiles, then the actions.
fn neon_machine_card(m: &Machine, color: gpui::Rgba, label: &str, actions: Div) -> Div {
    let tile = |title: &str, value: String| {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .px(px(14.))
            .py_3()
            .rounded(px(12.))
            .bg(theme::bg())
            .border_2()
            .border_color(theme::divider())
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_dim())
                    .child(title.to_uppercase()),
            )
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(value),
            )
    };
    card()
        .gap_4()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(crate::ui::status_dot(color, m.running))
                .child(
                    div()
                        .font_family(crate::ui::MONO)
                        .font_weight(FontWeight::MEDIUM)
                        .child(m.name.clone()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .child(badge(label, color))
                .children(m.default.then(|| badge("Default", theme::accent_text())))
                .child(if m.rootful {
                    badge("Rootful", theme::peach())
                } else {
                    badge("Rootless", theme::info())
                })
                .children((!m.vm_type.is_empty()).then(|| badge(m.vm_type.clone(), theme::gray()))),
        )
        .child(
            div()
                .flex()
                .gap(px(10.))
                .child(tile("CPUs", m.cpus.to_string()))
                .child(tile("Memory", fmt::bytes(m.memory)))
                .child(tile("Disk", fmt::bytes(m.disk_size))),
        )
        .child(actions.flex_wrap())
}

enum Op {
    Create(MachineSpec),
    Set(String, MachineResources),
}

impl Render for MachinesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let engine = self.engine.read(cx);
        let supported = machine::machines_supported();

        if engine.connection == Connection::NoPodman {
            return page(
                "Podman Machines",
                None,
                div(),
                install_guidance(&self.engine, cx),
            );
        }

        let creating: Vec<String> = engine
            .busy
            .iter()
            .filter_map(|k| k.strip_prefix(CREATE_KEY).map(str::to_owned))
            .collect();

        // The form is about as tall as the window.
        let mut body = div()
            .id("machines-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3();
        if let Some(kind) = self.form.clone() {
            body = body.child(self.form_view(&kind, cx));
        }
        for name in creating {
            body = body.child(
                card().child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                                .child(badge("Creating…", theme::amber())),
                        )
                        .child(div().text_xs().text_color(theme::text_dim()).child(
                            "Downloading the VM image and initializing the machine. \
                             The first time this can take several minutes.",
                        )),
                ),
            );
        }
        for m in &engine.machines {
            body = body.child(self.machine_card(m, engine, cx));
        }
        if engine.machines.is_empty() && self.form.is_none() {
            body = body.child(if supported {
                welcome(cx, "machines-welcome-create")
            } else {
                empty(
                    "No Podman machines",
                    "On Linux Podman runs natively, so no machine is needed.",
                )
            });
        }

        let new_button = supported.then(|| {
            button(
                "machine-new",
                "Create machine",
                Kind::Primary,
                self.form.is_some(),
            )
            .when(self.form.is_none(), |b| {
                b.on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.open_create(window, cx)),
                )
            })
        });
        page(
            "Podman Machines",
            Some(format!("{} machine(s)", engine.machines.len())),
            div().children(new_button),
            body,
        )
    }
}

/// First-run card shown when Podman is installed but no machine exists.
fn welcome(cx: &Context<'_, MachinesView>, id: &'static str) -> Div {
    welcome_card(
        button(id, "Create Podman machine", Kind::Primary, false)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_create(window, cx))),
    )
}

/// Shared by the Machines page and the global onboarding screen.
pub fn welcome_card(action: impl IntoElement) -> Div {
    empty(
        "Create your first Podman machine",
        "On this platform Podman runs containers inside a lightweight virtual machine. \
         Creating one takes a few minutes and downloads the VM image once.",
    )
    .child(div().mt_3().child(action))
}

/// Install instructions for the current OS, with "open docs" and "check again" buttons.
pub fn install_guidance<T: 'static>(engine: &Entity<Engine>, cx: &Context<'_, T>) -> Div {
    let (how, command) = if cfg!(target_os = "macos") {
        (
            "Install with Homebrew, or download the installer from podman.io:",
            "brew install podman",
        )
    } else if cfg!(target_os = "windows") {
        (
            "Install with winget, or download the installer from podman.io:",
            "winget install RedHat.Podman",
        )
    } else {
        (
            "Install it with your distribution's package manager, for example:",
            "sudo apt install podman   # or: sudo dnf install podman",
        )
    };
    let engine = engine.clone();
    empty(
        "Podman is not installed",
        "Skie needs the `podman` command to manage containers and machines.",
    )
    .child(
        div()
            .mt_3()
            .text_sm()
            .text_color(theme::text_dim())
            .child(how),
    )
    .child(
        div()
            .mt_1()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(theme::surface())
            .border_2()
            .border_color(theme::border())
            .font_family(crate::ui::MONO)
            .text_xs()
            .child(command),
    )
    .child(
        div()
            .mt_3()
            .flex()
            .gap_2()
            .child(
                button(
                    "podman-install-docs",
                    "Open podman.io",
                    Kind::Primary,
                    false,
                )
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.open_url("https://podman.io/docs/installation");
                })),
            )
            .child(
                button("podman-recheck", "Check again", Kind::Subtle, false).on_click(
                    cx.listener(move |_, _: &ClickEvent, _, cx| engine.update(cx, Engine::refresh)),
                ),
            ),
    )
}
