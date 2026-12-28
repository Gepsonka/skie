//! The CLI Tools page: `docker-compose` and `kubectl`, which Skie runs for some of its features.
//! It shows the copies that are installed, and downloads, updates and removes Skie's own.

use gpui::{
    ClickEvent, ClipboardItem, Context, Div, Entity, FontWeight, IntoElement, Render, Window, div,
    prelude::*,
};
use skie_podman::tools::{Seen, Tool, Toolbox, path_line};

use crate::{
    engine::Engine,
    theme,
    ui::{Kind, MONO, badge, button, card, kv, page},
};

/// Stands in for the user's own tools and the internet.
#[cfg(test)]
pub struct ToolboxOverride(pub Toolbox);
#[cfg(test)]
impl gpui::Global for ToolboxOverride {}

pub struct ToolsView {
    engine: Entity<Engine>,
    /// `None` until the page is opened.
    seen: Option<Vec<Seen>>,
    /// Whether the newest versions are being asked for.
    checking: bool,
    /// Tools that are being installed or removed.
    busy: Vec<Tool>,
    /// The tool whose removal waits for a second click.
    armed: Option<Tool>,
}

impl ToolsView {
    pub const fn new(engine: Entity<Engine>) -> Self {
        Self {
            engine,
            seen: None,
            checking: false,
            busy: Vec::new(),
            armed: None,
        }
    }

    fn toolbox(cx: &gpui::App) -> Toolbox {
        #[cfg(test)]
        if let Some(toolbox) = cx.try_global::<ToolboxOverride>() {
            return toolbox.0.clone();
        }
        let _ = cx;
        Toolbox::system()
    }

    #[cfg(test)]
    pub fn seen(&self, tool: Tool) -> Option<&Seen> {
        self.seen.iter().flatten().find(|seen| seen.tool == tool)
    }

    /// Looks for the programs again. Called whenever the page opens.
    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        self.armed = None;
        // One may have been installed outside Skie.
        crate::compose::forget_cli();
        self.look(false, cx);
    }

    /// `check` also asks the internet for the newest versions.
    fn look(&mut self, check: bool, cx: &mut Context<'_, Self>) {
        self.checking |= check;
        cx.notify();
        let toolbox = Self::toolbox(cx);
        cx.spawn(async move |this, cx| {
            let seen = cx
                .background_executor()
                .spawn(async move { toolbox.look(check) })
                .await;
            this.update(cx, |this, cx| {
                if check {
                    this.checking = false;
                }
                this.apply(seen);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The newest versions stay known when an answer is not about them.
    fn apply(&mut self, mut seen: Vec<Seen>) {
        for new in &mut seen {
            if new.latest.is_none() {
                let old = self.seen.iter().flatten().find(|old| old.tool == new.tool);
                new.latest = old.and_then(|old| old.latest.clone());
            }
        }
        self.seen = Some(seen);
    }

    /// Changes Skie's copy of `tool` as a task, then looks again.
    fn change(
        &mut self,
        tool: Tool,
        title: String,
        cx: &mut Context<'_, Self>,
        op: impl FnOnce(&Toolbox) -> skie_podman::Result<()> + Send + 'static,
    ) {
        if self.busy.contains(&tool) {
            return;
        }
        self.busy.push(tool);
        self.armed = None;
        cx.notify();
        let toolbox = Self::toolbox(cx);
        let engine = self.engine.clone();
        let task = engine.update(cx, |engine, cx| {
            cx.notify();
            engine.tasks.start(title)
        });
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { op(&toolbox) })
                .await;
            crate::compose::forget_cli();
            engine
                .update(cx, |engine, cx| {
                    engine
                        .tasks
                        .finish(task, result.map_err(|error| error.to_string()));
                    cx.notify();
                })
                .ok();
            this.update(cx, |this, cx| {
                this.busy.retain(|busy| *busy != tool);
                this.look(false, cx);
            })
            .ok();
        })
        .detach();
    }

    fn install(&mut self, tool: Tool, cx: &mut Context<'_, Self>) {
        self.change(
            tool,
            format!("Download {}", tool.program()),
            cx,
            move |toolbox| toolbox.install(tool).map(drop),
        );
    }

    fn remove(&mut self, tool: Tool, cx: &mut Context<'_, Self>) {
        if self.armed != Some(tool) {
            self.armed = Some(tool);
            cx.notify();
            return;
        }
        self.change(
            tool,
            format!("Remove Skie's {}", tool.program()),
            cx,
            move |toolbox| toolbox.remove(tool),
        );
    }

    fn tool_card(&self, seen: &Seen, cx: &Context<'_, Self>) -> Div {
        let tool = seen.tool;
        let name = tool.program();
        let busy = self.busy.contains(&tool);
        let (color, state) = match (&seen.found, seen.newer()) {
            (None, _) => (theme::gray(), "Not installed"),
            (Some(_), Some(_)) => (theme::amber(), "Newer version available"),
            (Some(_), None) => (theme::green(), "Installed"),
        };
        let newest = match &seen.latest {
            None => "Not checked yet".to_owned(),
            Some(Ok(version)) => version.trim_start_matches('v').to_owned(),
            Some(Err(error)) => format!("Not known: {error}"),
        };
        let is_newest = matches!(seen.latest, Some(Ok(_))) && seen.newer().is_none();
        let label = match &seen.found {
            _ if busy => "Working…",
            None => "Install",
            Some(found) if !found.own => "Install Skie's own copy",
            Some(_) if is_newest => "Up to date",
            Some(_) => "Update",
        };
        let kind = if seen.found.is_none() || (seen.is_own() && seen.newer().is_some()) {
            Kind::Primary
        } else {
            Kind::Subtle
        };
        let install = button(
            format!("tool-install-{name}"),
            label,
            kind,
            busy || (seen.is_own() && is_newest),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.install(tool, cx)));
        let remove = seen.is_own().then(|| {
            let label = if self.armed == Some(tool) {
                "Really remove?"
            } else {
                "Remove"
            };
            button(format!("tool-remove-{name}"), label, Kind::Danger, busy)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.remove(tool, cx)))
        });
        card()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                            .child(badge(state, color)),
                    )
                    .child(div().flex().gap_2().children(remove).child(install)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme::text_dim())
                    .child(tool.purpose()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .children(seen.found.as_ref().map(|found| {
                        let version = found.version.as_deref().unwrap_or("It does not say");
                        kv("Version", version)
                    }))
                    .child(kv("Newest", newest))
                    .children(seen.found.as_ref().map(|found| {
                        let whose = if found.own { " (Skie's own copy)" } else { "" };
                        kv("Program", format!("{}{whose}", found.path.display()))
                    }))
                    .child(kv("Downloads from", tool.source())),
            )
    }

    /// Where Skie's copies are, and how to use them outside Skie.
    fn terminal_card(cx: &Context<'_, Self>) -> Div {
        let line = path_line(Self::toolbox(cx).dir());
        let copy = line.clone();
        card()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("In your own terminal"),
            )
            .child(div().text_sm().text_color(theme::text_dim()).child(
                "Skie finds its own copies by itself and uses them first. To use them in a terminal too, add their folder to your shell's PATH:",
            ))
            .child(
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
                    .child(div().flex_1().min_w_0().child(line))
                    .child(
                        button("tools-copy-path", "Copy", Kind::Subtle, false).on_click(
                            cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                            }),
                        ),
                    ),
            )
    }
}

impl Render for ToolsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let actions = button(
            "tools-check",
            if self.checking {
                "Checking…"
            } else {
                "Check for updates"
            },
            Kind::Subtle,
            self.checking,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.look(true, cx)));
        let body = self.seen.as_ref().map_or_else(
            || {
                div()
                    .text_sm()
                    .text_color(theme::text_dim())
                    .child("Looking for the programs…")
            },
            |seen| {
                div().size_full().min_h_0().child(
                    div()
                        .id("tools-body")
                        .flex()
                        .flex_col()
                        .gap_3()
                        .size_full()
                        .overflow_y_scroll()
                        .children(seen.iter().map(|seen| self.tool_card(seen, cx)))
                        .child(Self::terminal_card(cx)),
                )
            },
        );
        page(
            "CLI Tools",
            Some("Programs Skie runs for Compose and Kubernetes".to_owned()),
            actions,
            body,
        )
    }
}
