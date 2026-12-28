//! The page of one local image: its names and users, how it was built, and `podman inspect`.

use gpui::{ClickEvent, Context, Div, FontWeight, Rgba, div, prelude::*, px, rems};
use skie_extensions::{ImageCheck, ImageReport, Severity, image_checkers};
use skie_podman::{HistoryEntry, models::Image};

use crate::{
    app::{Page, Route, Skie},
    archives::image_references,
    engine::Engine,
    fmt,
    resources::{ResTab, find_image},
    theme,
    ui::{
        Clickable as _, Kind, MONO, W, button, card, cell, eid, empty, kv, page, table,
        table_header, table_row, text_cell,
    },
};

/// The name Podman knows an image by: its first tag, or its id when it has none.
fn reference(image: &Image) -> String {
    image_references(image)
        .into_iter()
        .next()
        .unwrap_or_else(|| image.id.clone())
}

/// The size to show. Of a multi-platform image Podman reports the size of the list, some 100 bytes.
pub fn image_size(image: &Image) -> String {
    if image.is_manifest_list {
        "multi-arch".into()
    } else {
        fmt::bytes(u64::try_from(image.size).unwrap_or(0))
    }
}

impl Skie {
    /// The repository cell of the image list, which opens the image's page.
    pub fn image_link(image: &Image, width: W, cx: &Context<'_, Self>) -> Div {
        let (repo, _) = image.primary_tag();
        let id = image.id.clone();
        let selector = format!("open-img-{id}");
        cell(
            width,
            div()
                .id(eid(selector.clone()))
                .debug_selector(move || selector)
                .min_w_0()
                .truncate()
                .clickable()
                .text_color(theme::accent_text())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.go(Route::ImageDetail(id.clone()), window, cx);
                }))
                .child(fmt::short_image(&repo).to_owned()),
        )
    }

    /// `key` is what [`find_image`] takes.
    pub fn image_detail(&self, key: &str, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let back = button("back-images", "← Images", Kind::Subtle, false).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Images), window, cx),
        ));
        let Some(image) = find_image(&engine.snapshot.images, key) else {
            return page(
                "Image",
                None,
                back,
                if engine.is_running() {
                    empty("This image no longer exists", "It may have been removed.")
                } else {
                    self.offline(engine, cx)
                },
            );
        };
        let name = reference(image);
        let file_stem = crate::archives::file_stem(&name);
        let body = match self.res.tab {
            ResTab::History => self.history_table(cx),
            ResTab::Checks => self.check_reports(cx),
            ResTab::Inspect => Self::text_panel(
                cx,
                "image-inspect",
                &self.res.inspect,
                &self.res.inspect_scroll,
                "details",
                format!("{file_stem}-inspect.json"),
                None,
            ),
            ResTab::Summary | ResTab::Kube => self.image_summary(image, engine, cx),
        };
        let mut tabs = vec![(ResTab::Summary, "Summary")];
        if !image.is_manifest_list {
            // Each platform's image has a history of its own.
            tabs.push((ResTab::History, "History"));
        }
        if !image_checkers(&self.extensions.read(cx).list).is_empty() {
            tabs.push((ResTab::Checks, "Checks"));
        }
        tabs.push((ResTab::Inspect, "Inspect"));
        page(
            fmt::short_image(&name),
            Some(format!("{} · {}", image_size(image), image.short_id())),
            div()
                .flex()
                .gap_2()
                .child(back)
                .children(Self::image_actions(image, &name, engine, cx)),
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .child(self.res_tabs(cx, &tabs))
                .child(body),
        )
    }

    fn image_actions(
        image: &Image,
        name: &str,
        engine: &Engine,
        cx: &Context<'_, Self>,
    ) -> [gpui::Stateful<Div>; 4] {
        let key = format!("image:{}", image.id);
        let busy = engine.is_busy(&key);
        let (run_ref, ops_ref) = (name.to_owned(), name.to_owned());
        let (save_id, delete_id) = (image.id.clone(), image.id.clone());
        [
            button("img-run", "Run", Kind::Primary, false).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    this.go(Route::Run(run_ref.clone()), window, cx);
                },
            )),
            button("img-ops", "Tag / Push", Kind::Subtle, false).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    this.go(Route::Image(ops_ref.clone()), window, cx);
                },
            )),
            button("img-save", "Save…", Kind::Subtle, busy).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.save_images(std::slice::from_ref(&save_id), cx);
                },
            )),
            button("img-delete", "Delete", Kind::Danger, busy).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    let id = delete_id.clone();
                    // Stays here when Podman refuses, e.g. because a container uses the image.
                    this.res_op(
                        key.clone(),
                        window,
                        cx,
                        move |c| c.remove_image(&id, false),
                        |this, (), window, cx| this.go(Route::Page(Page::Images), window, cx),
                    );
                },
            )),
        ]
    }

    fn image_summary(&self, image: &Image, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let names = image_references(image);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                card()
                    .flex_none()
                    .child(kv(
                        if names.len() > 1 { "Names" } else { "Name" },
                        if names.is_empty() {
                            "—".into()
                        } else {
                            names.join(", ")
                        },
                    ))
                    .child(kv("ID", image.id.clone()))
                    .child(kv("Size", image_size(image)))
                    .child(kv("Created", fmt::ago(image.created))),
            )
            .children(image.is_manifest_list.then(|| self.platform_card()))
            .child(self.used_by(cx, engine, "image"))
    }

    fn platform_card(&self) -> Div {
        let title = div().text_sm().child("Platforms");
        let card = card().flex_none().child(title);
        match &self.res.platforms {
            None => card.child(kv("", "Loading…")),
            Some(Err(e)) => card.child(kv("", e.clone())),
            Some(Ok(platforms)) => card.children(platforms.iter().map(|p| {
                let name = if p.platform.is_empty() {
                    "unknown"
                } else {
                    &p.platform
                };
                kv(name, p.digest.clone())
            })),
        }
    }

    fn check_reports(&self, cx: &Context<'_, Self>) -> Div {
        let Some(reports) = &self.res.checks else {
            return empty("Checking the image…", "");
        };
        let again = button("img-check-again", "Check again", Kind::Subtle, false)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.check_image(cx)));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(div().flex().flex_none().child(again))
            .child(
                div()
                    .id("image-checks")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_3()
                    .children(reports.iter().map(check_report)),
            )
    }

    fn history_table(&self, cx: &Context<'_, Self>) -> Div {
        let steps = match &self.res.history {
            None => return empty("Loading history…", ""),
            Some(Err(e)) => return empty("Couldn't load history", e),
            Some(Ok(steps)) if steps.is_empty() => return empty("This image has no history", ""),
            Some(Ok(steps)) => steps,
        };
        let cols = [
            ("Created", W::Fixed(90.)),
            ("Size", W::Fixed(80.)),
            ("Step", W::Flex),
        ];
        let rows = steps
            .iter()
            .enumerate()
            .map(|(ix, step)| {
                let created = step.created;
                let size = u64::try_from(step.size).unwrap_or(0);
                let size = if size > 0 {
                    fmt::bytes(size)
                } else {
                    "—".into()
                };
                let full = step_text(step);
                let short = shorten(&full);
                let open = self.res.history_open == Some(ix);
                let is_long = short.is_some();
                let text = match short {
                    // One command per line, as it was most likely written.
                    _ if open => full.replace(" && ", "\n  && "),
                    Some(short) => short,
                    None => full,
                };
                let selector = format!("history-step-{ix}");
                let step = div()
                    .id(eid(selector.clone()))
                    .debug_selector(move || selector)
                    .min_w_0()
                    .flex_1()
                    .font_family(MONO)
                    .text_xs()
                    .when(is_long, |d| {
                        d.clickable()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.res.history_open = (!open).then_some(ix);
                                cx.notify();
                            }))
                    })
                    .child(text);
                table_row()
                    .h_auto()
                    .min_h(rems(2.25))
                    .items_start()
                    .py_1()
                    .child(text_cell(cols[0].1, fmt::ago(created)))
                    .child(text_cell(cols[1].1, size))
                    .child(cell(cols[2].1, step))
            })
            .collect();
        table("image-history", table_header(&cols), rows)
    }
}

/// What one extension found, the worst first.
fn check_report(report: &ImageReport) -> Div {
    let card = card().flex_none().child(
        div()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .child(report.checker.clone()),
    );
    let quiet = |text: String| div().text_sm().text_color(theme::text_dim()).child(text);
    match &report.result {
        Err(error) => card.child(
            div()
                .text_sm()
                .text_color(theme::red())
                .child(format!("Couldn't check this image: {error}")),
        ),
        Ok(checks) if checks.is_empty() => {
            card.child(quiet("Nothing to say about this image.".to_owned()))
        }
        Ok(checks) => card.children(checks.iter().map(|check| {
            let (color, verdict) = verdict(check);
            div()
                .flex()
                .gap_4()
                .child(
                    div()
                        .w(px(80.))
                        .flex_none()
                        .text_sm()
                        .text_color(color)
                        .child(verdict),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().child(check.name.clone()))
                        .children(
                            (!check.description.is_empty())
                                .then(|| quiet(check.description.clone())),
                        ),
                )
        })),
    }
}

/// How one check went, in a word and its colour.
fn verdict(check: &ImageCheck) -> (Rgba, &'static str) {
    if check.passed {
        return (theme::green(), "Passed");
    }
    match check.severity {
        Some(Severity::Critical) => (theme::red(), "Critical"),
        Some(Severity::High) => (theme::red(), "High"),
        Some(Severity::Medium) => (theme::amber(), "Medium"),
        Some(Severity::Low) => (theme::amber(), "Low"),
        None => (theme::red(), "Failed"),
    }
}

fn step_text(step: &HistoryEntry) -> String {
    let instruction = step.instruction();
    // Flattened and imported images say only where they came from, if anything.
    match (instruction.is_empty(), step.comment.is_empty()) {
        (false, _) => instruction,
        (true, false) => step.comment.clone(),
        (true, true) => "—".into(),
    }
}

/// The start of a step that is too long to show whole; `None` when it is short enough.
fn shorten(step: &str) -> Option<String> {
    const MAX: usize = 160;
    let (end, _) = step.char_indices().nth(MAX)?;
    let start = step.get(..end)?;
    // Not in the middle of a word, unless it is one endless word.
    let cut = start.rfind(' ').filter(|ix| *ix > MAX / 2);
    let start = cut.and_then(|ix| start.get(..ix)).unwrap_or(start);
    Some(format!("{start} … (show all)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_long_steps_are_shortened() {
        assert_eq!(shorten("RUN make"), None);
        let long = format!("RUN {}", "install é ".repeat(60));
        let short = shorten(&long).unwrap();
        assert!(short.chars().count() < 180, "{short}");
        assert!(short.starts_with("RUN install é"), "{short}");
        assert!(short.ends_with("(show all)"), "{short}");
        assert!(shorten(&"é".repeat(500)).unwrap().starts_with("éé"));
    }
}
