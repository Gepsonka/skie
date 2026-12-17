//! The Docker compatibility page: is the `docker` CLI served by Podman, by a real Docker engine,
//! or by nothing — plus copy-paste guidance to turn compatibility on.
//!
//! Detection is read-only (it probes sockets with `GET /version`); enabling the compat socket
//! needs root on macOS, so we show the commands rather than running them.

use gpui::{
    ClickEvent, ClipboardItem, Context, Entity, FontWeight, IntoElement, Render, Window, div,
    prelude::*,
};
use skie_podman::docker_compat::{self, Compat, EngineKind, Os, Status};

use crate::{
    engine::Engine,
    theme,
    ui::{Kind, MONO, button, card, kv, page},
};

pub struct DockerView {
    engine: Entity<Engine>,
    compat: Option<Compat>,
    detecting: bool,
}

impl DockerView {
    pub fn new(engine: Entity<Engine>, cx: &mut Context<'_, Self>) -> Self {
        cx.observe(&engine, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            engine,
            compat: None,
            detecting: false,
        };
        this.detect(cx);
        this
    }

    fn detect(&mut self, cx: &mut Context<'_, Self>) {
        if self.detecting {
            return;
        }
        self.detecting = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let compat = cx
                .background_executor()
                .spawn(async { docker_compat::detect() })
                .await;
            this.update(cx, |this, cx| {
                this.detecting = false;
                this.compat = Some(compat);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn describe(status: &Status) -> (gpui::Rgba, &'static str, String) {
    match status {
        Status::PodmanCompat { socket } => (
            theme::green(),
            "Enabled — docker commands run against Podman",
            format!("{} is served by Podman", socket.display()),
        ),
        Status::Docker { socket } => (
            theme::amber(),
            "A real Docker engine is in use",
            format!("{} is served by Docker", socket.display()),
        ),
        Status::Remote { host } => (
            theme::amber(),
            "DOCKER_HOST points at a remote engine",
            host.clone(),
        ),
        Status::Stale { socket } => (
            theme::red(),
            "The Docker socket exists but nothing answers",
            format!("{} is stale or its target is stopped", socket.display()),
        ),
        Status::Other { socket } => (
            theme::amber(),
            "An unrecognised engine answers on the Docker socket",
            socket.display().to_string(),
        ),
        Status::Disabled => (
            theme::gray(),
            "Disabled — no Docker socket",
            "docker commands have no engine to talk to".to_owned(),
        ),
    }
}

impl Render for DockerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let podman_socket = self
            .engine
            .read(cx)
            .client()
            .map(|c| c.socket().to_path_buf());
        let actions = button(
            "docker-recheck",
            if self.detecting {
                "Checking…"
            } else {
                "Re-check"
            },
            Kind::Subtle,
            self.detecting,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.detect(cx)));

        let body = match &self.compat {
            None => div()
                .text_sm()
                .text_color(theme::text_dim())
                .child("Checking sockets…"),
            Some(compat) => {
                let status = compat.status();
                let (color, headline, detail) = describe(&status);

                let status_card = card()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().size_2().rounded_full().bg(color))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(headline)),
                    )
                    .child(div().text_sm().text_color(theme::text_dim()).child(detail))
                    .children(compat.docker_host.as_ref().map(|h| {
                        kv(
                            "DOCKER_HOST",
                            match h {
                                docker_compat::DockerHost::Unix(p) => {
                                    format!("unix://{}", p.display())
                                }
                                docker_compat::DockerHost::Remote(r) => r.clone(),
                            },
                        )
                    }))
                    .children(
                        podman_socket
                            .as_ref()
                            .map(|p| kv("Podman socket", p.display().to_string())),
                    );

                let engines = compat.docker_engines();
                let engines_card = card()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Docker engines"),
                    )
                    .child(if engines.is_empty() {
                        div()
                            .text_sm()
                            .text_color(theme::text_dim())
                            .child("No Docker daemon found. Skie can target one here later.")
                    } else {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(engines.iter().map(|e| {
                                kv(
                                    e.label,
                                    format!(
                                        "Docker {} (API {}) · {}",
                                        e.version,
                                        e.api_version,
                                        e.socket.display()
                                    ),
                                )
                            }))
                    });

                let sockets_card = card()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Sockets checked"),
                    )
                    .children(compat.sockets.iter().map(|s| {
                        let (c, what) = match s.engine.as_ref().map(|e| e.kind) {
                            Some(EngineKind::Podman) => (theme::green(), "Podman"),
                            Some(EngineKind::Docker) => (theme::accent_text(), "Docker"),
                            Some(EngineKind::Unknown) => (theme::amber(), "Unknown engine"),
                            None if s.exists => (theme::red(), "Not answering"),
                            None if s.link_target.is_some() => (theme::red(), "Dangling link"),
                            None => (theme::gray(), "Not present"),
                        };
                        let mut path = s.path.display().to_string();
                        if let Some(t) = &s.link_target {
                            path.push_str(&format!(" → {}", t.display()));
                        }
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .w(gpui::px(120.))
                                    .flex_none()
                                    .text_xs()
                                    .text_color(c)
                                    .child(what),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme::text_dim())
                                    .child(format!("{} · {path}", s.label)),
                            )
                    }));

                let mut guide = div().flex().flex_col().gap_3();
                for (gi, g) in
                    docker_compat::guidance(&status, Os::current(), podman_socket.as_deref())
                        .into_iter()
                        .enumerate()
                {
                    let mut block = card()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(g.title))
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme::text_dim())
                                .child(g.detail),
                        );
                    for (ci, cmd) in g.commands.into_iter().enumerate() {
                        let copy = cmd.clone();
                        block = block.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .px_3()
                                .py_2()
                                .rounded_md()
                                .bg(theme::sidebar())
                                .font_family(MONO)
                                .text_xs()
                                .child(div().flex_1().min_w_0().child(cmd))
                                .child(
                                    button(format!("copy-{gi}-{ci}"), "Copy", Kind::Subtle, false)
                                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                copy.clone(),
                                            ));
                                        })),
                                ),
                        );
                    }
                    guide = guide.child(block);
                }

                div().size_full().min_h_0().child(
                    div()
                        .id("docker-body")
                        .flex()
                        .flex_col()
                        .gap_3()
                        .size_full()
                        .overflow_y_scroll()
                        .child(status_card)
                        .child(guide)
                        .child(engines_card)
                        .child(sockets_card),
                )
            }
        };

        page(
            "Docker Compatibility",
            Some("Use docker-API tools with Podman".to_owned()),
            actions,
            body,
        )
    }
}
