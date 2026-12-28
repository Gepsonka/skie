//! The detail view of a resource: its logs, summary, `inspect` output and more, each a
//! scrollable, searchable tab.
//!
//! Like the list state in [`crate::containers`], everything here is pure: engine messages and
//! key presses go in, state comes out.

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::engine::Resource;

/// Log lines kept in memory; older ones are dropped.
pub const MAX_LOG_LINES: usize = 5_000;
/// Height assumed until the first render reports the real one.
const DEFAULT_VIEWPORT: usize = 20;
/// Lines moved by the mouse-less "big" scroll keys when the viewport height is unknown.
const MIN_PAGE: usize = 1;

/// One of the views of a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tab {
    /// What it is and how it is doing.
    Summary,
    /// Streamed container output.
    Logs,
    /// What runs in a container.
    Processes,
    /// How an image was built.
    History,
    /// What extensions think of an image.
    Checks,
    /// It as Kubernetes YAML.
    Kube,
    /// The `inspect` JSON.
    Inspect,
}

impl Tab {
    /// The tabs of a resource, in display order.
    #[must_use]
    pub const fn of(resource: Resource) -> &'static [Self] {
        match resource {
            Resource::Container => &[
                Self::Summary,
                Self::Logs,
                Self::Processes,
                Self::Kube,
                Self::Inspect,
            ],
            Resource::Pod => &[Self::Summary, Self::Kube, Self::Inspect],
            Resource::Image => &[Self::Summary, Self::History, Self::Inspect],
            Resource::Volume | Resource::Network => &[Self::Summary, Self::Inspect],
            Resource::Kube => &[Self::Inspect],
            Resource::Task => &[Self::Logs],
        }
    }

    /// The label shown in the title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Summary => "Summary",
            Self::Logs => "Logs",
            Self::Processes => "Processes",
            Self::History => "History",
            Self::Checks => "Checks",
            Self::Kube => "Kube",
            Self::Inspect => "Inspect",
        }
    }
}

/// Where the text of a tab stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inspect {
    /// Requested, not answered yet.
    Loading,
    /// The text, one entry per line.
    Ready(Vec<String>),
    /// The fetch failed.
    Failed(String),
}

/// Where the log stream stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogState {
    /// Open; more output may arrive.
    Streaming,
    /// Closed, with the failure if it did not end normally.
    Ended(Option<String>),
}

/// What a key press in the detail view means for the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailKey {
    /// Leave the detail view.
    Close,
    /// Consumed.
    Handled,
    /// Another tab is showing, or the same one with other contents: read what it needs.
    Changed,
    /// Put the tab's text on the clipboard.
    Copy,
    /// Save the tab's text to a file.
    Save,
}

/// The state of one open detail view.
#[derive(Debug)]
pub struct Detail {
    resource: Resource,
    /// What the inspect tab is called.
    inspect_label: &'static str,
    id: String,
    name: String,
    tab: Tab,
    session: u64,
    /// Whether an extension checks images.
    checks: bool,
    logs: VecDeque<String>,
    /// Output received after the last newline.
    partial: String,
    log_state: LogState,
    /// Lines hidden below the window; `0` follows the end of the log.
    from_bottom: usize,
    /// The text of every other tab, and its first visible line.
    texts: BTreeMap<Tab, (Inspect, usize)>,
    /// Whether the Kubernetes YAML gets a Service.
    service: bool,
    /// Text being searched for; typed while `searching`.
    needle: String,
    searching: bool,
    /// The line of the last match.
    found: Option<usize>,
    /// Text rows the last render had for content, so scroll limits match what is on screen.
    viewport: Cell<usize>,
}

impl Detail {
    /// A detail view for the `resource` called `id`, on `tab` if it has that one. Log output
    /// belongs to it when it carries `session`.
    #[must_use]
    pub fn new(resource: Resource, id: String, name: String, tab: Tab, session: u64) -> Self {
        let tabs = Tab::of(resource);
        let tab = if tabs.contains(&tab) {
            tab
        } else {
            tabs.first().copied().unwrap_or(Tab::Inspect)
        };
        Self {
            resource,
            inspect_label: "Inspect",
            id,
            name,
            tab,
            session,
            checks: false,
            logs: VecDeque::new(),
            partial: String::new(),
            log_state: LogState::Streaming,
            from_bottom: 0,
            texts: BTreeMap::new(),
            service: false,
            needle: String::new(),
            searching: false,
            found: None,
            viewport: Cell::new(DEFAULT_VIEWPORT),
        }
    }

    /// The same view with its single text tab called `label` (for example `YAML`).
    #[must_use]
    pub const fn with_label(mut self, label: &'static str) -> Self {
        self.inspect_label = label;
        self
    }

    /// The same view, with a tab for what extensions think of an image.
    #[must_use]
    pub const fn with_checks(mut self) -> Self {
        self.checks = true;
        self
    }

    /// The tabs of this view, in display order.
    #[must_use]
    pub const fn tabs(&self) -> &'static [Tab] {
        match self.resource {
            Resource::Image if self.checks => {
                &[Tab::Summary, Tab::History, Tab::Checks, Tab::Inspect]
            }
            resource => Tab::of(resource),
        }
    }

    /// What a tab of this view is called.
    #[must_use]
    pub const fn tab_title(&self, tab: Tab) -> &'static str {
        match tab {
            Tab::Inspect => self.inspect_label,
            other => other.title(),
        }
    }

    /// What kind of resource this view is about.
    pub const fn resource(&self) -> Resource {
        self.resource
    }

    /// Whether one of the tabs is a log.
    pub fn has_logs(&self) -> bool {
        Tab::of(self.resource).contains(&Tab::Logs)
    }

    /// The resource's full id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The resource's display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The tab showing.
    pub const fn tab(&self) -> Tab {
        self.tab
    }

    /// The log stream this view listens to.
    pub const fn session(&self) -> u64 {
        self.session
    }

    /// Whether the Kubernetes YAML gets a Service.
    pub const fn service(&self) -> bool {
        self.service
    }

    /// Where the log stream stands.
    pub const fn log_state(&self) -> &LogState {
        &self.log_state
    }

    /// What is searched for, and whether it is still being typed.
    #[must_use]
    pub fn search(&self) -> (&str, bool) {
        (&self.needle, self.searching)
    }

    /// Where the text of the tab showing stands.
    #[must_use]
    pub fn text(&self) -> &Inspect {
        self.texts
            .get(&self.tab)
            .map_or(&Inspect::Loading, |(text, _)| text)
    }

    /// Whether the log view is pinned to the newest output.
    pub const fn following(&self) -> bool {
        self.from_bottom == 0
    }

    /// Record how many content rows the screen has. Called by the renderer.
    pub fn note_viewport(&self, rows: usize) {
        self.viewport.set(rows);
    }

    fn rows(&self) -> usize {
        self.viewport.get().max(MIN_PAGE)
    }

    /// Number of lines in the log view.
    pub fn log_len(&self) -> usize {
        self.logs.len()
    }

    /// The lines of the tab showing.
    fn lines(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        if self.tab == Tab::Logs {
            return Box::new(self.logs.iter().map(String::as_str));
        }
        match self.text() {
            Inspect::Ready(lines) => Box::new(lines.iter().map(String::as_str)),
            Inspect::Loading | Inspect::Failed(_) => Box::new(std::iter::empty()),
        }
    }

    fn len(&self) -> usize {
        if self.tab == Tab::Logs {
            return self.logs.len();
        }
        match self.text() {
            Inspect::Ready(lines) => lines.len(),
            Inspect::Loading | Inspect::Failed(_) => 0,
        }
    }

    /// The first line in the window.
    fn top(&self) -> usize {
        if self.tab == Tab::Logs {
            self.logs
                .len()
                .saturating_sub(self.from_bottom)
                .saturating_sub(self.rows())
        } else {
            self.texts.get(&self.tab).map_or(0, |(_, top)| *top)
        }
    }

    /// Everything in the tab showing, to copy or save.
    #[must_use]
    pub fn whole_text(&self) -> String {
        let mut out = String::new();
        for line in self.lines() {
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    /// What to call a file with the text of the tab showing.
    #[must_use]
    pub fn file_name(&self) -> String {
        let name: String = self
            .name
            .chars()
            .map(|letter| {
                if letter.is_alphanumeric() || matches!(letter, '-' | '_' | '.') {
                    letter
                } else {
                    '-'
                }
            })
            .collect();
        match self.tab {
            Tab::Kube => format!("{name}.yaml"),
            Tab::Logs => format!("{name}.log"),
            Tab::Inspect if self.resource != Resource::Kube => format!("{name}.json"),
            Tab::Inspect if self.inspect_label == "YAML" => format!("{name}.yaml"),
            Tab::Summary | Tab::Processes | Tab::History | Tab::Checks | Tab::Inspect => {
                format!("{name}.txt")
            }
        }
    }

    /// The log lines shown in a window of `rows` lines.
    pub fn visible_logs(&self, rows: usize) -> Vec<&str> {
        let end = self.logs.len().saturating_sub(self.from_bottom);
        let start = end.saturating_sub(rows);
        self.logs
            .iter()
            .skip(start)
            .take(end.saturating_sub(start))
            .map(String::as_str)
            .collect()
    }

    /// The lines of the text tab showing that are in a window of `rows` lines.
    pub fn visible_text(&self, rows: usize) -> Vec<&str> {
        self.lines().skip(self.top()).take(rows).collect()
    }

    /// The line above the ones showing, unless they start at the top.
    #[must_use]
    pub fn line_above(&self) -> Option<&str> {
        self.lines().nth(self.top().checked_sub(1)?)
    }

    /// Append streamed output, splitting it into lines.
    pub fn push_logs(&mut self, text: &str) {
        self.partial.push_str(text);
        let mut added = 0_usize;
        while let Some((line, rest)) = self.partial.split_once('\n') {
            let line = sanitize(line);
            let rest = rest.to_owned();
            self.logs.push_back(line);
            self.partial = rest;
            added = added.saturating_add(1);
        }
        while self.logs.len() > MAX_LOG_LINES {
            self.logs.pop_front();
            if self.tab == Tab::Logs {
                self.found = self.found.and_then(|line| line.checked_sub(1));
            }
        }
        // Keep the lines the reader scrolled to in place instead of letting them slide away.
        if self.from_bottom > 0 {
            self.from_bottom = self.from_bottom.saturating_add(added);
            self.clamp_logs();
        }
    }

    /// The stream is over: show what was left unterminated and remember why.
    pub fn end_logs(&mut self, error: Option<String>) {
        if !self.partial.is_empty() {
            let rest = std::mem::take(&mut self.partial);
            self.push_logs(&format!("{rest}\n"));
        }
        // The reason can be long: as the last lines it can be scrolled, searched and copied.
        if let Some(error) = &error {
            self.push_logs(&format!("{}\n", error.trim_end()));
        }
        self.log_state = LogState::Ended(error);
    }

    /// Store the text of a tab. What is being read stays where it is when the text is renewed.
    pub fn set_text(&mut self, tab: Tab, result: Result<String, String>) {
        let text = match result {
            Ok(text) => Inspect::Ready(text.lines().map(sanitize).collect()),
            Err(error) => Inspect::Failed(error),
        };
        let len = match &text {
            Inspect::Ready(lines) => lines.len(),
            Inspect::Loading | Inspect::Failed(_) => 0,
        };
        let last = self.max_scroll(len);
        let top = self.texts.get(&tab).map_or(0, |(_, top)| *top).min(last);
        self.texts.insert(tab, (text, top));
    }

    /// The most lines that can scroll out of a window of the current height.
    fn max_scroll(&self, len: usize) -> usize {
        len.saturating_sub(self.rows())
    }

    fn clamp_logs(&mut self) {
        self.from_bottom = self.from_bottom.min(self.max_scroll(self.logs.len()));
    }

    /// Make `top` the first visible line, or as close to it as the text allows.
    fn scroll_to(&mut self, top: usize) {
        let last = self.max_scroll(self.len());
        let top = top.min(last);
        if self.tab == Tab::Logs {
            self.from_bottom = last.saturating_sub(top);
        } else if let Some((_, first)) = self.texts.get_mut(&self.tab) {
            *first = top;
        }
    }

    /// Move the window `amount` lines towards the start (`up`) or end of the text.
    fn scroll(&mut self, up: bool, amount: usize) {
        let top = self.top();
        self.scroll_to(if up {
            top.saturating_sub(amount)
        } else {
            top.saturating_add(amount)
        });
    }

    /// Go to the next line (or previous one) that contains the needle, wrapping around.
    fn find(&mut self, forward: bool) {
        let needle = self.needle.to_lowercase();
        if needle.is_empty() {
            return;
        }
        let hits: Vec<usize> = self
            .lines()
            .enumerate()
            .filter(|(_, line)| line.to_lowercase().contains(&needle))
            .map(|(index, _)| index)
            .collect();
        let from = self.found;
        let top = self.top();
        let hit = if forward {
            hits.iter()
                .find(|hit| from.map_or(**hit >= top, |last| **hit > last))
                .or_else(|| hits.first())
        } else {
            hits.iter()
                .rev()
                .find(|hit| from.map_or(**hit < top, |last| **hit < last))
                .or_else(|| hits.last())
        };
        self.found = hit.copied();
        if let Some(hit) = self.found {
            // Leave a few lines above it for context.
            self.scroll_to(hit.saturating_sub(self.rows().checked_div(3).unwrap_or(0)));
        }
    }

    /// Whether there is something to search for that the tab does not contain.
    #[must_use]
    pub const fn nothing_found(&self) -> bool {
        !self.needle.is_empty() && self.found.is_none()
    }

    /// Insert pasted text into the search.
    pub fn paste(&mut self, text: &str) {
        if self.searching {
            self.needle
                .extend(text.chars().filter(|letter| !letter.is_control()));
        }
    }

    fn show(&mut self, tab: Tab) -> DetailKey {
        if tab == self.tab || !self.tabs().contains(&tab) {
            return DetailKey::Handled;
        }
        self.tab = tab;
        self.found = None;
        DetailKey::Changed
    }

    fn show_neighbour(&mut self, forward: bool) -> DetailKey {
        let tabs = self.tabs();
        let at = tabs.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        let next = if forward {
            tabs.get(at.saturating_add(1)).or_else(|| tabs.first())
        } else {
            at.checked_sub(1)
                .and_then(|before| tabs.get(before))
                .or_else(|| tabs.last())
        };
        next.map_or(DetailKey::Handled, |tab| self.show(*tab))
    }

    fn searching_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.searching = false;
                self.found = None;
                self.find(true);
            }
            KeyCode::Esc => {
                self.searching = false;
                self.needle.clear();
                self.found = None;
            }
            KeyCode::Backspace => {
                self.needle.pop();
            }
            KeyCode::Char(typed) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.needle.push(typed);
            }
            _ => {}
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> DetailKey {
        if self.searching {
            self.searching_key(key);
            return DetailKey::Handled;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return DetailKey::Handled;
        }
        let page = self.rows().saturating_sub(1).max(MIN_PAGE);
        match key.code {
            KeyCode::Esc if !self.needle.is_empty() => {
                self.needle.clear();
                self.found = None;
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace => return DetailKey::Close,
            KeyCode::Tab | KeyCode::Right => return self.show_neighbour(true),
            KeyCode::BackTab | KeyCode::Left => return self.show_neighbour(false),
            KeyCode::Char('v') => return self.show(Tab::Summary),
            KeyCode::Char('l') => return self.show(Tab::Logs),
            KeyCode::Char('u') => return self.show(Tab::Processes),
            KeyCode::Char('h') => return self.show(Tab::History),
            KeyCode::Char('x') => return self.show(Tab::Checks),
            KeyCode::Char('y') => return self.show(Tab::Kube),
            KeyCode::Char('i') => return self.show(Tab::Inspect),
            KeyCode::Char('S') if self.tab == Tab::Kube => {
                self.service = !self.service;
                return DetailKey::Changed;
            }
            KeyCode::Char('c') if self.len() > 0 => return DetailKey::Copy,
            KeyCode::Char('w') if self.len() > 0 => return DetailKey::Save,
            KeyCode::Char('/') => {
                self.needle.clear();
                self.found = None;
                self.searching = true;
            }
            KeyCode::Char('n') => self.find(true),
            KeyCode::Char('N') => self.find(false),
            KeyCode::Up | KeyCode::Char('k') => self.scroll(true, 1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll(false, 1),
            KeyCode::PageUp => self.scroll(true, page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll(false, page),
            KeyCode::Home | KeyCode::Char('g') => self.scroll_to(0),
            KeyCode::End | KeyCode::Char('G') => self.scroll_to(usize::MAX),
            KeyCode::Char('f') if self.has_logs() => {
                if self.tab != Tab::Logs {
                    self.from_bottom = 0;
                    return self.show(Tab::Logs);
                }
                self.from_bottom = usize::from(self.following());
                self.clamp_logs();
            }
            _ => {}
        }
        DetailKey::Handled
    }
}

/// Make one line of container output safe to put on the screen.
///
/// Terminals interpret escape sequences, so colour codes, cursor moves and the like are removed,
/// tabs become spaces and other control characters are dropped.
#[must_use]
pub fn sanitize(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(next) = chars.next() {
        match next {
            '\u{1b}' => match chars.peek() {
                // CSI: parameters, then a final byte in `@`..=`~`.
                Some('[') => {
                    chars.next();
                    for inner in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&inner) {
                            break;
                        }
                    }
                }
                // OSC: runs until BEL or ST (`ESC \`).
                Some(']') => {
                    chars.next();
                    while let Some(inner) = chars.next() {
                        if inner == '\u{7}' {
                            break;
                        }
                        if inner == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            control if control.is_control() => {}
            printable => out.push(printable),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::{Detail, DetailKey, Inspect, LogState, MAX_LOG_LINES, Tab, sanitize};
    use crate::engine::Resource;

    fn detail(tab: Tab) -> Detail {
        let detail = Detail::new(
            Resource::Container,
            "id".to_owned(),
            "web".to_owned(),
            tab,
            7,
        );
        detail.note_viewport(5);
        detail
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn numbered(count: usize) -> String {
        (0..count)
            .map(|number| format!("line {number}\n"))
            .collect::<Vec<_>>()
            .concat()
    }

    #[test]
    fn output_is_split_into_lines_and_partial_lines_wait() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs("one\ntw");
        assert_eq!(
            detail.visible_logs(10),
            ["one"],
            "unterminated text is held back"
        );
        detail.push_logs("o\nthree");
        assert_eq!(
            detail.visible_logs(10),
            ["one", "two"],
            "completed on arrival"
        );
        detail.end_logs(None);
        assert_eq!(
            detail.visible_logs(10),
            ["one", "two", "three"],
            "flushed at the end"
        );
        assert_eq!(*detail.log_state(), LogState::Ended(None), "ended cleanly");
    }

    #[test]
    fn old_lines_are_dropped_beyond_the_cap() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs(&numbered(MAX_LOG_LINES + 10));
        assert_eq!(detail.log_len(), MAX_LOG_LINES, "capped");
        assert_eq!(
            detail.visible_logs(1),
            [format!("line {}", MAX_LOG_LINES + 9)],
            "newest kept"
        );
    }

    #[test]
    fn the_log_follows_the_end_until_scrolled_up() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs(&numbered(20));
        assert!(detail.following(), "starts pinned to the end");
        assert_eq!(
            detail.visible_logs(3),
            ["line 17", "line 18", "line 19"],
            "tail shown"
        );

        detail.handle_key(key(KeyCode::Up));
        assert!(!detail.following(), "scrolling up stops following");
        assert_eq!(
            detail.visible_logs(3),
            ["line 16", "line 17", "line 18"],
            "moved one up"
        );

        detail.push_logs("line 20\nline 21\n");
        assert_eq!(
            detail.visible_logs(3),
            ["line 16", "line 17", "line 18"],
            "new output does not move what is being read"
        );

        detail.handle_key(key(KeyCode::Char('G')));
        assert!(detail.following(), "G resumes following");
        assert_eq!(detail.visible_logs(1), ["line 21"], "back at the end");
    }

    #[test]
    fn scrolling_stops_at_the_first_page_and_responds_immediately() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs(&numbered(12));
        detail.handle_key(key(KeyCode::Char('g')));
        // Viewport is 5 rows: the top window is lines 0..5.
        assert_eq!(
            detail.visible_logs(5),
            ["line 0", "line 1", "line 2", "line 3", "line 4"],
            "g shows the first page"
        );
        for _ in 0..50 {
            detail.handle_key(key(KeyCode::Up));
        }
        detail.handle_key(key(KeyCode::Down));
        assert_eq!(
            detail.visible_logs(5).first().copied(),
            Some("line 1"),
            "no presses are wasted after hitting the top"
        );
    }

    #[test]
    fn page_keys_move_a_screenful() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs(&numbered(30));
        detail.handle_key(key(KeyCode::PageUp));
        assert_eq!(
            detail.visible_logs(1),
            ["line 25"],
            "four lines up from the end"
        );
        detail.handle_key(key(KeyCode::PageDown));
        assert!(detail.following(), "and back down");
    }

    #[test]
    fn f_toggles_following() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs(&numbered(30));
        detail.handle_key(key(KeyCode::Char('f')));
        assert!(!detail.following(), "f from following steps off the end");
        detail.handle_key(key(KeyCode::Char('f')));
        assert!(detail.following(), "f again follows");
    }

    #[test]
    fn text_scrolls_from_the_top_and_stays_put_when_renewed() {
        let mut detail = detail(Tab::Inspect);
        assert_eq!(*detail.text(), Inspect::Loading, "waiting for the engine");
        detail.set_text(Tab::Inspect, Ok(numbered(12)));
        assert_eq!(detail.visible_text(2), ["line 0", "line 1"], "at the top");
        detail.handle_key(key(KeyCode::Down));
        assert_eq!(detail.visible_text(2), ["line 1", "line 2"], "one down");
        detail.set_text(Tab::Inspect, Ok(numbered(13)));
        assert_eq!(detail.visible_text(1), ["line 1"], "renewing does not jump");
        detail.handle_key(key(KeyCode::Char('G')));
        assert_eq!(detail.visible_text(5).len(), 5, "G fills the last page");
        assert_eq!(detail.visible_text(5).last().copied(), Some("line 12"));
        detail.handle_key(key(KeyCode::Char('g')));
        assert_eq!(detail.visible_text(1), ["line 0"], "g returns to the top");
    }

    #[test]
    fn failures_are_kept() {
        let mut detail = detail(Tab::Inspect);
        detail.set_text(Tab::Inspect, Err("no such container".to_owned()));
        assert_eq!(
            *detail.text(),
            Inspect::Failed("no such container".to_owned())
        );
        assert!(detail.visible_text(5).is_empty(), "nothing to scroll");
        assert_eq!(
            detail.handle_key(key(KeyCode::Char('c'))),
            DetailKey::Handled,
            "nor to copy"
        );
    }

    #[test]
    fn every_resource_has_its_own_tabs() {
        for resource in [
            Resource::Container,
            Resource::Pod,
            Resource::Image,
            Resource::Volume,
            Resource::Network,
            Resource::Kube,
            Resource::Task,
        ] {
            let tabs = Tab::of(resource);
            let first = tabs.first().copied().expect("a tab");
            let mut detail = Detail::new(resource, "id".to_owned(), "x".to_owned(), first, 0);
            for expected in tabs.iter().skip(1).chain(tabs.iter().take(1)) {
                detail.handle_key(key(KeyCode::Tab));
                assert_eq!(detail.tab(), *expected, "{resource:?}");
            }
            detail.handle_key(key(KeyCode::BackTab));
            assert_eq!(Some(detail.tab()), tabs.last().copied(), "{resource:?}");
        }
        let opened = Detail::new(
            Resource::Volume,
            "v".to_owned(),
            "v".to_owned(),
            Tab::Logs,
            0,
        );
        assert_eq!(opened.tab(), Tab::Summary, "volumes have no logs");
    }

    #[test]
    fn images_have_checks_only_if_an_extension_makes_them() {
        let image = || {
            let name = "web".to_owned();
            Detail::new(Resource::Image, "i".to_owned(), name, Tab::History, 0)
        };
        let mut without = image();
        assert_eq!(
            without.handle_key(key(KeyCode::Char('x'))),
            DetailKey::Handled
        );
        without.handle_key(key(KeyCode::Tab));
        assert_eq!(without.tab(), Tab::Inspect);

        let mut with = image().with_checks();
        with.handle_key(key(KeyCode::Tab));
        assert_eq!(with.tab(), Tab::Checks);
        with.handle_key(key(KeyCode::Tab));
        assert_eq!(with.tab(), Tab::Inspect);
        assert_eq!(with.handle_key(key(KeyCode::Char('x'))), DetailKey::Changed);
        assert_eq!(with.tab(), Tab::Checks);
    }

    #[test]
    fn tabs_switch_by_key_and_say_so() {
        let mut detail = detail(Tab::Logs);
        for (pressed, tab) in [
            ('i', Tab::Inspect),
            ('v', Tab::Summary),
            ('u', Tab::Processes),
            ('y', Tab::Kube),
            ('l', Tab::Logs),
        ] {
            assert_eq!(
                detail.handle_key(key(KeyCode::Char(pressed))),
                DetailKey::Changed
            );
            assert_eq!(detail.tab(), tab);
        }
        assert_eq!(
            detail.handle_key(key(KeyCode::Char('h'))),
            DetailKey::Handled,
            "containers have no history"
        );
        detail.handle_key(key(KeyCode::Char('y')));
        assert_eq!(
            detail.handle_key(key(KeyCode::Char('S'))),
            DetailKey::Changed
        );
        assert!(detail.service(), "the YAML is made again, with a Service");
    }

    #[test]
    fn searching_goes_from_match_to_match_and_around() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs(&numbered(40));
        let press = |detail: &mut Detail, text: &str| {
            for typed in text.chars() {
                detail.handle_key(key(KeyCode::Char(typed)));
            }
        };
        press(&mut detail, "g/LINE 2q");
        assert_eq!(detail.search(), ("LINE 2q", true), "q is text here");
        detail.handle_key(key(KeyCode::Backspace));
        detail.handle_key(key(KeyCode::Enter));
        // Two lines of context above the match: 5 rows / 3.
        assert_eq!(detail.visible_logs(5).get(1).copied(), Some("line 2"));
        press(&mut detail, "n");
        assert_eq!(detail.visible_logs(5).get(1).copied(), Some("line 20"));
        press(&mut detail, "NN");
        assert_eq!(detail.visible_logs(5).get(1).copied(), Some("line 29"));
        press(&mut detail, "/nowhere");
        detail.handle_key(key(KeyCode::Enter));
        assert!(detail.nothing_found());
        assert_eq!(detail.handle_key(key(KeyCode::Esc)), DetailKey::Handled);
        assert!(!detail.nothing_found(), "Esc ends the search first");
        assert_eq!(detail.handle_key(key(KeyCode::Esc)), DetailKey::Close);
    }

    #[test]
    fn the_text_can_be_copied_and_saved_under_a_fitting_name() {
        let mut detail = detail(Tab::Logs);
        detail.push_logs("a\nb\n");
        assert_eq!(detail.handle_key(key(KeyCode::Char('c'))), DetailKey::Copy);
        assert_eq!(detail.handle_key(key(KeyCode::Char('w'))), DetailKey::Save);
        assert_eq!(detail.whole_text(), "a\nb\n");
        assert_eq!(detail.file_name(), "web.log");
        detail.handle_key(key(KeyCode::Char('y')));
        assert_eq!(detail.file_name(), "web.yaml");
        let odd = Detail::new(
            Resource::Image,
            String::new(),
            "a/b:1".to_owned(),
            Tab::Inspect,
            0,
        );
        assert_eq!(odd.file_name(), "a-b-1.json", "no folders in a file name");
    }

    #[test]
    fn closing_keys_close_and_everything_else_is_consumed() {
        for code in [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Backspace] {
            assert_eq!(
                detail(Tab::Logs).handle_key(key(code)),
                DetailKey::Close,
                "{code:?}"
            );
        }
        for code in [KeyCode::Char('2'), KeyCode::Char('x'), KeyCode::Enter] {
            assert_eq!(
                detail(Tab::Logs).handle_key(key(code)),
                DetailKey::Handled,
                "{code:?}"
            );
        }
    }

    #[test]
    fn sanitizing_removes_escape_sequences_and_control_characters() {
        assert_eq!(
            sanitize("\u{1b}[31mred\u{1b}[0m text"),
            "red text",
            "colours"
        );
        assert_eq!(
            sanitize("a\u{1b}[2J\u{1b}[Hb"),
            "ab",
            "clear screen and cursor home"
        );
        assert_eq!(
            sanitize("\u{1b}]0;title\u{7}after"),
            "after",
            "OSC ended by BEL"
        );
        assert_eq!(
            sanitize("\u{1b}]0;title\u{1b}\\after"),
            "after",
            "OSC ended by ST"
        );
        assert_eq!(sanitize("a\tb"), "a    b", "tabs become spaces");
        assert_eq!(sanitize("50%\r100%\u{7}"), "50%100%", "CR and BEL dropped");
        assert_eq!(sanitize("héllo ✓"), "héllo ✓", "text is untouched");
        assert_eq!(sanitize("\u{1b}"), "", "a lone escape is dropped");
    }
}
