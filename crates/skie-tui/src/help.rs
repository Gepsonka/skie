//! The key reference shown by `?`: what every key does on the current page.

use crate::page::Page;

/// One line of the reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// The key or keys.
    pub keys: &'static str,
    /// What they do.
    pub what: &'static str,
}

const fn entry(keys: &'static str, what: &'static str) -> Entry {
    Entry { keys, what }
}

/// Keys that work on every page.
pub const GLOBAL: &[Entry] = &[
    entry("Tab / Shift-Tab, h / l", "next / previous page"),
    entry("1 - 7", "jump to a page"),
    entry("?", "this help"),
    entry("U", "check for a newer skie-tui; again to install it"),
    entry(
        "q, Esc, Ctrl-C",
        "quit (Esc and q go back from a detail view or form)",
    ),
];

/// Keys every list page shares.
const LIST: &[Entry] = &[
    entry("j / k, arrows", "move the selection"),
    entry("g / G", "first / last row"),
    entry("/", "filter (Enter keeps it, Esc clears it)"),
    entry("R, F5", "refresh now"),
];

const CONTAINERS: &[Entry] = &[
    entry("Enter, o", "open logs"),
    entry("i", "inspect"),
    entry("s / x / r", "start / stop / restart"),
    entry("n", "run a new container"),
    entry("d, then y", "remove (forced)"),
];

const IMAGES: &[Entry] = &[
    entry("Enter, r", "run a container from the image"),
    entry("p", "pull an image (type its name)"),
    entry("d, then y", "remove (refused while containers use it)"),
    entry("L", "load the image into the local Kubernetes cluster"),
];

const PODS: &[Entry] = &[
    entry("Enter, i", "inspect"),
    entry("s / x", "start / stop"),
    entry("n", "create a pod"),
    entry("d, then y", "remove the pod and its containers"),
];

const VOLUMES: &[Entry] = &[
    entry("Enter, i", "inspect"),
    entry("n", "create a volume"),
    entry("d, then y", "remove (refused while in use)"),
    entry("P, then y", "delete ALL unused volumes and their data"),
];

const NETWORKS: &[Entry] = &[
    entry("Enter, i", "inspect"),
    entry("n", "create a network"),
    entry("d, then y", "remove (refused while in use)"),
    entry("P, then y", "remove all unused networks"),
];

const MACHINES: &[Entry] = &[
    entry("s / x", "start / stop the machine"),
    entry("n", "create a machine"),
    entry("d, then y", "delete the machine and its disk"),
    entry("R, F5", "list the machines again"),
];

const QUADLETS: &[Entry] = &[
    entry("s / x / r", "start / stop / restart the quadlet's unit"),
    entry("Enter, i", "show the quadlet file"),
    entry("u", "show the systemd unit Podman generates from it"),
    entry("t / o", "show its status / its journal"),
    entry("e", "edit it in $VISUAL / $EDITOR, then save"),
    entry("n", "create a quadlet from a starter template"),
    entry("d, then y", "stop the unit and delete the file"),
    entry("R, F5", "list the quadlets again"),
];

const KUBERNETES: &[Entry] = &[
    entry(
        "Enter",
        "connect to a context; open a namespace, pod logs or an object",
    ),
    entry(
        "[ / ]",
        "previous / next kind (pods, deployments, services, nodes, namespaces)",
    ),
    entry("a", "all namespaces on / off"),
    entry("i / y", "describe / YAML"),
    entry("d, then y", "delete (not nodes, `default` or `kube-*`)"),
    entry("+ / -", "scale a deployment by one"),
    entry("r", "rolling-restart a deployment"),
    entry("b, Backspace", "back to the contexts"),
    entry(
        "e / x / D",
        "contexts: enable or start / stop / delete Skie's own k3s cluster",
    ),
];

/// Keys in a detail (logs / inspect) view.
pub const DETAIL: &[Entry] = &[
    entry("j / k, PgUp / PgDn", "scroll"),
    entry("g / G", "top / bottom (G follows the log)"),
    entry("Tab, l, i", "switch between logs and inspect (containers)"),
    entry("f", "follow the log"),
    entry("q, Esc, Backspace", "back"),
];

/// Keys in a form.
pub const FORM: &[Entry] = &[
    entry("Tab / Shift-Tab, arrows", "next / previous field"),
    entry("Space", "flip a toggle"),
    entry("Ctrl-U", "clear a text field"),
    entry("Enter", "submit"),
    entry("Esc", "cancel"),
];

/// The page's own keys (not the ones every list shares).
#[must_use]
pub const fn page_keys(page: Page) -> &'static [Entry] {
    match page {
        Page::Containers => CONTAINERS,
        Page::Images => IMAGES,
        Page::Pods => PODS,
        Page::Volumes => VOLUMES,
        Page::Networks => NETWORKS,
        Page::Kubernetes => KUBERNETES,
        Page::Machines => MACHINES,
        Page::Quadlets => QUADLETS,
    }
}

/// Every section of the reference for `page`, in display order: heading and entries.
#[must_use]
pub fn sections(page: Page) -> Vec<(String, &'static [Entry])> {
    let mut out = Vec::new();
    if !page_keys(page).is_empty() {
        out.push((page.title().to_owned(), page_keys(page)));
    }
    out.push(("Lists".to_owned(), LIST));
    out.push(("Everywhere".to_owned(), GLOBAL));
    out.push(("Detail views".to_owned(), DETAIL));
    out.push(("Forms".to_owned(), FORM));
    out
}

#[cfg(test)]
mod tests {
    use super::{Entry, GLOBAL, page_keys, sections};
    use crate::page::Page;

    #[test]
    fn every_page_lists_its_own_section_first_when_it_has_keys() {
        for page in Page::ALL {
            let sections = sections(page);
            let first = sections.first().map(|(heading, _)| heading.as_str());
            if page_keys(page).is_empty() {
                assert_ne!(first, Some(page.title()), "{page:?} has nothing of its own");
            } else {
                assert_eq!(
                    first,
                    Some(page.title()),
                    "{page:?} leads with its own keys"
                );
            }
        }
    }

    #[test]
    fn nothing_is_blank_and_no_key_is_listed_twice_in_a_section() {
        for page in Page::ALL {
            for (heading, entries) in sections(page) {
                for (index, entry) in entries.iter().enumerate() {
                    assert!(
                        !entry.keys.is_empty() && !entry.what.is_empty(),
                        "{heading}: blank entry"
                    );
                    let duplicates = entries
                        .iter()
                        .skip(index.saturating_add(1))
                        .filter(|other| other.keys == entry.keys)
                        .count();
                    assert_eq!(duplicates, 0, "{heading}: {} listed twice", entry.keys);
                }
            }
        }
    }

    #[test]
    fn the_reference_mentions_the_keys_people_need_most() {
        let all = |page: Page| -> Vec<Entry> {
            sections(page)
                .into_iter()
                .flat_map(|(_, entries)| entries.iter().copied())
                .collect()
        };
        assert!(
            all(Page::Containers)
                .iter()
                .any(|item| item.keys.contains('n')),
            "new container"
        );
        assert!(
            all(Page::Pods)
                .iter()
                .any(|item| item.keys.contains("s / x")),
            "pod start/stop"
        );
        assert!(
            all(Page::Volumes)
                .iter()
                .any(|item| item.keys.starts_with('P')),
            "prune"
        );
        assert!(GLOBAL.iter().any(|item| item.keys == "?"), "help itself");
    }
}
