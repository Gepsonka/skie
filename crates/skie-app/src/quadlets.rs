//! The Quadlets page: manage Podman Quadlet files (`.container`, `.pod`, `.volume`, `.network`,
//! `.kube`, `.image`, `.build`) and the systemd units they generate.
//!
//! Quadlets live where systemd runs: on Linux that is this computer, on macOS/Windows it is
//! inside the running Podman machine (the host's Podman client has no `quadlet` command), so
//! every operation goes through a [`Shell`] chosen from the engine state. Nothing polls; data is
//! read when the page opens, after each action, and when the user presses Refresh.

use crate::ui::Clickable as _;
use std::sync::Arc;

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, IntoElement, Render, ScrollHandle, Subscription,
    Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use skie_quadlet::{
    Backend, Kind, Problem, Quadlet, Quadlets, Shell, SystemShell, manager::UnitAction, model,
};

use crate::{
    engine::Engine,
    theme,
    ui::{
        self, Kind as Btn, W, badge, button, card, cell, code_block, empty, page, table,
        table_header, table_row, text_cell,
    },
};

/// Replaces the real shell in tests.
#[cfg(test)]
pub struct ShellOverride(pub Arc<dyn Shell>);
#[cfg(test)]
impl gpui::Global for ShellOverride {}

/// Lets an `Arc<dyn Shell>` stand in wherever a `Shell` is expected.
struct Dyn(Arc<dyn Shell>);

impl Shell for Dyn {
    fn sh(
        &self,
        script: &str,
        stdin: Option<&str>,
    ) -> skie_quadlet::Result<skie_quadlet::shell::Output> {
        self.0.sh(script, stdin)
    }
}

#[derive(Clone, PartialEq, Eq)]
enum Mode {
    List,
    Create,
    Edit { name: String, unit: String },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Definition,
    Generated,
    Status,
    Logs,
}

impl Tab {
    const ALL: [(Self, &'static str); 4] = [
        (Self::Definition, "Definition"),
        (Self::Generated, "Generated unit"),
        (Self::Status, "Status"),
        (Self::Logs, "Logs"),
    ];
}

pub struct QuadletsView {
    engine: Entity<Engine>,
    items: Option<Result<Vec<Quadlet>, String>>,
    loading: bool,
    /// Bumped when the backend changes so late answers from the old one are dropped.
    epoch: u64,
    loaded_for: Option<Backend>,
    mode: Mode,
    tab: Tab,
    /// Text of the Generated / Status / Logs tab.
    detail: Option<Result<String, String>>,
    busy: bool,
    notice: Option<Result<String, String>>,
    /// First click on Delete arms it.
    armed_delete: Option<String>,
    create_kind: Kind,
    pub(crate) name: Entity<InputState>,
    pub(crate) editor: Entity<InputState>,
    /// What the editor held when it was loaded or saved, to tell unsaved edits.
    saved_text: String,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl QuadletsView {
    pub fn new(engine: Entity<Engine>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. web"));
        let editor = cx.new(|cx| InputState::new(window, cx).multi_line(true).rows(22));
        let subs = vec![
            cx.observe(&engine, |_, _, cx| cx.notify()),
            // Edits change the lint list and the Save button.
            cx.subscribe(&editor, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        Self {
            engine,
            items: None,
            loading: false,
            epoch: 0,
            loaded_for: None,
            mode: Mode::List,
            tab: Tab::Definition,
            detail: None,
            busy: false,
            notice: None,
            armed_delete: None,
            create_kind: Kind::Container,
            name,
            editor,
            saved_text: String::new(),
            scroll: ScrollHandle::new(),
            _subs: subs,
        }
    }

    // ---- backend and plumbing -----------------------------------------------------------

    /// Where quadlets live right now: the running machine, or this computer on Linux.
    fn backend(&self, cx: &Context<'_, Self>) -> Option<Backend> {
        #[cfg(test)]
        if cx.has_global::<ShellOverride>() {
            return Some(Backend::Local);
        }
        let e = self.engine.read(cx);
        let running = e
            .machines
            .iter()
            .find(|m| m.running && m.default)
            .or_else(|| e.machines.iter().find(|m| m.running))
            .map(|m| m.name.as_str());
        Backend::detect(running)
    }

    fn shell(&self, backend: Backend, cx: &Context<'_, Self>) -> Arc<dyn Shell> {
        #[cfg(test)]
        if let Some(o) = cx.try_global::<ShellOverride>() {
            return Arc::clone(&o.0);
        }
        let _ = cx;
        Arc::new(SystemShell::new(backend))
    }

    /// Runs `work` against the quadlets on a background thread. `done` is skipped if the backend
    /// changed in the meantime.
    fn spawn<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(Quadlets<Dyn>) -> skie_quadlet::Result<T> + Send + 'static,
        done: impl FnOnce(&mut Self, Result<T, String>, &mut Window, &mut Context<'_, Self>) + 'static,
    ) {
        let Some(backend) = self.backend(cx) else {
            return;
        };
        let shell = self.shell(backend, cx);
        let epoch = self.epoch;
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { work(Quadlets::new(Dyn(shell))).map_err(|e| e.to_string()) })
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.epoch == epoch {
                    done(this, result, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Loads the list the first time the page is shown, and again if the backend changed.
    fn ensure_loaded(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let backend = self.backend(cx);
        if backend != self.loaded_for {
            self.loaded_for.clone_from(&backend);
            self.epoch += 1;
            self.items = None;
            self.loading = false;
            self.mode = Mode::List;
        }
        if backend.is_some() && self.items.is_none() && !self.loading {
            self.refresh(window, cx);
        }
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.loading = true;
        self.spawn(
            window,
            cx,
            |q| q.list(),
            |this, r, _, _| {
                this.loading = false;
                this.items = Some(r);
            },
        );
        cx.notify();
    }

    /// Runs a mutating action, reports the outcome and refreshes the list.
    fn mutate(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        ok_message: String,
        work: impl FnOnce(Quadlets<Dyn>) -> skie_quadlet::Result<()> + Send + 'static,
        after: impl FnOnce(&mut Self, &mut Window, &mut Context<'_, Self>) + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.notice = None;
        self.armed_delete = None;
        self.spawn(window, cx, work, move |this, r, window, cx| {
            this.busy = false;
            let ok = r.is_ok();
            this.notice = Some(r.map(|()| ok_message));
            if ok {
                after(this, window, cx);
            }
            this.refresh(window, cx);
        });
        cx.notify();
    }

    // ---- navigation ---------------------------------------------------------------------

    fn show_list(&mut self, cx: &mut Context<'_, Self>) {
        self.mode = Mode::List;
        self.armed_delete = None;
        self.detail = None;
        cx.notify();
    }

    fn open_create(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.mode = Mode::Create;
        self.notice = None;
        self.create_kind = kind;
        let base = self.name.read(cx).value().trim().to_owned();
        let base = if base.is_empty() { "myapp" } else { &base }.to_owned();
        let text = kind.template(&base);
        self.saved_text.clone_from(&text);
        self.editor
            .update(cx, |e, cx| e.set_value(text, window, cx));
        cx.notify();
    }

    fn open_edit(&mut self, q: &Quadlet, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (name, unit) = (q.name.clone(), q.unit_name.clone());
        self.mode = Mode::Edit {
            name: name.clone(),
            unit,
        };
        self.tab = Tab::Definition;
        self.detail = None;
        self.notice = None;
        self.armed_delete = None;
        self.saved_text.clear();
        self.editor.update(cx, |e, cx| e.set_value("", window, cx));
        self.spawn(
            window,
            cx,
            move |q| q.read(&name),
            |this, r, window, cx| match r {
                Ok(text) => {
                    this.saved_text.clone_from(&text);
                    this.editor
                        .update(cx, |e, cx| e.set_value(text, window, cx));
                }
                Err(e) => this.notice = Some(Err(e)),
            },
        );
        cx.notify();
    }

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Mode::Edit { unit, .. } = self.mode.clone() else {
            return;
        };
        self.tab = tab;
        self.detail = None;
        match tab {
            Tab::Definition => {}
            Tab::Generated => self.load_detail(window, cx, move |q| q.generated_unit(&unit)),
            Tab::Status => self.load_detail(window, cx, move |q| q.status(&unit)),
            Tab::Logs => self.load_detail(window, cx, move |q| q.logs(&unit, 300)),
        }
        cx.notify();
    }

    fn load_detail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(Quadlets<Dyn>) -> skie_quadlet::Result<String> + Send + 'static,
    ) {
        let tab = self.tab;
        self.spawn(window, cx, work, move |this, r, _, _| {
            if this.tab == tab {
                this.detail = Some(r);
            }
        });
    }

    // ---- actions ------------------------------------------------------------------------

    fn editor_text(&self, cx: &Context<'_, Self>) -> String {
        self.editor.read(cx).value().to_string()
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let base = self.name.read(cx).value().trim().to_owned();
        let file = format!("{base}.{}", self.create_kind.ext());
        if let Err(e) = model::validate_name(&file) {
            self.notice = Some(Err(e.to_string()));
            cx.notify();
            return;
        }
        let text = self.editor_text(cx);
        if let Some(p) = model::lint(&file, &text).first() {
            self.notice = Some(Err(describe(p)));
            cx.notify();
            return;
        }
        let unit = unit_name(&file);
        let open = Quadlet {
            name: file.clone(),
            unit_name: unit,
            path: String::new(),
            status: String::new(),
            app: String::new(),
        };
        self.mutate(
            window,
            cx,
            format!("Created {file}."),
            move |q| q.save(&file, &text, true),
            move |this, window, cx| this.open_edit(&open, window, cx),
        );
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Mode::Edit { name, .. } = self.mode.clone() else {
            return;
        };
        let text = self.editor_text(cx);
        if let Some(p) = model::lint(&name, &text).first() {
            self.notice = Some(Err(describe(p)));
            cx.notify();
            return;
        }
        self.saved_text.clone_from(&text);
        self.mutate(
            window,
            cx,
            format!("Saved {name} and reloaded systemd."),
            move |q| {
                q.save(&name, &text, false)?;
                // Surface what Podman's generator thinks of it.
                match q.diagnostics(&name)?.first() {
                    Some(problem) => Err(skie_quadlet::Error::Failed(format!(
                        "Saved, but Podman reports: {problem}"
                    ))),
                    None => Ok(()),
                }
            },
            |_, _, _| {},
        );
    }

    fn act(
        &mut self,
        q: &Quadlet,
        action: UnitAction,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let unit = q.unit_name.clone();
        let verb = match action {
            UnitAction::Start => "Started",
            UnitAction::Stop => "Stopped",
            UnitAction::Restart => "Restarted",
        };
        let message = format!("{verb} {unit}.");
        let refresh_tab = matches!(self.mode, Mode::Edit { .. }) && self.tab != Tab::Definition;
        self.mutate(
            window,
            cx,
            message,
            move |m| m.act(&unit, action),
            move |this, window, cx| {
                if refresh_tab {
                    let tab = this.tab;
                    this.set_tab(tab, window, cx);
                }
            },
        );
    }

    fn delete(&mut self, q: &Quadlet, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.armed_delete.as_deref() != Some(q.name.as_str()) {
            self.armed_delete = Some(q.name.clone());
            cx.notify();
            return;
        }
        let (name, unit) = (q.name.clone(), q.unit_name.clone());
        let message = format!("Deleted {name}.");
        self.mutate(
            window,
            cx,
            message,
            move |m| m.remove(&name, &unit),
            |this, _, cx| this.show_list(cx),
        );
    }

    // ---- rendering ----------------------------------------------------------------------

    fn current(&self, name: &str) -> Option<Quadlet> {
        self.items
            .as_ref()?
            .as_ref()
            .ok()?
            .iter()
            .find(|q| q.name == name)
            .cloned()
    }

    fn notice_bar(&self) -> Option<Div> {
        self.notice.as_ref().map(|n| match n {
            Ok(t) => div().text_xs().text_color(theme::green()).child(t.clone()),
            Err(e) => div().text_xs().text_color(theme::red()).child(e.clone()),
        })
    }

    fn list_view(&self, items: &[Quadlet], cx: &Context<'_, Self>) -> Div {
        if items.is_empty() {
            return empty(
                "No quadlets yet",
                "Create one to run a container, pod, volume or network as a systemd service.",
            );
        }
        let cols = [
            ("Name", W::Flex),
            ("Type", W::Fixed(80.)),
            ("Status", W::Fixed(130.)),
            ("Unit", W::Flex),
            ("", W::Fixed(260.)),
        ];
        let rows = items
            .iter()
            .map(|q| {
                let (open, start, restart, del) = (q.clone(), q.clone(), q.clone(), q.clone());
                let active = q.is_active();
                let armed = self.armed_delete.as_deref() == Some(q.name.as_str());
                let toggle = if active {
                    let stop = q.clone();
                    button(
                        format!("qd-stop-{}", q.name),
                        "Stop",
                        Btn::Subtle,
                        self.busy,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.act(&stop, UnitAction::Stop, window, cx);
                        },
                    ))
                } else {
                    button(
                        format!("qd-start-{}", q.name),
                        "Start",
                        Btn::Subtle,
                        self.busy,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.act(&start, UnitAction::Start, window, cx);
                        },
                    ))
                };
                table_row()
                    .child(cell(
                        cols[0].1,
                        div()
                            .id(ui::eid(format!("qd-open-{}", q.name)))
                            .debug_selector({
                                let s = format!("qd-open-{}", q.name);
                                move || s
                            })
                            .truncate()
                            .clickable()
                            .text_color(theme::accent_text())
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.open_edit(&open, window, cx);
                            }))
                            .child(q.name.clone()),
                    ))
                    .child(text_cell(
                        cols[1].1,
                        q.kind().map_or("?", Kind::label).to_owned(),
                    ))
                    .child(cell(cols[2].1, status_badge(&q.status)))
                    .child(text_cell(cols[3].1, q.unit_name.clone()))
                    .child(cell(
                        cols[4].1,
                        div()
                            .flex()
                            .gap_2()
                            .child(toggle)
                            .child(
                                button(
                                    format!("qd-restart-{}", q.name),
                                    "Restart",
                                    Btn::Subtle,
                                    self.busy || !active,
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.act(&restart, UnitAction::Restart, window, cx);
                                    },
                                )),
                            )
                            .child(
                                button(
                                    format!("qd-delete-{}", q.name),
                                    if armed { "Sure?" } else { "Delete" },
                                    Btn::Danger,
                                    self.busy,
                                )
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.delete(&del, window, cx);
                                    },
                                )),
                            ),
                    ))
            })
            .collect();
        table("quadlets-table", table_header(&cols), rows)
    }

    fn create_view(&self, cx: &Context<'_, Self>) -> Div {
        let kinds = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(Kind::ALL.map(|k| {
                let selected = k == self.create_kind;
                let id = format!("qd-kind-{}", k.ext());
                let selector = id.clone();
                div()
                    .id(ui::eid(id))
                    .debug_selector(move || selector)
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .text_xs()
                    .clickable()
                    .border_1()
                    .when(selected, |d| {
                        d.bg(theme::accent())
                            .border_color(theme::accent())
                            .text_color(theme::on_accent())
                    })
                    .when(!selected, |d| {
                        d.bg(theme::surface())
                            .border_color(theme::border())
                            .text_color(theme::text())
                            .hover(|s| s.bg(theme::surface_hover()))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_create(k, window, cx);
                    }))
                    .child(k.label())
            }));
        let file = format!(
            "{}.{}",
            self.name.read(cx).value().trim(),
            self.create_kind.ext()
        );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                card()
                    .child(field("Type", kinds))
                    .child(field("Name", Input::new(&self.name)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .child(format!("Saved as {file} in ~/.config/containers/systemd")),
                    ),
            )
            .child(self.editor_panel(&file, cx))
    }

    /// The editor plus live lint results for `file`.
    fn editor_panel(&self, file: &str, cx: &Context<'_, Self>) -> Div {
        let problems = model::lint(file, &self.editor_text(cx));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                div()
                    .id("quadlet-editor")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(Input::new(&self.editor)),
            )
            .children(problems.iter().take(4).map(|p| {
                div()
                    .text_xs()
                    .text_color(theme::amber())
                    .child(describe(p))
            }))
    }

    fn edit_view(&self, name: &str, cx: &Context<'_, Self>) -> Div {
        let tabs = div().flex().gap_2().children(Tab::ALL.map(|(tab, label)| {
            let selected = self.tab == tab;
            let id = format!("qd-tab-{}", label.to_lowercase().replace(' ', "-"));
            let selector = id.clone();
            div()
                .id(ui::eid(id))
                .debug_selector(move || selector)
                .px_3()
                .py_1()
                .rounded_md()
                .text_xs()
                .clickable()
                .when(selected, |d| {
                    d.bg(theme::accent()).text_color(theme::on_accent())
                })
                .when(!selected, |d| {
                    d.bg(theme::surface_hover()).text_color(theme::text())
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.set_tab(tab, window, cx);
                }))
                .child(label)
        }));
        let body = match self.tab {
            Tab::Definition => self.editor_panel(name, cx),
            _ => match &self.detail {
                None => empty("Loading…", ""),
                Some(Err(e)) => div().text_sm().text_color(theme::red()).child(e.clone()),
                Some(Ok(text)) => div().flex().flex_1().min_h_0().child(code_block(
                    "quadlet-detail",
                    text,
                    &self.scroll,
                )),
            },
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(tabs)
            .child(body)
    }
}

fn field(label: &str, input: impl IntoElement) -> Div {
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
        .child(input)
}

fn describe(p: &Problem) -> String {
    if p.line == 0 {
        p.message.clone()
    } else {
        format!("Line {}: {}", p.line, p.message)
    }
}

/// The systemd unit a quadlet file generates (Podman appends the kind for non-containers).
pub fn unit_name(file: &str) -> String {
    let (base, ext) = file.rsplit_once('.').unwrap_or((file, ""));
    match ext {
        "container" | "kube" => format!("{base}.service"),
        other => format!("{base}-{other}.service"),
    }
}

fn status_badge(status: &str) -> Div {
    let color = if status.starts_with("active") {
        theme::green()
    } else if status.starts_with("failed") {
        theme::red()
    } else {
        theme::text_faint()
    };
    badge(if status.is_empty() { "unknown" } else { status }, color)
}

impl Render for QuadletsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        self.ensure_loaded(window, cx);
        let backend = self.backend(cx);

        let Some(backend) = backend else {
            return page(
                "Quadlets",
                None,
                div(),
                empty(
                    "No place to run quadlets",
                    "Start a Podman machine; quadlets are systemd units, which live inside it.",
                ),
            );
        };

        let busy = self.busy;
        let (title, subtitle, actions, body) = match self.mode.clone() {
            Mode::List => {
                let count = match &self.items {
                    Some(Ok(v)) => format!(
                        "{} · {}",
                        crate::fmt::count(v.len(), "quadlet"),
                        backend.label()
                    ),
                    _ => backend.label(),
                };
                let body = match &self.items {
                    None => empty("Loading quadlets…", ""),
                    Some(Err(e)) => empty("Could not list quadlets", e),
                    Some(Ok(items)) => self.list_view(items, cx),
                };
                let actions =
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("quadlet-refresh", "Refresh", Btn::Subtle, self.loading)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.refresh(window, cx);
                                })),
                        )
                        .child(
                            button("quadlet-create", "Create quadlet", Btn::Primary, false)
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    let kind = this.create_kind;
                                    this.open_create(kind, window, cx);
                                })),
                        );
                ("Quadlets".to_owned(), Some(count), actions, body)
            }
            Mode::Create => {
                let actions = div()
                    .flex()
                    .gap_2()
                    .child(
                        button("quadlet-cancel", "Cancel", Btn::Subtle, false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.show_list(cx)),
                        ),
                    )
                    .child(
                        button("quadlet-save-new", "Create", Btn::Primary, busy).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.create(window, cx)),
                        ),
                    );
                (
                    "Create quadlet".to_owned(),
                    Some("A systemd service defined by a small unit file".to_owned()),
                    actions,
                    self.create_view(cx),
                )
            }
            Mode::Edit { name, unit } => {
                let q = self.current(&name);
                let status = q.as_ref().map_or("", |q| q.status.as_str()).to_owned();
                let dirty = self.editor_text(cx) != self.saved_text;
                let mut actions = div().flex().gap_2().child(
                    button("quadlet-back", "← Quadlets", Btn::Subtle, false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.show_list(cx))),
                );
                if let Some(q) = q {
                    let (a, b, c) = (q.clone(), q.clone(), q.clone());
                    let armed = self.armed_delete.as_deref() == Some(q.name.as_str());
                    actions = actions
                        .child(if q.is_active() {
                            button("quadlet-stop", "Stop", Btn::Subtle, busy).on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.act(&a, UnitAction::Stop, window, cx);
                                },
                            ))
                        } else {
                            button("quadlet-start", "Start", Btn::Subtle, busy).on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.act(&a, UnitAction::Start, window, cx);
                                }),
                            )
                        })
                        .child(
                            button(
                                "quadlet-restart",
                                "Restart",
                                Btn::Subtle,
                                busy || !q.is_active(),
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.act(&b, UnitAction::Restart, window, cx);
                                },
                            )),
                        )
                        .child(
                            button(
                                "quadlet-delete",
                                if armed {
                                    "Click again to delete"
                                } else {
                                    "Delete"
                                },
                                Btn::Danger,
                                busy,
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| this.delete(&c, window, cx),
                            )),
                        );
                }
                if self.tab == Tab::Definition {
                    actions = actions.child(
                        button("quadlet-save", "Save", Btn::Primary, busy || !dirty).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.save(window, cx)),
                        ),
                    );
                }
                let subtitle = format!(
                    "{unit} · {}{}",
                    if status.is_empty() {
                        "unknown"
                    } else {
                        &status
                    },
                    if dirty { " · unsaved changes" } else { "" }
                );
                (
                    name.clone(),
                    Some(subtitle),
                    actions,
                    self.edit_view(&name, cx),
                )
            }
        };

        page(
            &title,
            subtitle,
            actions,
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .children(self.notice_bar())
                .child(div().flex().flex_col().flex_1().min_h_0().child(body))
                .child(div().h(px(0.))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_names_follow_podmans_rules() {
        assert_eq!(unit_name("web.container"), "web.service");
        assert_eq!(unit_name("app.kube"), "app.service");
        assert_eq!(unit_name("data.volume"), "data-volume.service");
        assert_eq!(unit_name("net.network"), "net-network.service");
        assert_eq!(unit_name("p.pod"), "p-pod.service");
        assert_eq!(unit_name("img.image"), "img-image.service");
        assert_eq!(unit_name("b.build"), "b-build.service");
    }

    #[test]
    fn problems_read_naturally() {
        let at = |line, m: &str| {
            describe(&Problem {
                line,
                message: m.into(),
            })
        };
        assert_eq!(at(0, "the file is empty"), "the file is empty");
        assert_eq!(at(3, "expected Key=Value"), "Line 3: expected Key=Value");
    }
}
