//! Root view: window chrome, sidebar navigation, and page routing.

use gpui::{
    Context, Div, Entity, FontWeight, IntoElement, Render, SharedString, Window, WindowControlArea,
    div, prelude::*, px,
};

use crate::{
    engine::{Connection, Engine},
    pages, theme,
    ui::{self, Kind},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Dashboard,
    Containers,
    Images,
    Pods,
    Volumes,
    Networks,
    Machines,
}

impl Page {
    const ALL: [Page; 7] = [
        Page::Dashboard,
        Page::Containers,
        Page::Images,
        Page::Pods,
        Page::Volumes,
        Page::Networks,
        Page::Machines,
    ];

    fn label(self) -> &'static str {
        match self {
            Page::Dashboard => "Dashboard",
            Page::Containers => "Containers",
            Page::Images => "Images",
            Page::Pods => "Pods",
            Page::Volumes => "Volumes",
            Page::Networks => "Networks",
            Page::Machines => "Podman Machines",
        }
    }
}

pub struct Skie {
    pub engine: Entity<Engine>,
    pub page: Page,
}

impl Skie {
    pub fn new(engine: Entity<Engine>, cx: &mut Context<Self>) -> Self {
        cx.observe(&engine, |_, _, cx| cx.notify()).detach();
        // Dev convenience: `SKIE_PAGE=containers cargo run` opens straight to that page.
        let wanted = std::env::var("SKIE_PAGE").unwrap_or_default().to_lowercase();
        let page = Page::ALL
            .into_iter()
            .find(|p| !wanted.is_empty() && p.label().to_lowercase().contains(&wanted))
            .unwrap_or(Page::Dashboard);
        Self { engine, page }
    }

    fn sidebar(&self, cx: &Context<Self>) -> Div {
        let engine = self.engine.read(cx);
        let snap = &engine.snapshot;
        let count = |p: Page| -> Option<usize> {
            match p {
                Page::Containers => Some(snap.containers.len()),
                Page::Images => Some(snap.images.len()),
                Page::Pods => Some(snap.pods.len()),
                Page::Volumes => Some(snap.volumes.len()),
                Page::Networks => Some(snap.networks.len()),
                _ => None,
            }
        };

        let items = Page::ALL.into_iter().map(|p| {
            let active = self.page == p;
            div()
                .id(SharedString::from(format!("nav-{}", p.label())))
                .flex()
                .items_center()
                .justify_between()
                .px_3()
                .py_2()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .text_color(if active {
                    theme::text()
                } else {
                    theme::text_dim()
                })
                .when(active, |d| {
                    d.bg(theme::surface_hover()).font_weight(FontWeight::MEDIUM)
                })
                .hover(|s| s.bg(theme::surface_hover()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.page = p;
                    cx.notify();
                }))
                .child(p.label())
                .children(count(p).filter(|_| engine.is_running()).map(|n| {
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child(n.to_string())
                }))
        });

        let (dot, status) = connection_status(engine);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(220.))
            .h_full()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            // Room for the macOS traffic lights; also a window drag handle.
            .child(
                div()
                    .window_control_area(WindowControlArea::Drag)
                    .flex_none()
                    .h(px(52.))
                    .flex()
                    .items_end()
                    .px_4()
                    .pb_2()
                    .pl(px(80.))
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .child("Skie"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap_0p5()
                    .px_2()
                    .children(items),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(ui::badge(status, dot))
                    .children(engine.podman_version.clone().map(|v| {
                        div()
                            .text_xs()
                            .text_color(theme::text_faint())
                            .child(format!("Podman {v}"))
                    })),
            )
    }

    fn error_banner(&self, cx: &Context<Self>) -> Option<Div> {
        let err = self.engine.read(cx).last_error.clone()?;
        Some(
            div()
                .absolute()
                .bottom_4()
                .right_4()
                .max_w(px(480.))
                .flex()
                .items_center()
                .gap_3()
                .px_4()
                .py_3()
                .rounded_lg()
                .bg(theme::surface())
                .border_1()
                .border_color(theme::red())
                .text_sm()
                .child(div().flex_1().child(err))
                .child(
                    ui::button("dismiss-error", "Dismiss", Kind::Subtle, false).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.engine.update(cx, |e, cx| e.dismiss_error(cx));
                        }),
                    ),
                ),
        )
    }
}

fn connection_status(engine: &Engine) -> (gpui::Rgba, String) {
    match &engine.connection {
        Connection::Running => (theme::green(), "Podman running".into()),
        Connection::Connecting => (theme::amber(), "Connecting…".into()),
        Connection::NoPodman => (theme::red(), "Podman not installed".into()),
        Connection::MachineStopped(_) => (theme::gray(), "Machine stopped".into()),
        Connection::MachineStarting(_) => (theme::amber(), "Machine starting…".into()),
        Connection::Unreachable(_) => (theme::red(), "Engine unreachable".into()),
    }
}

impl Render for Skie {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let engine = self.engine.read(cx);
        let content = match self.page {
            Page::Dashboard => pages::dashboard(engine, cx),
            Page::Containers => pages::containers(engine, cx),
            Page::Images => pages::images(engine, cx),
            Page::Pods => pages::pods(engine, cx),
            Page::Volumes => pages::volumes(engine, cx),
            Page::Networks => pages::networks(engine, cx),
            Page::Machines => pages::machines(engine, cx),
        };

        div()
            .relative()
            .flex()
            .size_full()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_size(px(13.))
            .child(self.sidebar(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    // Keeps page content clear of the draggable titlebar strip.
                    .child(
                        div()
                            .window_control_area(WindowControlArea::Drag)
                            .flex_none()
                            .h(px(28.)),
                    )
                    .child(div().flex_1().min_h_0().child(content)),
            )
            .children(self.error_banner(cx))
    }
}
