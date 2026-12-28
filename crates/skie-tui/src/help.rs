//! What every key does, page by page. The key reference (`?`), the action menu (`m`), the
//! command palette (`:`) and the hint line at the bottom are all made from these tables.

use ratatui::crossterm::event::KeyCode;

use crate::page::Page;

/// One line of the reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// The key or keys, as written.
    pub keys: &'static str,
    /// What they do.
    pub what: &'static str,
    /// The key to press for it, for things that can be chosen from a menu.
    pub press: Option<KeyCode>,
    /// One word for the hint line; empty to leave it out there.
    pub short: &'static str,
}

/// Something to know, but not to choose from a menu.
const fn note(keys: &'static str, what: &'static str) -> Entry {
    Entry {
        keys,
        what,
        press: None,
        short: "",
    }
}

/// Something a letter does.
const fn act(letter: char, keys: &'static str, short: &'static str, what: &'static str) -> Entry {
    press(KeyCode::Char(letter), keys, short, what)
}

const fn press(key: KeyCode, keys: &'static str, short: &'static str, what: &'static str) -> Entry {
    Entry {
        keys,
        what,
        press: Some(key),
        short,
    }
}

const fn enter(short: &'static str, what: &'static str) -> Entry {
    press(KeyCode::Enter, "Enter", short, what)
}

/// Keys that work on every page.
pub const GLOBAL: &[Entry] = &[
    note("m", "menu of everything the page can do"),
    note(
        ":, Ctrl-K",
        "go to a page, a container, an image … or do something by name",
    ),
    note("Tab / Shift-Tab, h / l", "next / previous page"),
    note("0 - 9", "jump to one of the first ten pages"),
    note("?", "this help"),
    note("U", "check for a newer skie-tui; again to install it"),
    note(
        "q, Ctrl-C",
        "quit (Esc and q go back from a detail view, menu or form)",
    ),
];

/// Keys every list page shares.
const LIST: &[Entry] = &[
    note("j / k, arrows", "move the selection"),
    note("PgDn / PgUp", "move ten rows"),
    note("g / G", "first / last row"),
    note("/", "filter (Enter keeps it, Esc clears it)"),
    note("S / O", "sort by the next column / the other way around"),
    note(
        "Space, Ctrl-A",
        "mark a row / all of them: actions then apply to each",
    ),
    note("R, F5", "refresh now"),
];

const DASHBOARD: &[Entry] = &[
    act('P', "P", "clean up", "remove what is not in use"),
    act('n', "n", "run", "run a new container"),
    act('x', "x", "", "run something an extension offers"),
    act('R', "R", "refresh", "read everything again"),
];

const CONTAINERS: &[Entry] = &[
    enter("logs", "follow the logs (also o)"),
    act(
        'v',
        "v",
        "summary",
        "summary: usage, ports, networks, health",
    ),
    act('s', "s", "start", "start"),
    act('x', "x", "stop", "stop"),
    act('r', "r", "restart", "restart"),
    act('t', "t", "shell", "open a shell in it"),
    act('T', "T", "", "attach to its main process"),
    act('b', "b", "browser", "open a published port in the browser"),
    act('n', "n", "new", "run a new container"),
    act('d', "d", "remove", "remove, running or not"),
    act('u', "u", "", "show its processes"),
    act('i', "i", "", "inspect"),
    act('y', "y", "", "show it as Kubernetes YAML"),
    act('z', "z", "", "pause / resume"),
    act('K', "K", "", "kill"),
    act('H', "H", "", "run its health check now"),
    act('e', "e", "", "rename"),
    act('N', "N", "", "connect it to a network"),
    act('D', "D", "", "disconnect it from a network"),
    act('c', "c", "", "save it as an image"),
    act(
        'f',
        "f",
        "",
        "copy a file or folder from it to this computer",
    ),
    act('F', "F", "", "copy a file or folder into it"),
    act(
        'L',
        "L",
        "",
        "change its memory and CPU limits and restart policy",
    ),
    act('E', "E", "", "export its files to an archive"),
    act('a', "a", "", "move it (or the marked ones) into a new pod"),
    act('P', "P", "", "remove all stopped containers"),
];

const PODS: &[Entry] = &[
    enter("summary", "summary: its containers (also v)"),
    act('s', "s", "start", "start"),
    act('x', "x", "stop", "stop"),
    act('r', "r", "restart", "restart"),
    act('n', "n", "new", "create a pod"),
    act('Y', "Y", "play YAML", "create pods from Kubernetes YAML"),
    act('D', "D", "deploy", "create it in a Kubernetes cluster"),
    act('d', "d", "remove", "remove the pod and its containers"),
    act('y', "y", "", "show it as Kubernetes YAML"),
    act('i', "i", "", "inspect"),
    act('P', "P", "", "remove all stopped pods"),
];

const IMAGES: &[Entry] = &[
    enter("summary", "summary: names, platforms, who uses it (also v)"),
    act('r', "r", "run", "run a container from it"),
    act('p', "p", "pull", "pull an image by its name"),
    act('f', "f", "search", "look for images in a registry"),
    act(
        'T',
        "T",
        "",
        "choose the tag to pull from the ones there are",
    ),
    act('b', "b", "build", "build an image"),
    act('u', "u", "push", "push it to a registry"),
    act('t', "t", "tag", "give it another name"),
    act(
        'd',
        "d",
        "remove",
        "remove (refused while containers use it)",
    ),
    act('y', "y", "", "show how it was built"),
    act('i', "i", "", "inspect"),
    act('w', "w", "", "save it (or the marked ones) to an archive"),
    act('o', "o", "", "load images from an archive"),
    act('I', "I", "", "make an image of an archive of files"),
    act('L', "L", "", "load it into Skie's local Kubernetes cluster"),
    act('P', "P", "", "remove images nothing uses"),
];

const VOLUMES: &[Entry] = &[
    enter("summary", "summary: where it is, who uses it (also v)"),
    act('n', "n", "new", "create a volume"),
    act('d', "d", "remove", "remove (refused while in use)"),
    act(
        'P',
        "P",
        "clean up",
        "delete ALL unused volumes and their data",
    ),
    act('E', "E", "", "export its files to an archive"),
    act('I', "I", "", "unpack an archive into it"),
    act('i', "i", "", "inspect"),
];

const NETWORKS: &[Entry] = &[
    enter("summary", "summary: subnets, who is in it (also v)"),
    act('n', "n", "new", "create a network"),
    act('e', "e", "DNS", "change its DNS servers"),
    act('d', "d", "remove", "remove (refused while in use)"),
    act('P', "P", "clean up", "remove all unused networks"),
    act('i', "i", "", "inspect"),
];

const MACHINES: &[Entry] = &[
    act('s', "s", "start", "start"),
    act('x', "x", "stop", "stop"),
    act('r', "r", "restart", "restart; its containers stop"),
    act('n', "n", "new", "create a machine"),
    act('e', "e", "resources", "change its CPUs, memory and disk"),
    act('u', "u", "default", "make it the default machine"),
    act('d', "d", "remove", "delete the machine and its disk"),
];

const QUADLETS: &[Entry] = &[
    enter("file", "show the quadlet file (also i)"),
    act('s', "s", "start", "start its unit"),
    act('x', "x", "stop", "stop its unit"),
    act('r', "r", "restart", "restart its unit"),
    act('o', "o", "logs", "show its journal"),
    act('e', "e", "edit", "edit it in $VISUAL / $EDITOR, then save"),
    act('n', "n", "new", "create a quadlet from a starter template"),
    act('d', "d", "remove", "stop the unit and delete the file"),
    act(
        'u',
        "u",
        "",
        "show the systemd unit Podman generates from it",
    ),
    act('t', "t", "", "show its status"),
];

const COMPOSE: &[Entry] = &[
    enter("containers", "open one of its containers"),
    act('s', "s", "start", "start its containers"),
    act('x', "x", "stop", "stop its containers"),
    act('r', "r", "restart", "restart its containers"),
    act('u', "u", "up", "bring it up again from its files"),
    act('D', "D", "down", "take it down: containers and networks"),
    act('d', "d", "remove", "remove its containers, keep the rest"),
];

const SECRETS: &[Entry] = &[
    act('n', "n", "new", "create a secret"),
    act('e', "e", "new value", "give it a new value"),
    act('d', "d", "remove", "remove"),
];

const CONNECTIONS: &[Entry] = &[
    enter(
        "use",
        "use this SSH engine; asks for a password if it needs one",
    ),
    act('L', "L", "local", "return to local Podman discovery"),
    act('n', "n", "new", "save an SSH engine"),
    act('e', "e", "edit", "edit the selected engine"),
    act('d', "d", "remove", "remove the saved engine"),
    act('D', "D", "default", "use this engine at startup"),
    note("read-only", "an engine refuses changes until e allows them"),
];

const REGISTRIES: &[Entry] = &[
    act('n', "n", "log in", "save a login"),
    act('e', "e", "change", "save another login for it"),
    act('d', "d", "log out", "forget the login"),
    act('s', "s", "", "log in to a registry an extension suggests"),
];

const TOOLS: &[Entry] = &[
    act('i', "i", "install", "install it, or its newest version"),
    act('u', "u", "check", "look for newer versions"),
    act('d', "d", "remove", "remove Skie's own copy"),
    act(
        'c',
        "c",
        "",
        "copy the line that lets your terminal find Skie's copies",
    ),
];

const EXTENSIONS: &[Entry] = &[
    enter(
        "details",
        "what it offers, its settings and what it printed",
    ),
    act(
        'x',
        "x",
        "run",
        "run one of its commands, start or stop what it provides, sign in or out",
    ),
    act('e', "e", "settings", "change its settings"),
    act('s', "s", "on / off", "enable or disable"),
    act('n', "n", "install", "install one from a folder"),
    act('p', "p", "from image", "install one from an image"),
    act('d', "d", "uninstall", "uninstall"),
    act(
        'R',
        "R",
        "reload",
        "stop them all and start what is installed",
    ),
];

const DOCKER: &[Entry] = &[
    act('c', "c", "copy", "copy one of the commands"),
    act('R', "R", "check", "check again"),
];

const TROUBLESHOOTING: &[Entry] = &[
    act('s', "s", "start", "start the default machine"),
    act('r', "r", "restart", "restart the default machine"),
    act('c', "c", "copy", "copy the report"),
    act('w', "w", "save", "save the report to a file"),
    act('R', "R", "check", "check again"),
];

const TASKS: &[Entry] = &[
    enter("output", "show its output"),
    act('d', "d", "clear", "forget the finished ones"),
];

const SETTINGS: &[Entry] = &[
    enter("change", "change the settings"),
    act('R', "R", "read", "read them from the file again"),
];

const KUBERNETES: &[Entry] = &[
    enter(
        "open",
        "connect to a context; open a namespace, logs or an object",
    ),
    act(']', "]", "", "next kind (pods, deployments, services …)"),
    act('[', "[", "kind", "previous kind"),
    act('N', "N", "namespace", "choose the namespace"),
    act('A', "A", "apply", "apply Kubernetes YAML"),
    act(
        'o',
        "o",
        "",
        "choose a pod's logs: one container, or before a restart",
    ),
    act('t', "t", "shell", "open a shell in a pod"),
    act('f', "f", "forward", "forward a port to this computer"),
    act('F', "F", "", "open or stop a forwarded port"),
    act(
        'R',
        "R",
        "refresh",
        "read it again: nothing asks the cluster by itself",
    ),
    act('i', "i", "", "describe"),
    act('y', "y", "yaml", "show its YAML"),
    act('v', "v", "", "show a secret with its values"),
    act(
        'e',
        "e",
        "edit",
        "edit it as YAML in your editor and save it",
    ),
    act('a', "a", "", "all namespaces on / off"),
    act('n', "n", "", "create a namespace"),
    act('+', "+", "", "one more replica of a deployment"),
    act('-', "-", "", "one replica less"),
    act('r', "r", "", "restart a deployment, one pod at a time"),
    act(
        'd',
        "d",
        "delete",
        "delete (not nodes, `default` or `kube-*`)",
    ),
    act('b', "b", "contexts", "back to the contexts"),
];

/// The Kubernetes page before a context is chosen.
const CONTEXTS: &[Entry] = &[
    enter("connect", "connect to the context"),
    act('u', "u", "current", "make it every tool's current context"),
    act('r', "r", "change", "change its name or default namespace"),
    act('c', "c", "", "copy it, with another name or namespace"),
    act('d', "d", "", "delete it from the kubeconfig"),
    act('F', "F", "", "open or stop a forwarded port"),
    act(
        'e',
        "e",
        "enable k3s",
        "enable or start Skie's own k3s cluster",
    ),
    act('x', "x", "stop k3s", "stop Skie's own cluster"),
    act('D', "D", "delete k3s", "delete Skie's own cluster"),
    act('R', "R", "", "read the kubeconfig again"),
];

/// Keys in a detail view.
pub const DETAIL: &[Entry] = &[
    note("j / k, PgUp / PgDn", "scroll"),
    note("g / G", "top / bottom (G follows the log)"),
    press(
        KeyCode::Tab,
        "Tab, arrows",
        "next tab",
        "next / previous tab",
    ),
    note(
        "v l u h x y i",
        "summary, logs, processes, history, checks, Kube, inspect",
    ),
    act('f', "f", "", "follow the log"),
    act(
        '/',
        "/",
        "find",
        "find text; n / N for the next / previous match",
    ),
    act('c', "c", "copy", "copy the text"),
    act('w', "w", "save", "save the text to a file"),
    act('S', "S", "", "Kube tab: with / without a Service"),
    note("q, Esc, Backspace", "back"),
];

/// Keys in a form.
pub const FORM: &[Entry] = &[
    note("Tab / Shift-Tab, up / down", "next / previous field"),
    note("Space, left / right", "flip a toggle, change a choice"),
    note("left / right, Home / End", "move in a text"),
    note("right at the end", "complete the name of a file"),
    note("Ctrl-U, Ctrl-W", "clear the text / delete a word"),
    note("Enter", "submit"),
    note("Esc", "cancel"),
];

/// The page's own keys (not the ones every list shares).
#[must_use]
pub const fn page_keys(page: Page) -> &'static [Entry] {
    match page {
        Page::Dashboard => DASHBOARD,
        Page::Containers => CONTAINERS,
        Page::Images => IMAGES,
        Page::Pods => PODS,
        Page::Volumes => VOLUMES,
        Page::Networks => NETWORKS,
        Page::Kubernetes => KUBERNETES,
        Page::Machines => MACHINES,
        Page::Quadlets => QUADLETS,
        Page::Compose => COMPOSE,
        Page::Secrets => SECRETS,
        Page::Registries => REGISTRIES,
        Page::Connections => CONNECTIONS,
        Page::Docker => DOCKER,
        Page::Tools => TOOLS,
        Page::Troubleshooting => TROUBLESHOOTING,
        Page::Tasks => TASKS,
        Page::Extensions => EXTENSIONS,
        Page::Settings => SETTINGS,
    }
}

/// The keys of the page as it is now: Kubernetes has others before a context is chosen.
#[must_use]
pub const fn keys_now(page: Page, connected: bool) -> &'static [Entry] {
    match page {
        Page::Kubernetes if !connected => CONTEXTS,
        other => page_keys(other),
    }
}

/// Whether the page is a list, with the keys all lists share.
#[must_use]
pub const fn is_list(page: Page) -> bool {
    !matches!(
        page,
        Page::Dashboard | Page::Docker | Page::Troubleshooting | Page::Settings
    )
}

/// Every section of the reference for `page`, in display order: heading and entries.
#[must_use]
pub fn sections(page: Page) -> Vec<(String, &'static [Entry])> {
    let mut out = vec![(page.title().to_owned(), page_keys(page))];
    if page == Page::Kubernetes {
        out.push(("Kubernetes contexts".to_owned(), CONTEXTS));
    }
    if is_list(page) {
        out.push(("Lists".to_owned(), LIST));
    }
    out.push(("Everywhere".to_owned(), GLOBAL));
    out.push(("Detail views".to_owned(), DETAIL));
    out.push(("Forms".to_owned(), FORM));
    out
}

/// Between the keys of a hint and what they do: a space that does not also occur in the keys.
pub const NAMES: char = '\u{a0}';

/// The hint line: as many of the `entries` as fit in `width`, always ending in `tail`.
#[must_use]
pub fn hints(entries: &[Entry], tail: &str, width: usize) -> String {
    let mut line = String::from(" ");
    let room = width.saturating_sub(tail.chars().count().saturating_add(1));
    for entry in entries.iter().filter(|entry| !entry.short.is_empty()) {
        let hint = format!("{}{NAMES}{}  ", entry.keys, entry.short);
        if line.chars().count().saturating_add(hint.chars().count()) > room {
            break;
        }
        line.push_str(&hint);
    }
    line.push_str(tail);
    line
}

#[cfg(test)]
mod tests {
    use super::{CONTEXTS, DETAIL, Entry, GLOBAL, NAMES, hints, page_keys, sections};
    use crate::page::Page;

    #[test]
    fn every_page_leads_with_its_own_keys() {
        for page in Page::ALL {
            let sections = sections(page);
            let first = sections.first().map(|(heading, _)| heading.as_str());
            assert_eq!(first, Some(page.title()));
            assert!(!page_keys(page).is_empty(), "{page:?} has keys");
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
                    let twice = |other: &&Entry| {
                        other.keys == entry.keys
                            || (entry.press.is_some() && other.press == entry.press)
                    };
                    let duplicates = entries.iter().skip(index.saturating_add(1)).filter(twice);
                    assert_eq!(duplicates.count(), 0, "{heading}: {} twice", entry.keys);
                }
            }
        }
    }

    #[test]
    fn no_page_key_hides_one_that_works_everywhere() {
        for entry in Page::ALL
            .into_iter()
            .flat_map(|page| page_keys(page).iter())
            .chain(CONTEXTS)
        {
            for taken in [
                "m", ":", "?", "U", "h", "l", "q", "j", "k", "g", "G", "/", "S", "O",
            ] {
                assert_ne!(entry.keys, taken, "{}", entry.what);
            }
        }
        assert!(GLOBAL.iter().any(|entry| entry.keys == "?"), "help itself");
        assert!(DETAIL.iter().any(|entry| entry.keys == "c"), "copying");
    }

    #[test]
    fn the_hint_line_fits_the_width_and_keeps_its_end() {
        let tail = "m actions  ? keys ";
        let wide = hints(page_keys(Page::Containers), tail, 200).replace(NAMES, " ");
        assert!(wide.contains("Enter logs  v summary  s start"), "{wide}");
        for width in [20, 40, 80] {
            let line = hints(page_keys(Page::Containers), tail, width);
            assert!(line.chars().count() <= width, "{line}");
            assert!(line.ends_with(tail), "{line}");
        }
    }
}
