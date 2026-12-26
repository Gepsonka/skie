//! The widgets that drive `sort.rs`: sortable table headers, row checkboxes and the bulk-action
//! bar shown above a list when rows are selected.

use crate::ui::Clickable as _;
use gpui::{ClickEvent, Context, Div, Stateful, div, prelude::*};
use skie_podman::Client;

use crate::{
    app::Skie,
    engine::{Engine, Snapshot},
    sort::{BulkAction, List, SortKey, bulk_targets},
    theme,
    ui::{Kind, W, button, cell, eid},
};

/// The default network cannot be removed, so it cannot be selected either.
const DEFAULT_NETWORK: &str = "podman";

/// The id (or name) a list row is selected and operated on by.
pub fn row_ids(list: List, snap: &Snapshot) -> Vec<String> {
    match list {
        List::Containers => snap.containers.iter().map(|c| c.id.clone()).collect(),
        List::Images => snap.images.iter().map(|i| i.id.clone()).collect(),
        List::Pods => snap.pods.iter().map(|p| p.id.clone()).collect(),
        List::Volumes => snap.volumes.iter().map(|v| v.name.clone()).collect(),
        List::Networks => snap
            .networks
            .iter()
            .filter(|n| n.name != DEFAULT_NETWORK)
            .map(|n| n.name.clone())
            .collect(),
    }
}

/// `(id, running)` for each object, used to decide what Start/Stop apply to.
fn bulk_items(list: List, snap: &Snapshot) -> Vec<(String, bool)> {
    match list {
        List::Containers => snap
            .containers
            .iter()
            .map(|c| (c.id.clone(), c.is_running()))
            .collect(),
        List::Pods => snap
            .pods
            .iter()
            .map(|p| (p.id.clone(), p.status == "Running"))
            .collect(),
        _ => row_ids(list, snap)
            .into_iter()
            .map(|id| (id, false))
            .collect(),
    }
}

/// The `Engine::busy` key the row buttons use for an object.
fn busy_key(list: List, id: &str) -> String {
    let prefix = match list {
        List::Containers => "container",
        List::Images => "image",
        List::Pods => "pod",
        List::Volumes => "volume",
        List::Networks => "network",
    };
    format!("{prefix}:{id}")
}

/// "2 of 5 failed: a: boom; b: bang"
pub fn summarize_failures(total: usize, failures: &[String]) -> String {
    format!(
        "{} of {total} failed: {}",
        failures.len(),
        failures.join("; ")
    )
}

/// Runs `action` on every id in turn, collecting failures instead of stopping at the first.
fn bulk_op(
    list: List,
    action: BulkAction,
    ids: Vec<String>,
) -> impl FnOnce(Client) -> Result<(), String> + Send + 'static {
    move |c| {
        let mut failures = Vec::new();
        for id in &ids {
            let result = match (list, action) {
                (List::Containers, BulkAction::Start) => c.start_container(id),
                (List::Containers, BulkAction::Stop) => c.stop_container(id),
                (List::Containers, BulkAction::Remove) => c.remove_container(id, true),
                (List::Images, BulkAction::Remove) => c.remove_image(id, false),
                (List::Pods, BulkAction::Start) => c.start_pod(id),
                (List::Pods, BulkAction::Stop) => c.stop_pod(id),
                (List::Pods, BulkAction::Remove) => c.remove_pod(id, true),
                (List::Volumes, BulkAction::Remove) => c.remove_volume(id, false),
                (List::Networks, BulkAction::Remove) => c.remove_network(id, false),
                _ => Ok(()),
            };
            if let Err(e) = result {
                let short = id.get(..12).unwrap_or(id);
                failures.push(format!("{short}: {e}"));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(summarize_failures(ids.len(), &failures))
        }
    }
}

pub fn checkbox(id: String, checked: bool) -> Stateful<Div> {
    let selector = id.clone();
    div()
        .id(eid(id))
        .debug_selector(move || selector)
        .flex()
        .items_center()
        .justify_center()
        .size_4()
        .rounded_sm()
        .border_2()
        .clickable_outlined()
        .border_color(if checked {
            theme::accent()
        } else {
            theme::text_faint()
        })
        .when(checked, |d| {
            d.bg(theme::accent())
                .child(div().text_xs().text_color(theme::text()).child("✓"))
        })
}

impl Skie {
    /// Drops selected ids that no longer exist. Called before every render.
    pub fn prune_selection(&mut self, cx: &Context<'_, Self>) {
        let snap = &self.engine.read(cx).snapshot;
        for list in [
            List::Containers,
            List::Images,
            List::Pods,
            List::Volumes,
            List::Networks,
        ] {
            self.lists.retain_existing(list, &row_ids(list, snap));
        }
    }

    pub fn row_checkbox(&self, list: List, id: &str, cx: &Context<'_, Self>) -> Div {
        let checked = self.lists.is_selected(list, id);
        let target = id.to_owned();
        cell(
            W::Fixed(32.),
            checkbox(format!("sel-{list:?}-{id}"), checked).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.lists.toggle(list, &target);
                    cx.notify();
                },
            )),
        )
    }

    /// Table header with a select-all checkbox and clickable sort columns. `keys` lines up with
    /// `cols`: `Some(key)` makes that column sortable.
    pub fn list_header(
        &self,
        list: List,
        cols: &[(&str, W)],
        keys: &[Option<SortKey>],
        visible: Vec<String>,
        cx: &Context<'_, Self>,
    ) -> Div {
        let sort = self.lists.sort(list);
        let all = !visible.is_empty() && visible.iter().all(|id| self.lists.is_selected(list, id));
        let select_all = cell(
            W::Fixed(32.),
            checkbox(format!("sel-all-{list:?}"), all).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.lists.toggle_all(list, &visible);
                    cx.notify();
                },
            )),
        );
        let columns = cols.iter().zip(keys).map(|((title, w), key)| {
            let label = title.to_uppercase();
            let Some(key) = *key else {
                return cell(*w, label);
            };
            let active = sort.key == key;
            cell(
                *w,
                div()
                    .id(eid(format!("sort-{list:?}-{title}")))
                    .flex()
                    .gap_1()
                    .clickable()
                    .when(active, |d| d.text_color(theme::text()))
                    .hover(|s| s.text_color(theme::text()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.lists.toggle_sort(list, key);
                        cx.notify();
                    }))
                    .child(label)
                    .children(active.then(|| sort.arrow())),
            )
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(gpui::rems(2.))
            .min_w(gpui::rems(crate::ui::table_min_width(cols, 32.)))
            .px_3()
            .border_b_2()
            .border_color(theme::border())
            .text_xs()
            .text_color(theme::text_faint())
            .child(select_all)
            .children(columns)
    }

    /// `table` with the bulk-action bar on top while anything is selected.
    pub fn with_bulk_bar(
        &self,
        list: List,
        engine: &Engine,
        table: Div,
        cx: &Context<'_, Self>,
    ) -> Div {
        let selected = self.lists.selected(list);
        let bar = (!selected.is_empty()).then(|| {
            let items = bulk_items(list, &engine.snapshot);
            let buttons = list.bulk_actions().iter().map(|&action| {
                let targets = bulk_targets(action, &items, &selected);
                let disabled = targets.is_empty()
                    || targets.iter().any(|id| engine.is_busy(&busy_key(list, id)));
                let kind = if action == BulkAction::Remove {
                    Kind::Danger
                } else {
                    Kind::Subtle
                };
                let label = format!("{} ({})", action.label(), targets.len());
                button(
                    format!("bulk-{list:?}-{}", action.label()),
                    &label,
                    kind,
                    disabled,
                )
                .when(!disabled, |b| {
                    b.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.run_bulk(list, action, cx);
                    }))
                })
            });
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(theme::surface())
                .border_2()
                .border_color(theme::border())
                .child(
                    div()
                        .flex_1()
                        .text_sm()
                        .child(format!("{} selected", selected.len())),
                )
                .children(buttons)
                .child(
                    button(format!("bulk-clear-{list:?}"), "Clear", Kind::Subtle, false).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.lists.clear(list);
                            cx.notify();
                        }),
                    ),
                )
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .children(bar)
            .child(table)
    }

    /// Applies `action` to the selected rows as one tracked task.
    pub fn run_bulk(&mut self, list: List, action: BulkAction, cx: &mut Context<'_, Self>) {
        let items = bulk_items(list, &self.engine.read(cx).snapshot);
        let targets = bulk_targets(action, &items, &self.lists.selected(list));
        if targets.is_empty() {
            return;
        }
        if action == BulkAction::Save {
            // Keeps the selection, as the file dialog can still be cancelled.
            self.save_images(&targets, cx);
            return;
        }
        let n = targets.len();
        let title = format!("{} {n} {}", action.verb(), list.noun(n));
        let keys = targets.iter().map(|id| busy_key(list, id)).collect();
        let op = bulk_op(list, action, targets);
        self.engine
            .update(cx, |e, cx| e.run_task(title, keys, cx, op));
        self.lists.clear(list);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use skie_podman::models::{Container, Network, Pod, Volume};

    use super::*;

    #[test]
    fn default_network_is_not_selectable() {
        let snap = Snapshot {
            networks: vec![
                Network {
                    name: "podman".into(),
                    ..Default::default()
                },
                Network {
                    name: "app".into(),
                    ..Default::default()
                },
            ],
            volumes: vec![Volume {
                name: "v".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(row_ids(List::Networks, &snap), ["app"]);
        assert_eq!(row_ids(List::Volumes, &snap), ["v"]);
    }

    #[test]
    fn bulk_items_report_running_state() {
        let snap = Snapshot {
            containers: vec![
                Container {
                    id: "a".into(),
                    state: "running".into(),
                    ..Default::default()
                },
                Container {
                    id: "b".into(),
                    state: "exited".into(),
                    ..Default::default()
                },
            ],
            pods: vec![Pod {
                id: "p".into(),
                status: "Running".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            bulk_items(List::Containers, &snap),
            [("a".to_owned(), true), ("b".to_owned(), false)]
        );
        assert_eq!(bulk_items(List::Pods, &snap), [("p".to_owned(), true)]);
    }

    #[test]
    fn busy_keys_match_the_row_buttons() {
        assert_eq!(busy_key(List::Containers, "abc"), "container:abc");
        assert_eq!(busy_key(List::Volumes, "data"), "volume:data");
    }

    #[test]
    fn summarizes_partial_failures() {
        assert_eq!(
            summarize_failures(5, &["a: boom".into(), "b: bang".into()]),
            "2 of 5 failed: a: boom; b: bang"
        );
    }
}
