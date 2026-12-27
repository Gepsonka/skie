//! On a container's page: changing its memory and CPU limits and its restart policy.

use gpui::{ClickEvent, Context, Div, Entity, Window, div, prelude::*, px};
use gpui_component::input::InputState;
use skie_podman::{Limits, RestartPolicy, input as parse};

use crate::{
    app::{Route, Skie},
    images::chip,
    resources::{form_field, input},
    theme,
    ui::{Kind, button, card},
};

/// The question that is open above the container's page.
pub struct LimitsForm {
    /// What applies now.
    before: Limits,
    pub memory: Entity<InputState>,
    pub cpus: Entity<InputState>,
    pub restart: RestartPolicy,
}

impl Skie {
    pub fn limits_button(busy: bool, cx: &Context<'_, Self>) -> gpui::Stateful<Div> {
        button("d-limits", "Limits…", Kind::Subtle, busy).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| {
                if this.res.limits_form.take().is_none() {
                    this.ask_limits(window, cx);
                }
                cx.notify();
            },
        ))
    }

    /// Opens the question with what applies now.
    fn ask_limits(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        let Route::Container(id) = self.route.clone() else {
            return;
        };
        self.res.notice = None;
        let route = self.route.clone();
        self.res_op(
            format!("container:{id}"),
            window,
            cx,
            move |c| c.limits(&id),
            move |this, before, window, cx| {
                if this.route != route {
                    return;
                }
                let filled =
                    |hint, text: String, window: &mut Window, cx: &mut Context<'_, Self>| {
                        let field = input(window, cx, hint);
                        field.update(cx, |s, cx| s.set_value(text, window, cx));
                        field
                    };
                this.res.name_form = None;
                this.res.copy_form = None;
                this.res.limits_form = Some(LimitsForm {
                    memory: filled("no limit", before.memory_text(), window, cx),
                    cpus: filled("no limit", before.cpus_text(), window, cx),
                    restart: before.restart,
                    before,
                });
                cx.notify();
            },
        );
    }

    /// The question itself, while it is open.
    pub fn limits_bar(&self, busy: bool, cx: &Context<'_, Self>) -> Option<Div> {
        let form = self.res.limits_form.as_ref()?;
        // One with a number of tries keeps it unless another policy is chosen.
        let on_failure = match form.before.restart {
            kept @ RestartPolicy::OnFailure(_) => kept,
            _ => RestartPolicy::OnFailure(0),
        };
        let restarts = [
            ("No", RestartPolicy::No),
            ("Always", RestartPolicy::Always),
            ("On failure", on_failure),
            ("Unless stopped", RestartPolicy::UnlessStopped),
        ];
        let chips = restarts.into_iter().map(|(text, policy)| {
            chip(
                format!("limits-restart-{}", policy.name()),
                text,
                form.restart == policy,
            )
            .debug_selector(move || format!("limits-restart-{}", policy.name()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(form) = &mut this.res.limits_form {
                    form.restart = policy;
                    cx.notify();
                }
            }))
        });
        let when = if form.before.is_running() {
            "Applies at once. If the container uses more memory than you allow, the system may end it."
        } else {
            "Applies when the container is started. Until then Podman reports the old limits."
        };
        Some(
            card()
                .flex_none()
                .child(
                    div()
                        .flex()
                        .gap_4()
                        .child(
                            form_field(
                                "Memory",
                                "e.g. 512m or 2g; empty for no limit.",
                                &form.memory,
                            )
                            .w(px(240.)),
                        )
                        .child(
                            form_field("CPUs", "e.g. 0.5 or 2; empty for no limit.", &form.cpus)
                                .w(px(240.)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(div().text_sm().child("Restart"))
                        .children(chips),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(button("limits-go", "Apply", Kind::Primary, busy).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.submit_limits(window, cx);
                            }),
                        ))
                        .child(
                            button("limits-cancel", "Cancel", Kind::Subtle, false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.res.limits_form = None;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(div().text_xs().text_color(theme::text_faint()).child(when)),
                ),
        )
    }

    fn submit_limits(&self, window: &Window, cx: &mut Context<'_, Self>) {
        let (Some(form), Route::Container(id)) = (&self.res.limits_form, &self.route) else {
            return;
        };
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let before = form.before;
        let (memory, cpus) = (read(&form.memory), read(&form.cpus));
        let limits = (|| {
            let mut limits = before;
            // What is shown is rounded, so an untouched field keeps the exact limit.
            if memory != before.memory_text() {
                limits.memory = parse::parse_memory(&memory)?;
            }
            if cpus != before.cpus_text() {
                limits.cpus = parse::parse_cpus(&cpus)?;
            }
            limits.restart = form.restart;
            limits.check().map(|()| limits)
        })();
        let limits = match limits {
            Ok(limits) => limits,
            Err(e) => return self.toast_error(e, cx),
        };
        let (id, route) = (id.clone(), self.route.clone());
        let done = if before.is_running() {
            "The new limits apply."
        } else {
            "The new limits apply when the container is started."
        };
        self.res_op(
            format!("container:{id}"),
            window,
            cx,
            move |c| c.set_limits(&id, &before, &limits),
            move |this, (), _, cx| {
                if this.route == route {
                    this.res.limits_form = None;
                    this.res.notice = Some(done.into());
                }
                cx.notify();
            },
        );
    }
}
