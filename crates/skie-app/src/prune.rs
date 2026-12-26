//! "Prune" on the list pages: says what would be removed, asks, and reports what was.

use gpui::{ClickEvent, Context, Div, Stateful, Window, div, prelude::*};
use skie_podman::{Prune, Pruned};

use crate::{
    app::Skie,
    engine::Engine,
    fmt,
    sort::List,
    theme,
    ui::{Kind, button},
};

/// The question, and the answers that remove something (button id, label, what it removes).
const fn choices(list: List) -> (&'static str, &'static [(&'static str, &'static str, Prune)]) {
    match list {
        List::Containers => (
            "Remove all stopped containers? Files changed inside them are lost. Volumes are kept.",
            &[("prune-go", "Remove stopped", Prune::Containers)],
        ),
        List::Pods => (
            "Remove all stopped pods and the containers in them?",
            &[("prune-go", "Remove stopped", Prune::Pods)],
        ),
        List::Images => (
            "Remove only untagged images (leftovers of builds and pulls), or every image no container uses? Removed images have to be pulled or built again.",
            &[
                ("prune-untagged", "Untagged only", Prune::UntaggedImages),
                ("prune-go", "All unused", Prune::UnusedImages),
            ],
        ),
        List::Volumes => (
            "Remove all volumes no container uses? The data in them is lost.",
            &[("prune-go", "Remove unused", Prune::Volumes)],
        ),
        List::Networks => (
            "Remove all networks no container uses? The default network is kept.",
            &[("prune-go", "Remove unused", Prune::Networks)],
        ),
    }
}

/// What to call the things that were (not) removed.
const fn noun(what: Prune) -> &'static str {
    match what {
        Prune::Containers => "stopped container",
        Prune::Pods => "stopped pod",
        Prune::UntaggedImages => "untagged image",
        Prune::UnusedImages => "unused image",
        Prune::Volumes => "unused volume",
        Prune::Networks => "unused network",
    }
}

fn summary(what: Prune, pruned: &[Pruned]) -> String {
    let noun = noun(what);
    let removed = pruned.iter().filter(|p| p.error.is_none()).count();
    let freed: u64 = pruned.iter().map(|p| p.size).sum();
    let failed: Vec<&str> = pruned.iter().filter_map(|p| p.error.as_deref()).collect();
    let mut text = match (removed, freed) {
        (0, _) if failed.is_empty() => return format!("There were no {noun}s to remove."),
        (_, 0) => format!("Removed {}.", fmt::count(removed, noun)),
        _ => format!(
            "Removed {} ({} freed).",
            fmt::count(removed, noun),
            fmt::bytes(freed)
        ),
    };
    if !failed.is_empty() {
        text.push_str(" Failed: ");
        text.push_str(&failed.join("; "));
    }
    text
}

/// Before 5.5, Podman counts the images inside a multi-platform one as untagged leftovers.
fn prunes_listed_images(podman: &str) -> bool {
    let mut parts = podman.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
    let version = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    version < (5, 5)
}

fn busy_key(list: List) -> String {
    format!("prune:{list:?}")
}

impl Skie {
    /// Opens (or closes) the question for this list.
    pub fn prune_button(list: List, engine: &Engine, cx: &Context<'_, Self>) -> Stateful<Div> {
        let busy = engine.is_busy(&busy_key(list));
        button(
            format!("prune-{list:?}"),
            if busy { "Pruning…" } else { "Prune…" },
            Kind::Subtle,
            busy,
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.res.prune = (this.res.prune != Some(list)).then_some(list);
            this.res.notice = None;
            cx.notify();
        }))
    }

    /// The question itself, while it is open.
    pub fn prune_bar(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let list = self.res.prune?;
        let (question, answers) = choices(list);
        let engine = self.engine.read(cx);
        let breaks_lists = list == List::Images
            && engine.snapshot.images.iter().any(|i| i.is_manifest_list)
            && prunes_listed_images(&engine.snapshot.info.version.version);
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_4()
                .py_2()
                .rounded_lg()
                .bg(theme::surface())
                .border_2()
                .border_color(theme::red())
                .text_sm()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(question)
                        .children(breaks_lists.then_some(
                            "With this version of Podman, that includes the images inside your multi-platform images, which stop working.",
                        )),
                )
                .children(answers.iter().map(|&(id, label, what)| {
                    button(id, label, Kind::Danger, false).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| this.prune(list, what, window, cx),
                    ))
                }))
                .child(
                    button("prune-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.res.prune = None;
                            cx.notify();
                        },
                    )),
                ),
        )
    }

    fn prune(&mut self, list: List, what: Prune, window: &Window, cx: &mut Context<'_, Self>) {
        self.res.prune = None;
        let route = self.route.clone();
        self.res_op(
            busy_key(list),
            window,
            cx,
            move |c| c.prune(what, None),
            move |this, pruned, _, cx| {
                // Pruning images can take a while; don't report it on some other page.
                if this.route == route {
                    this.res.notice = Some(summary(what, &pruned));
                }
                cx.notify();
            },
        );
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pruned(size: u64, error: Option<&str>) -> Pruned {
        Pruned {
            name: "x".into(),
            size,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn older_versions_prune_the_images_in_lists() {
        for (version, expected) in [
            ("4.9.3", true),
            ("5.4.2", true),
            ("5.5.0", false),
            ("5.10.0-dev", false),
            ("6.0.0", false),
        ] {
            assert_eq!(prunes_listed_images(version), expected, "{version}");
        }
    }

    #[test]
    fn summaries_count_what_was_removed() {
        assert_eq!(
            summary(Prune::Pods, &[]),
            "There were no stopped pods to remove."
        );
        assert_eq!(
            summary(Prune::Networks, &[pruned(0, None)]),
            "Removed 1 unused network."
        );
        assert_eq!(
            summary(Prune::UnusedImages, &[pruned(1000, None), pruned(24, None)]),
            "Removed 2 unused images (1.0 KB freed)."
        );
        assert_eq!(
            summary(
                Prune::Volumes,
                &[pruned(0, None), pruned(0, Some("in use"))]
            ),
            "Removed 1 unused volume. Failed: in use"
        );
    }
}
