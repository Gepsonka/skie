//! The Tasks page: every tracked engine operation with its state, duration and error.

use gpui::{ClickEvent, Context, Div, FontWeight, div, prelude::*};

use crate::{
    app::Skie,
    tasks::{TaskState, format_duration},
    theme,
    ui::{Kind, badge, button, card, empty, page},
};

impl Skie {
    pub fn tasks_page(&self, cx: &Context<'_, Self>) -> Div {
        let tasks = &self.engine.read(cx).tasks;
        let (running, failed) = (tasks.running(), tasks.failed());
        let clear = button(
            "tasks-clear",
            "Clear finished",
            Kind::Subtle,
            tasks.is_empty() || running == tasks.newest_first().count(),
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.engine
                .update(cx, super::engine::Engine::clear_finished_tasks);
        }));

        let body = if tasks.is_empty() {
            empty(
                "No tasks yet",
                "Pulls, starts, removals and bulk actions show up here while they run.",
            )
        } else if theme::is_neon() {
            // Pastel neon, as in the design: one card for running tasks and one for finished
            // ones, each headed by its title and a count pill, rows split by dividers.
            let row = |t: &crate::tasks::TaskRecord| {
                let (color, label) = state_badge(&t.state);
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_5()
                    .py_3()
                    .border_t_2()
                    .border_color(theme::divider())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(t.title.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::text_faint())
                                    .child(format_duration(t.elapsed())),
                            )
                            .child(badge(label, color)),
                    )
                    .children(match &t.state {
                        TaskState::Failed(msg) => {
                            Some(div().text_xs().text_color(theme::red()).child(msg.clone()))
                        }
                        _ => None,
                    })
            };
            let section = |title: &str, color: gpui::Rgba, rows: Vec<Div>| {
                (!rows.is_empty()).then(|| {
                    card()
                        .flex_none()
                        .p_0()
                        .gap_0()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(gpui::px(10.))
                                .px_5()
                                .py_3()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.to_owned())
                                .child(badge(rows.len().to_string(), color)),
                        )
                        .children(rows)
                })
            };
            let (active, done): (Vec<_>, Vec<_>) = tasks
                .newest_first()
                .partition(|t| matches!(t.state, TaskState::Running));
            div()
                .flex()
                .flex_col()
                .gap_4()
                .children(section(
                    "Running",
                    theme::info(),
                    active.into_iter().map(row).collect(),
                ))
                .children(section(
                    "Finished",
                    theme::green(),
                    done.into_iter().map(row).collect(),
                ))
        } else {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .children(tasks.newest_first().map(|t| {
                    let (color, label) = state_badge(&t.state);
                    card()
                        .flex_none()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(t.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme::text_faint())
                                        .child(format_duration(t.elapsed())),
                                )
                                .child(badge(label, color)),
                        )
                        .children(match &t.state {
                            TaskState::Failed(msg) => {
                                Some(div().text_xs().text_color(theme::red()).child(msg.clone()))
                            }
                            _ => None,
                        })
                }))
        };

        page(
            "Tasks",
            Some(format!("{running} running · {failed} failed")),
            clear,
            div()
                .id("tasks-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        )
    }
}

/// A task state's badge colour and label. Pastel neon shows work in progress in sky, as the
/// design does; the other themes keep amber.
fn state_badge(state: &TaskState) -> (gpui::Rgba, &'static str) {
    match state {
        TaskState::Running if theme::is_neon() => (theme::info(), "Running"),
        TaskState::Running => (theme::amber(), "Running"),
        TaskState::Succeeded => (theme::green(), "Succeeded"),
        TaskState::Failed(_) => (theme::red(), "Failed"),
    }
}
