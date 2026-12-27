//! The Compose page: containers grouped by compose project, with up / down / start / stop /
//! restart / remove for each project.

use crate::ui::Clickable as _;
use std::sync::RwLock;

use gpui::{ClickEvent, Context, Div, FontWeight, Rgba, div, prelude::*, px};
use skie_podman::{
    Client,
    compose::{self, ComposeAction, ComposeCli, ComposeProject, ProjectStatus},
};

use crate::{
    app::{Route, Skie},
    engine::Engine,
    theme,
    ui::{Kind, W, badge, button, card, eid, empty},
};

/// What is known about the compose front end. It is looked up once, and after [`forget_cli`].
enum Lookup {
    NotYet,
    Done(Option<ComposeCli>),
}

static CLI: RwLock<Lookup> = RwLock::new(Lookup::NotYet);

fn cli() -> Option<ComposeCli> {
    if let Ok(known) = CLI.read()
        && let Lookup::Done(cli) = &*known
    {
        return cli.clone();
    }
    let found = compose::detect_cli();
    if let Ok(mut known) = CLI.write() {
        *known = Lookup::Done(found.clone());
    }
    found
}

/// Looks for the compose front end again next time: one was installed or removed.
pub fn forget_cli() {
    if let Ok(mut known) = CLI.write() {
        *known = Lookup::NotYet;
    }
}

fn status_badge(status: ProjectStatus) -> (Rgba, &'static str) {
    match status {
        ProjectStatus::Running => (theme::green(), "Running"),
        ProjectStatus::Partial => (theme::amber(), "Partially running"),
        ProjectStatus::Stopped => (theme::gray(), "Stopped"),
    }
}

/// The number of compose projects, for the sidebar.
pub fn project_count(engine: &Engine) -> usize {
    compose::group_projects(&engine.snapshot.containers).len()
}

impl Skie {
    /// Spawns a project operation; `key` marks the project busy while it runs.
    fn project_op(
        cx: &Context<'_, Self>,
        project: &ComposeProject,
        op: impl Fn(&Client, &ComposeProject) -> skie_podman::Result<()> + Clone + Send + 'static,
    ) -> impl Fn(&ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static {
        let key = format!("compose:{}", project.name);
        let project = project.clone();
        cx.listener(move |this, _: &ClickEvent, _, cx| {
            let (key, project, op) = (key.clone(), project.clone(), op.clone());
            this.engine
                .update(cx, |e, cx| e.run_op(key, cx, move |c| op(&c, &project)));
        })
    }

    pub fn compose_page(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let projects = compose::group_projects(&engine.snapshot.containers);
        let q = self.filter.read(cx).value().trim().to_lowercase();
        let visible: Vec<&ComposeProject> = projects
            .iter()
            .filter(|p| {
                q.is_empty()
                    || p.name.to_lowercase().contains(&q)
                    || p.containers.iter().any(|c| {
                        c.name().to_lowercase().contains(&q)
                            || c.image.to_lowercase().contains(&q)
                            || compose::service_of(c).to_lowercase().contains(&q)
                    })
            })
            .collect();
        let subtitle = format!(
            "{} project{}",
            projects.len(),
            if projects.len() == 1 { "" } else { "s" }
        );
        self.gated(
            engine,
            cx,
            "Compose",
            subtitle,
            self.search_box(),
            || {
                let notice = match cli() {
                    Some(_) => None,
                    None => Some(
                        "No compose provider found. Install one on the CLI Tools page to enable Up \
                         and Down; the other actions work without it.",
                    ),
                };
                let body = if visible.is_empty() {
                    empty(
                        if projects.is_empty() {
                            "No compose projects"
                        } else {
                            "No matching projects"
                        },
                        "Containers started with `podman compose up` are grouped here by their project label.",
                    )
                } else {
                    div().flex().flex_col().flex_1().min_h_0().child(
                        div()
                            .id("compose-list")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .gap_3()
                            .children(visible.iter().map(|p| Self::project_card(p, engine, cx))),
                    )
                };
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .children(notice.map(|n| {
                        div()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_2()
                            .border_color(theme::amber())
                            .text_xs()
                            .text_color(theme::text_dim())
                            .child(n)
                    }))
                    .child(body)
            },
        )
    }

    fn project_card(p: &ComposeProject, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let key = format!("compose:{}", p.name);
        let busy = engine.is_busy(&key);
        let (color, label) = status_badge(p.status());
        let have_cli = cli().is_some();
        let n = &p.name;

        let up = button(
            format!("cp-up-{n}"),
            "Up",
            Kind::Primary,
            busy || !have_cli || !p.can_up(),
        )
        .on_click(Self::project_op(cx, p, |c, p| {
            let cli =
                cli().ok_or_else(|| skie_podman::Error::Invalid("no compose provider".into()))?;
            compose::run_compose(&cli, c.socket(), p, ComposeAction::Up)
        }));
        let down = button(
            format!("cp-down-{n}"),
            "Down",
            Kind::Subtle,
            busy || !have_cli,
        )
        .on_click(Self::project_op(cx, p, |c, p| {
            let cli =
                cli().ok_or_else(|| skie_podman::Error::Invalid("no compose provider".into()))?;
            compose::run_compose(&cli, c.socket(), p, ComposeAction::Down)
        }));
        let start = button(
            format!("cp-start-{n}"),
            "Start",
            Kind::Subtle,
            busy || p.status() == ProjectStatus::Running,
        )
        .on_click(Self::project_op(cx, p, Client::start_project));
        let stop = button(
            format!("cp-stop-{n}"),
            "Stop",
            Kind::Subtle,
            busy || p.status() == ProjectStatus::Stopped,
        )
        .on_click(Self::project_op(cx, p, Client::stop_project));
        let restart = button(format!("cp-restart-{n}"), "Restart", Kind::Subtle, busy)
            .on_click(Self::project_op(cx, p, Client::restart_project));
        let remove = button(format!("cp-rm-{n}"), "Remove", Kind::Danger, busy)
            .on_click(Self::project_op(cx, p, Client::remove_project));

        let cols = [W::Fixed(160.), W::Flex, W::Fixed(110.), W::Fixed(220.)];
        let rows = p.containers.iter().map(|c| {
            let id = c.id.clone();
            let (color, state) = match c.container_state() {
                skie_podman::models::ContainerState::Running => (theme::green(), "Running"),
                skie_podman::models::ContainerState::Paused => (theme::amber(), "Paused"),
                skie_podman::models::ContainerState::Created => (theme::amber(), "Created"),
                _ => (theme::gray(), "Exited"),
            };
            div()
                .id(eid(format!("cp-row-{}", c.id)))
                .debug_selector({
                    let id = c.id.clone();
                    move || format!("cp-row-{id}")
                })
                .flex()
                .items_center()
                .h(px(34.))
                .text_sm()
                .clickable()
                .rounded_md()
                .hover(|s| s.bg(theme::surface_hover()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.go(Route::Container(id.clone()), window, cx);
                }))
                .child(crate::ui::text_cell(cols[0], compose::service_of(c)))
                .child(crate::ui::text_cell(cols[1], c.name().to_owned()))
                .child(crate::ui::cell(cols[2], badge(state, color)))
                .child(crate::ui::text_cell(cols[3], c.image.clone()))
        });

        card()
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
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(p.name.clone()),
                                    )
                                    .child(badge(label, color)),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::text_dim())
                                    .truncate()
                                    .child(format!(
                                        "{}/{} running · {}{}",
                                        p.running(),
                                        p.containers.len(),
                                        p.services().join(", "),
                                        p.working_dir
                                            .as_deref()
                                            .map(|d| format!(" · {d}"))
                                            .unwrap_or_default()
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap_2()
                            .child(up)
                            .child(down)
                            .child(start)
                            .child(stop)
                            .child(restart)
                            .child(remove),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .h(px(26.))
                            .items_center()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .child(crate::ui::text_cell(cols[0], "SERVICE"))
                            .child(crate::ui::text_cell(cols[1], "CONTAINER"))
                            .child(crate::ui::text_cell(cols[2], "STATE"))
                            .child(crate::ui::text_cell(cols[3], "IMAGE")),
                    )
                    .children(rows),
            )
            .when(busy, |c| {
                c.child(
                    div()
                        .text_xs()
                        .text_color(theme::text_dim())
                        .child(format!("Working on “{}”…", p.name)),
                )
            })
    }
}
