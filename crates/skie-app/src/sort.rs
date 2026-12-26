//! Pure sorting, selection and bulk-action logic for the list pages (no GPUI here, so it is
//! unit-tested directly). The widgets that drive it live in `lists.rs`.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap},
};

use skie_podman::models::{Container, ContainerState, Image, Network, Pod, Volume, parse_rfc3339};

/// The five list pages that support sorting and multi-select.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum List {
    Containers,
    Images,
    Pods,
    Volumes,
    Networks,
}

impl List {
    pub fn default_sort(self) -> Sort {
        match self {
            Self::Containers | Self::Pods => Sort::new(SortKey::Status),
            Self::Images => Sort::new(SortKey::Age),
            Self::Volumes | Self::Networks => Sort::new(SortKey::Name),
        }
    }

    /// Plural noun for task titles ("Remove 3 containers").
    pub const fn noun(self, n: usize) -> &'static str {
        match (self, n == 1) {
            (Self::Containers, true) => "container",
            (Self::Containers, false) => "containers",
            (Self::Images, true) => "image",
            (Self::Images, false) => "images",
            (Self::Pods, true) => "pod",
            (Self::Pods, false) => "pods",
            (Self::Volumes, true) => "volume",
            (Self::Volumes, false) => "volumes",
            (Self::Networks, true) => "network",
            (Self::Networks, false) => "networks",
        }
    }

    /// Which bulk actions make sense on this list.
    pub const fn bulk_actions(self) -> &'static [BulkAction] {
        match self {
            Self::Containers | Self::Pods => {
                &[BulkAction::Start, BulkAction::Stop, BulkAction::Remove]
            }
            Self::Images => &[BulkAction::Save, BulkAction::Remove],
            Self::Volumes | Self::Networks => &[BulkAction::Remove],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SortKey {
    Name,
    Status,
    /// Time since creation: ascending is newest first.
    Age,
    Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

impl Sort {
    /// A sort on `key` in the direction people expect first (largest images first, A→Z names…).
    pub fn new(key: SortKey) -> Self {
        Self {
            key,
            desc: key == SortKey::Size,
        }
    }

    /// What clicking a column header does: flip direction on the active key, else switch to it.
    pub fn toggled(self, key: SortKey) -> Self {
        if self.key == key {
            Self {
                desc: !self.desc,
                ..self
            }
        } else {
            Self::new(key)
        }
    }

    pub const fn arrow(self) -> &'static str {
        if self.desc { "↓" } else { "↑" }
    }
}

/// Sorts `items` by `sort`, breaking ties by name (A→Z, case-insensitive) so order is stable.
fn apply<T>(
    items: &mut [&T],
    sort: Sort,
    name: impl Fn(&T) -> String,
    primary: impl Fn(&T, &T, SortKey) -> Ordering,
) {
    items.sort_by(|a, b| {
        let mut o = primary(a, b, sort.key);
        if sort.desc {
            o = o.reverse();
        }
        o.then_with(|| name(a).cmp(&name(b)))
    });
}

fn lower(s: &str) -> String {
    s.to_lowercase()
}

fn newest_first(a: i64, b: i64) -> Ordering {
    b.cmp(&a)
}

pub const fn container_rank(state: ContainerState) -> u8 {
    match state {
        ContainerState::Running => 0,
        ContainerState::Paused => 1,
        ContainerState::Created => 2,
        ContainerState::Exited => 3,
        ContainerState::Other => 4,
    }
}

pub fn pod_rank(status: &str) -> u8 {
    match status {
        "Running" => 0,
        "Degraded" => 1,
        "Paused" => 2,
        "Created" => 3,
        "Exited" | "Stopped" => 4,
        _ => 5,
    }
}

pub fn sort_containers(items: &mut [&Container], sort: Sort) {
    apply(
        items,
        sort,
        |c| lower(c.name()),
        |a, b, key| match key {
            SortKey::Status => {
                container_rank(a.container_state()).cmp(&container_rank(b.container_state()))
            }
            SortKey::Age => {
                newest_first(a.created_unix().unwrap_or(0), b.created_unix().unwrap_or(0))
            }
            SortKey::Name | SortKey::Size => lower(a.name()).cmp(&lower(b.name())),
        },
    );
}

fn image_name(i: &Image) -> String {
    let (repo, tag) = i.primary_tag();
    lower(&format!("{repo}:{tag}"))
}

pub fn sort_images(items: &mut [&Image], sort: Sort) {
    apply(items, sort, image_name, |a, b, key| match key {
        // "Status" on the images table is the In use column: images with containers first.
        SortKey::Status => (b.containers > 0).cmp(&(a.containers > 0)),
        SortKey::Age => newest_first(a.created, b.created),
        SortKey::Size => a.size.cmp(&b.size),
        SortKey::Name => image_name(a).cmp(&image_name(b)),
    });
}

pub fn sort_pods(items: &mut [&Pod], sort: Sort) {
    apply(
        items,
        sort,
        |p| lower(&p.name),
        |a, b, key| match key {
            SortKey::Status => pod_rank(&a.status).cmp(&pod_rank(&b.status)),
            SortKey::Age => newest_first(
                parse_rfc3339(&a.created).unwrap_or(0),
                parse_rfc3339(&b.created).unwrap_or(0),
            ),
            SortKey::Name | SortKey::Size => lower(&a.name).cmp(&lower(&b.name)),
        },
    );
}

/// `sizes` by volume name; volumes without one count as smaller than any other.
pub fn sort_volumes(items: &mut [&Volume], sizes: Option<&BTreeMap<String, u64>>, sort: Sort) {
    let size = |v: &Volume| sizes.and_then(|s| s.get(&v.name));
    apply(
        items,
        sort,
        |v| lower(&v.name),
        |a, b, key| match key {
            SortKey::Age => newest_first(
                parse_rfc3339(&a.created_at).unwrap_or(0),
                parse_rfc3339(&b.created_at).unwrap_or(0),
            ),
            SortKey::Size => size(a).cmp(&size(b)),
            _ => lower(&a.name).cmp(&lower(&b.name)),
        },
    );
}

pub fn sort_networks(items: &mut [&Network], sort: Sort) {
    apply(
        items,
        sort,
        |n| lower(&n.name),
        |a, b, key| match key {
            SortKey::Age => newest_first(
                parse_rfc3339(&a.created).unwrap_or(0),
                parse_rfc3339(&b.created).unwrap_or(0),
            ),
            _ => lower(&a.name).cmp(&lower(&b.name)),
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkAction {
    Start,
    Stop,
    /// Write to an archive file.
    Save,
    Remove,
}

impl BulkAction {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Save => "Save",
            Self::Remove => "Remove",
        }
    }

    pub const fn verb(self) -> &'static str {
        self.label()
    }
}

/// Which of the selected items an action applies to: starting skips what already runs, stopping
/// skips what is already stopped, saving and removal take everything.
///
/// `items` is `(id, running)` for every listed object, in display order.
pub fn bulk_targets(
    action: BulkAction,
    items: &[(String, bool)],
    selected: &BTreeSet<String>,
) -> Vec<String> {
    items
        .iter()
        .filter(|(id, running)| {
            selected.contains(id)
                && match action {
                    BulkAction::Start => !running,
                    BulkAction::Stop => *running,
                    BulkAction::Save | BulkAction::Remove => true,
                }
        })
        .map(|(id, _)| id.clone())
        .collect()
}

/// Per-list sort order and selection, kept across refreshes.
#[derive(Default)]
pub struct ListState {
    sorts: HashMap<List, Sort>,
    selected: HashMap<List, BTreeSet<String>>,
}

impl ListState {
    pub fn sort(&self, list: List) -> Sort {
        self.sorts
            .get(&list)
            .copied()
            .unwrap_or_else(|| list.default_sort())
    }

    pub fn toggle_sort(&mut self, list: List, key: SortKey) {
        let next = self.sort(list).toggled(key);
        self.sorts.insert(list, next);
    }

    pub fn selected(&self, list: List) -> BTreeSet<String> {
        self.selected.get(&list).cloned().unwrap_or_default()
    }

    pub fn is_selected(&self, list: List, id: &str) -> bool {
        self.selected.get(&list).is_some_and(|s| s.contains(id))
    }

    pub fn toggle(&mut self, list: List, id: &str) {
        let set = self.selected.entry(list).or_default();
        if !set.remove(id) {
            set.insert(id.to_owned());
        }
    }

    /// Header checkbox: selects every visible id, or clears them when all are already selected.
    pub fn toggle_all(&mut self, list: List, visible: &[String]) {
        let set = self.selected.entry(list).or_default();
        if !visible.is_empty() && visible.iter().all(|id| set.contains(id)) {
            for id in visible {
                set.remove(id);
            }
        } else {
            set.extend(visible.iter().cloned());
        }
    }

    pub fn clear(&mut self, list: List) {
        self.selected.remove(&list);
    }

    /// Selection is per visit: leaving a page forgets it (sort order stays).
    pub fn clear_selections(&mut self) {
        self.selected.clear();
    }

    /// Forgets selected ids that no longer exist (removed elsewhere, or by the bulk action).
    pub fn retain_existing(&mut self, list: List, existing: &[String]) {
        if let Some(set) = self.selected.get_mut(&list) {
            set.retain(|id| existing.contains(id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(name: &str, state: &str, created: &str) -> Container {
        Container {
            id: format!("id-{name}"),
            names: vec![name.into()],
            state: state.into(),
            created: created.into(),
            ..Default::default()
        }
    }

    fn names<'a>(items: &[&'a Container]) -> Vec<&'a str> {
        items.iter().map(|c| c.name()).collect()
    }

    #[test]
    fn containers_sort_by_status_then_name() {
        let cs = [
            container("zeta", "exited", "2026-01-01T00:00:00Z"),
            container("beta", "running", "2026-01-02T00:00:00Z"),
            container("Alpha", "running", "2026-01-03T00:00:00Z"),
            container("mid", "paused", "2026-01-04T00:00:00Z"),
            container("new", "created", "2026-01-05T00:00:00Z"),
        ];
        let mut v: Vec<&Container> = cs.iter().collect();
        sort_containers(&mut v, Sort::new(SortKey::Status));
        // Running first (tie broken A→Z ignoring case), then paused, created, exited.
        assert_eq!(names(&v), ["Alpha", "beta", "mid", "new", "zeta"]);

        sort_containers(
            &mut v,
            Sort {
                key: SortKey::Status,
                desc: true,
            },
        );
        // Descending flips the groups but ties stay A→Z.
        assert_eq!(names(&v), ["zeta", "new", "mid", "Alpha", "beta"]);
    }

    #[test]
    fn containers_sort_by_name_and_age() {
        let cs = [
            container("b", "running", "2026-01-02T00:00:00Z"),
            container("C", "running", "2026-01-03T00:00:00Z"),
            container("a", "running", "2026-01-01T00:00:00Z"),
        ];
        let mut v: Vec<&Container> = cs.iter().collect();
        sort_containers(&mut v, Sort::new(SortKey::Name));
        assert_eq!(names(&v), ["a", "b", "C"]);
        sort_containers(&mut v, Sort::new(SortKey::Name).toggled(SortKey::Name));
        assert_eq!(names(&v), ["C", "b", "a"]);
        // Ascending age is newest first.
        sort_containers(&mut v, Sort::new(SortKey::Age));
        assert_eq!(names(&v), ["C", "b", "a"]);
        sort_containers(&mut v, Sort::new(SortKey::Age).toggled(SortKey::Age));
        assert_eq!(names(&v), ["a", "b", "C"]);
    }

    #[test]
    fn images_sort_by_size_age_and_use() {
        let img = |tag: &str, size: i64, created: i64, containers: i64| Image {
            id: tag.into(),
            repo_tags: vec![tag.into()],
            size,
            created,
            containers,
            ..Default::default()
        };
        let all = [
            img("docker.io/library/nginx:1", 200, 10, 0),
            img("docker.io/library/alpine:3", 5, 30, 2),
            img("docker.io/library/redis:7", 120, 20, 0),
        ];
        let tags = |v: &[&Image]| v.iter().map(|i| i.repo_tags[0].clone()).collect::<Vec<_>>();
        let mut v: Vec<&Image> = all.iter().collect();

        // Size defaults to largest first.
        sort_images(&mut v, Sort::new(SortKey::Size));
        assert_eq!(
            tags(&v),
            [
                "docker.io/library/nginx:1",
                "docker.io/library/redis:7",
                "docker.io/library/alpine:3"
            ]
        );
        sort_images(&mut v, Sort::new(SortKey::Age));
        assert_eq!(v[0].created, 30);
        sort_images(&mut v, Sort::new(SortKey::Status));
        assert_eq!(v[0].containers, 2);
        sort_images(&mut v, Sort::new(SortKey::Name));
        assert_eq!(v[0].repo_tags[0], "docker.io/library/alpine:3");
    }

    #[test]
    fn pods_volumes_and_networks_sort() {
        let pod = |n: &str, status: &str, created: &str| Pod {
            name: n.into(),
            status: status.into(),
            created: created.into(),
            ..Default::default()
        };
        let pods = [
            pod("c", "Exited", "2026-01-01T00:00:00Z"),
            pod("a", "Degraded", "2026-01-02T00:00:00Z"),
            pod("b", "Running", "2026-01-03T00:00:00Z"),
        ];
        let mut p: Vec<&Pod> = pods.iter().collect();
        sort_pods(&mut p, Sort::new(SortKey::Status));
        assert_eq!(
            p.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["b", "a", "c"]
        );

        let vol = |n: &str, at: &str| Volume {
            name: n.into(),
            created_at: at.into(),
            ..Default::default()
        };
        let vols = [
            vol("old", "2025-01-01T00:00:00Z"),
            vol("new", "2026-01-01T00:00:00Z"),
        ];
        let mut v: Vec<&Volume> = vols.iter().collect();
        sort_volumes(&mut v, None, Sort::new(SortKey::Age));
        assert_eq!(v[0].name, "new");
        sort_volumes(&mut v, None, Sort::new(SortKey::Name));
        assert_eq!(v[0].name, "new");
        // Largest first, and one that could not be measured last.
        let sizes = BTreeMap::from([("old".to_owned(), 0)]);
        sort_volumes(&mut v, Some(&sizes), Sort::new(SortKey::Size));
        assert_eq!(v[0].name, "old");
        // Not measured yet: by name.
        sort_volumes(&mut v, None, Sort::new(SortKey::Size));
        assert_eq!(v[0].name, "new");

        let net = |n: &str, at: &str| Network {
            name: n.into(),
            created: at.into(),
            ..Default::default()
        };
        let nets = [
            net("podman", "2025-01-01T00:00:00Z"),
            net("app", "2026-01-01T00:00:00Z"),
        ];
        let mut n: Vec<&Network> = nets.iter().collect();
        sort_networks(&mut n, Sort::new(SortKey::Name));
        assert_eq!(n[0].name, "app");
        sort_networks(&mut n, Sort::new(SortKey::Age).toggled(SortKey::Age));
        assert_eq!(n[0].name, "podman");
    }

    #[test]
    fn missing_timestamps_sort_as_oldest() {
        let cs = [
            container("none", "running", ""),
            container("dated", "running", "2026-01-01T00:00:00Z"),
        ];
        let mut v: Vec<&Container> = cs.iter().collect();
        sort_containers(&mut v, Sort::new(SortKey::Age));
        assert_eq!(names(&v), ["dated", "none"]);
    }

    #[test]
    fn clicking_a_header_toggles_then_switches() {
        let s = Sort::new(SortKey::Name);
        assert!(!s.desc);
        let s = s.toggled(SortKey::Name);
        assert!(s.desc);
        let s = s.toggled(SortKey::Size);
        assert_eq!(s.key, SortKey::Size);
        assert!(s.desc, "size starts largest-first");
        assert!(!s.toggled(SortKey::Size).desc);
        assert_eq!(s.arrow(), "↓");
    }

    #[test]
    fn bulk_targets_respect_state() {
        let items: Vec<(String, bool)> = vec![
            ("a".into(), true),
            ("b".into(), false),
            ("c".into(), true),
            ("d".into(), false),
        ];
        let sel: BTreeSet<String> = ["a", "b", "d", "gone"].map(String::from).into();
        assert_eq!(bulk_targets(BulkAction::Start, &items, &sel), ["b", "d"]);
        assert_eq!(bulk_targets(BulkAction::Stop, &items, &sel), ["a"]);
        assert_eq!(
            bulk_targets(BulkAction::Remove, &items, &sel),
            ["a", "b", "d"]
        );
        assert!(bulk_targets(BulkAction::Remove, &items, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn selection_toggle_select_all_and_prune() {
        let mut st = ListState::default();
        let ids: Vec<String> = ["a", "b", "c"].map(String::from).into();

        st.toggle(List::Containers, "a");
        assert!(st.is_selected(List::Containers, "a"));
        assert!(!st.is_selected(List::Images, "a"), "lists are independent");
        st.toggle(List::Containers, "a");
        assert!(st.selected(List::Containers).is_empty());

        st.toggle(List::Containers, "a");
        st.toggle_all(List::Containers, &ids);
        assert_eq!(
            st.selected(List::Containers).len(),
            3,
            "partial → select all"
        );
        st.toggle_all(List::Containers, &ids);
        assert!(st.selected(List::Containers).is_empty(), "all → clear");

        st.toggle_all(List::Containers, &ids);
        st.retain_existing(List::Containers, &["b".to_owned()]);
        assert_eq!(
            st.selected(List::Containers)
                .into_iter()
                .collect::<Vec<_>>(),
            ["b"]
        );
        st.clear(List::Containers);
        assert!(st.selected(List::Containers).is_empty());
        // Selecting nothing visible never claims "all selected".
        st.toggle_all(List::Containers, &[]);
        assert!(st.selected(List::Containers).is_empty());
    }

    #[test]
    fn list_state_remembers_sort_per_list() {
        let mut st = ListState::default();
        assert_eq!(st.sort(List::Images), Sort::new(SortKey::Age));
        st.toggle_sort(List::Images, SortKey::Size);
        assert_eq!(st.sort(List::Images), Sort::new(SortKey::Size));
        assert_eq!(st.sort(List::Containers), Sort::new(SortKey::Status));
        st.toggle_sort(List::Containers, SortKey::Status);
        assert!(st.sort(List::Containers).desc);
    }

    #[test]
    fn nouns_agree_with_count() {
        assert_eq!(List::Containers.noun(1), "container");
        assert_eq!(List::Networks.noun(3), "networks");
    }
}
