//! The first-run setup screen ([`Route::Setup`]): the checklist from [`crate::setup`], one row per
//! check with its status and fix, plus "Check again" and "Continue".
//!
//! It opens by itself on the first launch (until `Settings::setup_done` is set), and again from
//! Settings, the command palette or `SKIE_OPEN=setup`.

use gpui::{
    ClickEvent, ClipboardItem, Context, Div, FontWeight, Rgba, Task, div, prelude::*, rems,
};
use gpui_component::{Icon, IconName};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    settings,
    setup::{self, Check, Fix, Status},
    theme,
    ui::{self, Kind, card, page},
};

/// Where the "Install Podman" fix sends people.
const INSTALL_URL: &str = "https://podman.io/docs/installation";

/// What the setup screen shows between renders.
#[derive(Default)]
pub struct SetupState {
    /// Results of the last finished run; `None` until the first one finishes.
    pub checks: Option<Vec<Check>>,
    /// A run of the checks is under way.
    pub checking: bool,
    /// The check whose "Run" fix is executing.
    pub running_fix: Option<&'static str>,
    /// A line under the list: what a fix did, or why it failed (`true` = failed).
    pub note: Option<(String, bool)>,
    /// Whether the engine was connected at the last run, to re-check when that changes.
    engine_running: bool,
    task: Option<Task<()>>,
    fix_task: Option<Task<()>>,
}

impl Skie {
    /// Runs every check on the background executor and shows the results when they arrive.
    /// A run already under way is dropped in favour of this one.
    pub(crate) fn start_setup_checks(&mut self, cx: &mut Context<'_, Self>) {
        self.setup.checking = true;
        self.setup.engine_running = self.engine.read(cx).is_running();
        self.setup.task = Some(cx.spawn(async move |this, cx| {
            let checks = cx
                .background_executor()
                .spawn(async { setup::run(&setup::SystemProbe) })
                .await;
            this.update(cx, |this, cx| {
                this.setup.checks = Some(checks);
                this.setup.checking = false;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Re-checks while the setup screen is open and the engine connects or drops, so starting a
    /// machine or the socket shows up without pressing "Check again".
    pub(crate) fn setup_engine_changed(&mut self, cx: &mut Context<'_, Self>) {
        if self.route == Route::Setup
            && !self.setup.checking
            && self.engine.read(cx).is_running() != self.setup.engine_running
        {
            self.start_setup_checks(cx);
        }
    }

    /// "Continue": remembers that setup was seen and opens the startup page.
    pub(crate) fn finish_setup(&mut self, window: &mut gpui::Window, cx: &mut Context<'_, Self>) {
        settings::update(cx, |s| s.setup_done = true);
        let page = settings::get(cx).startup();
        self.setup.note = None;
        self.go(Route::Page(page), window, cx);
    }

    fn apply_fix(
        &mut self,
        id: &'static str,
        fix: Fix,
        window: &mut gpui::Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.setup.note = None;
        match fix {
            Fix::InstallPodman => cx.open_url(INSTALL_URL),
            Fix::Copy { command, .. } => {
                cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                self.setup.note = Some((
                    format!(
                        "Copied to the clipboard: {command}. Run it in a terminal, then check again."
                    ),
                    false,
                ));
            }
            Fix::CreateMachine => {
                self.go(Route::Page(Page::Machines), window, cx);
                self.machines_view
                    .update(cx, |v, cx| v.open_create(window, cx));
            }
            Fix::StartMachine(name) => {
                self.engine
                    .update(cx, |e, cx| e.set_machine_running(name, true, cx));
            }
            Fix::Open { page, .. } => {
                if let Some(page) = Page::from_slug(page) {
                    self.go(Route::Page(page), window, cx);
                }
            }
            Fix::Run { program, args, .. } => self.run_setup_command(id, program, args, cx),
        }
        cx.notify();
    }

    /// Runs a fix's command on a background thread, then reconnects the engine and re-checks.
    fn run_setup_command(
        &mut self,
        id: &'static str,
        program: &'static str,
        args: Vec<&'static str>,
        cx: &Context<'_, Self>,
    ) {
        if self.setup.running_fix.is_some() {
            return;
        }
        self.setup.running_fix = Some(id);
        self.setup.fix_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { setup::run_user_command(program, &args) })
                .await;
            this.update(cx, |this, cx| {
                this.setup.running_fix = None;
                match result {
                    Ok(()) => {
                        this.setup.note = Some(("Done. Checking again…".into(), false));
                        this.engine.update(cx, Engine::reconnect);
                    }
                    Err(e) => this.setup.note = Some((e, true)),
                }
                this.start_setup_checks(cx);
            })
            .ok();
        }));
    }

    pub(crate) fn setup_page(&self, cx: &Context<'_, Self>) -> Div {
        let s = &self.setup;
        let recheck = ui::button(
            "setup-recheck",
            if s.checking {
                "Checking…"
            } else {
                "Check again"
            },
            Kind::Subtle,
            s.checking,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.start_setup_checks(cx);
        }));
        let proceed = ui::button("setup-continue", "Continue", Kind::Primary, false).on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| this.finish_setup(window, cx)),
        );
        let actions = div().flex().gap_2().child(recheck).child(proceed);

        let mut body = div()
            .id("setup-scroll")
            .flex()
            .flex_col()
            .gap_3()
            .size_full()
            .overflow_y_scroll()
            .max_w(rems(52.));
        match &s.checks {
            None => {
                body = body.child(
                    card().child(
                        div()
                            .text_sm()
                            .text_color(theme::text_dim())
                            .child("Looking for Podman and friends…"),
                    ),
                );
            }
            Some(checks) => {
                body = body.child(summary(checks));
                let (required, optional): (Vec<&Check>, Vec<&Check>) =
                    checks.iter().partition(|c| !c.optional);
                body = body
                    .child(heading(
                        "Required",
                        "Skie needs these to manage containers.",
                    ))
                    .children(required.into_iter().map(|c| self.check_row(c, cx)))
                    .child(heading(
                        "Optional",
                        "Extra features. Skie works fine without them; set them up whenever you like.",
                    ))
                    .children(optional.into_iter().map(|c| self.check_row(c, cx)));
            }
        }
        body = body.children(s.note.clone().map(|(text, failed)| {
            div()
                .text_xs()
                .text_color(if failed {
                    theme::red()
                } else {
                    theme::text_dim()
                })
                .child(text)
        }));

        page(
            "Set up Skie",
            Some("A quick look at what this computer has for containers.".into()),
            actions,
            body,
        )
    }

    fn check_row(&self, c: &Check, cx: &Context<'_, Self>) -> Div {
        let (icon, color, label) = look(c);
        let id = c.id;
        let busy = self.setup.running_fix == Some(id);
        let fix = c.fix.clone().map(|fix| {
            let text = if busy { "Running…" } else { fix_label(&fix) };
            let kind = if c.optional || c.status == Status::Ready {
                Kind::Subtle
            } else {
                Kind::Primary
            };
            let disabled =
                busy || (matches!(fix, Fix::Run { .. }) && self.setup.running_fix.is_some());
            let action = fix.clone();
            div().flex_none().child(
                ui::button(format!("setup-fix-{id}"), text, kind, disabled).when(!disabled, |b| {
                    b.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.apply_fix(id, action.clone(), window, cx);
                    }))
                }),
            )
        });
        let command = match &c.fix {
            Some(Fix::Copy { command, .. }) => Some(command.clone()),
            _ => None,
        };

        card()
            .debug_selector(move || format!("setup-row-{id}"))
            .flex_row()
            .items_start()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .pt_0p5()
                    .child(Icon::new(icon).text_color(color)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(c.title),
                            )
                            .child(div().text_xs().text_color(color).child(label))
                            .when(c.optional, |d| d.child(optional_tag())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::text_dim())
                            .child(c.detail.clone()),
                    )
                    .children(command.map(|cmd| {
                        div()
                            .text_xs()
                            .font_family(ui::MONO)
                            .text_color(theme::text_faint())
                            .child(cmd)
                    })),
            )
            .children(fix)
    }
}

/// The banner above the list: whether Skie can be used as things are.
fn summary(checks: &[Check]) -> Div {
    let ready = setup::ready(checks);
    let (icon, color, title, text) = if ready {
        (
            IconName::CircleCheck,
            theme::green(),
            "Podman is ready",
            "Everything Skie needs is here. The optional items below add features; continue whenever you like.",
        )
    } else {
        (
            IconName::TriangleAlert,
            theme::amber(),
            "Podman is not ready yet",
            "You can continue, but containers, images and the other pages stay empty until the required items below are fixed.",
        )
    };
    card()
        .debug_selector(|| "setup-summary".to_owned())
        .flex_row()
        .items_start()
        .gap_3()
        .border_color(color)
        .child(
            div()
                .flex_none()
                .pt_0p5()
                .child(Icon::new(icon).text_color(color)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_xs().text_color(theme::text_dim()).child(text)),
        )
}

fn heading(title: &str, hint: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .pt_2()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_dim())
                .child(title.to_uppercase()),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme::text_faint())
                .child(hint.to_owned()),
        )
}

fn optional_tag() -> Div {
    div()
        .px_1p5()
        .rounded_sm()
        .border_2()
        .border_color(theme::border())
        .text_xs()
        .text_color(theme::text_faint())
        .child("Optional")
}

/// Icon, colour and status word of a row. Optional items never look like errors: when they are
/// not there they are grey, not red.
fn look(c: &Check) -> (IconName, Rgba, &'static str) {
    match (&c.status, c.optional) {
        (Status::Ready, _) => (IconName::CircleCheck, theme::green(), "Ready"),
        (Status::Attention, false) => (IconName::TriangleAlert, theme::amber(), "Needs attention"),
        (Status::Attention, true) => (IconName::Info, theme::accent_text(), "Not set up"),
        (Status::Missing, false) => (IconName::CircleX, theme::red(), "Missing"),
        (Status::Missing, true) => (IconName::Minus, theme::gray(), "Not available"),
    }
}

const fn fix_label(fix: &Fix) -> &'static str {
    match fix {
        Fix::InstallPodman => "Install Podman",
        Fix::Run { label, .. } | Fix::Copy { label, .. } | Fix::Open { label, .. } => label,
        Fix::CreateMachine => "Create machine",
        Fix::StartMachine(_) => "Start machine",
    }
}
