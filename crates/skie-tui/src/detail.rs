//! The container detail view: streamed logs and `inspect` output, each scrollable.
//!
//! Like the list state in [`crate::containers`], everything here is pure: engine messages and
//! key presses go in, state comes out.

use std::cell::Cell;
use std::collections::VecDeque;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::engine::Resource;

/// Log lines kept in memory; older ones are dropped.
pub const MAX_LOG_LINES: usize = 5_000;
/// Height assumed until the first render reports the real one.
const DEFAULT_VIEWPORT: usize = 20;
/// Lines moved by the mouse-less "big" scroll keys when the viewport height is unknown.
const MIN_PAGE: usize = 1;

/// Which of the two views is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// Streamed container output.
    Logs,
    /// The container's `inspect` JSON.
    Inspect,
}

impl Tab {
    /// The other tab.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Logs => Self::Inspect,
            Self::Inspect => Self::Logs,
        }
    }

    /// The label shown in the title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Logs => "Logs",
            Self::Inspect => "Inspect",
        }
    }
}

/// Where the `inspect` fetch stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inspect {
    /// Requested, not answered yet.
    Loading,
    /// The JSON, one entry per line.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailKey {
    /// Leave the detail view.
    Close,
    /// Consumed.
    Handled,
}

/// The state of one open container detail view.
#[derive(Debug)]
pub struct Detail {
    resource: Resource,
    /// What the inspect tab is called.
    inspect_label: &'static str,
    id: String,
    name: String,
    tab: Tab,
    session: u64,
    logs: VecDeque<String>,
    /// Output received after the last newline.
    partial: String,
    log_state: LogState,
    /// Lines hidden below the window; `0` follows the end of the log.
    from_bottom: usize,
    inspect: Inspect,
    /// First visible line of the inspect output.
    inspect_top: usize,
    /// Text rows the last render had for content, so scroll limits match what is on screen.
    viewport: Cell<usize>,
}

impl Detail {
    /// A detail view for the `resource` called `id`. Only containers have logs (of stream
    /// `session`); everything else shows `inspect` output and ignores `tab`.
    #[must_use]
    pub const fn new(resource: Resource, id: String, name: String, tab: Tab, session: u64) -> Self {
        let tab = if matches!(resource, Resource::Container) {
            tab
        } else {
            Tab::Inspect
        };
        Self {
            resource,
            inspect_label: "Inspect",
            id,
            name,
            tab,
            session,
            logs: VecDeque::new(),
            partial: String::new(),
            log_state: LogState::Streaming,
            from_bottom: 0,
            inspect: Inspect::Loading,
            inspect_top: 0,
            viewport: Cell::new(DEFAULT_VIEWPORT),
        }
    }

    /// The same view with its single text tab called `label` (for example `YAML`).
    #[must_use]
    pub const fn with_label(mut self, label: &'static str) -> Self {
        self.inspect_label = label;
        self
    }

    /// What the inspect tab is called.
    pub const fn inspect_label(&self) -> &'static str {
        self.inspect_label
    }

    /// What kind of resource this view is about.
    pub const fn resource(&self) -> Resource {
        self.resource
    }

    /// Whether there are logs to show (only containers have them).
    pub const fn has_logs(&self) -> bool {
        matches!(self.resource, Resource::Container)
    }

    /// The resource's full id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The container's display name.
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

    /// Where the log stream stands.
    pub const fn log_state(&self) -> &LogState {
        &self.log_state
    }

    /// Where the `inspect` fetch stands.
    pub const fn inspect(&self) -> &Inspect {
        &self.inspect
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

    /// The `inspect` lines shown in a window of `rows` lines.
    pub fn visible_inspect(&self, rows: usize) -> Vec<&str> {
        match &self.inspect {
            Inspect::Ready(lines) => lines
                .iter()
                .skip(self.inspect_top)
                .take(rows)
                .map(String::as_str)
                .collect(),
            Inspect::Loading | Inspect::Failed(_) => Vec::new(),
        }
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
        self.log_state = LogState::Ended(error);
    }

    /// Store the answer to the `inspect` request.
    pub fn set_inspect(&mut self, result: Result<String, String>) {
        self.inspect = match result {
            Ok(text) => Inspect::Ready(text.lines().map(sanitize).collect()),
            Err(error) => Inspect::Failed(error),
        };
        self.inspect_top = 0;
    }

    /// The most lines that can scroll out of a window of the current height.
    fn max_scroll(&self, len: usize) -> usize {
        len.saturating_sub(self.rows())
    }

    fn clamp_logs(&mut self) {
        self.from_bottom = self.from_bottom.min(self.max_scroll(self.logs.len()));
    }

    const fn inspect_len(&self) -> usize {
        match &self.inspect {
            Inspect::Ready(lines) => lines.len(),
            Inspect::Loading | Inspect::Failed(_) => 0,
        }
    }

    /// Move the window `amount` lines towards the start (`up`) or end of the text.
    fn scroll(&mut self, up: bool, amount: usize) {
        match self.tab {
            Tab::Logs => {
                self.from_bottom = if up {
                    self.from_bottom.saturating_add(amount)
                } else {
                    self.from_bottom.saturating_sub(amount)
                };
                self.clamp_logs();
            }
            Tab::Inspect => {
                self.inspect_top = if up {
                    self.inspect_top.saturating_sub(amount)
                } else {
                    self.inspect_top.saturating_add(amount)
                }
                .min(self.max_scroll(self.inspect_len()));
            }
        }
    }

    fn jump(&mut self, to_start: bool) {
        let far = usize::MAX;
        match (self.tab, to_start) {
            (Tab::Logs, true) => {
                self.from_bottom = far;
                self.clamp_logs();
            }
            (Tab::Logs, false) => self.from_bottom = 0,
            (Tab::Inspect, true) => self.inspect_top = 0,
            (Tab::Inspect, false) => {
                self.inspect_top = self.max_scroll(self.inspect_len());
            }
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> DetailKey {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return DetailKey::Handled;
        }
        let page = self.rows().saturating_sub(1).max(MIN_PAGE);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace => return DetailKey::Close,
            KeyCode::Tab | KeyCode::BackTab if self.has_logs() => self.tab = self.tab.other(),
            KeyCode::Char('l') if self.has_logs() => self.tab = Tab::Logs,
            KeyCode::Char('i') => self.tab = Tab::Inspect,
            KeyCode::Up | KeyCode::Char('k') => self.scroll(true, 1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll(false, 1),
            KeyCode::PageUp => self.scroll(true, page),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll(false, page),
            KeyCode::Home | KeyCode::Char('g') => self.jump(true),
            KeyCode::End | KeyCode::Char('G') => self.jump(false),
            KeyCode::Char('f') if self.has_logs() => {
                self.tab = Tab::Logs;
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
    fn inspect_scrolls_from_the_top() {
        let mut detail = detail(Tab::Inspect);
        assert_eq!(
            *detail.inspect(),
            Inspect::Loading,
            "waiting for the engine"
        );
        let json: Vec<String> = (0..12).map(|row| format!("row {row}\n")).collect();
        detail.set_inspect(Ok(json.concat()));
        assert_eq!(
            detail.visible_inspect(2),
            ["row 0", "row 1"],
            "starts at the top"
        );
        detail.handle_key(key(KeyCode::Down));
        assert_eq!(
            detail.visible_inspect(2),
            ["row 1", "row 2"],
            "down moves the window"
        );
        detail.handle_key(key(KeyCode::Char('G')));
        assert_eq!(detail.visible_inspect(5).len(), 5, "G fills the last page");
        assert_eq!(
            detail.visible_inspect(5).last().copied(),
            Some("row 11"),
            "ends on the last row"
        );
        detail.handle_key(key(KeyCode::Char('g')));
        assert_eq!(detail.visible_inspect(1), ["row 0"], "g returns to the top");
    }

    #[test]
    fn inspect_failures_are_kept() {
        let mut detail = detail(Tab::Inspect);
        detail.set_inspect(Err("no such container".to_owned()));
        assert_eq!(
            *detail.inspect(),
            Inspect::Failed("no such container".to_owned()),
            "error shown instead of text"
        );
        assert!(detail.visible_inspect(5).is_empty(), "nothing to scroll");
    }

    #[test]
    fn resources_other_than_containers_only_have_inspect() {
        for resource in [Resource::Pod, Resource::Volume, Resource::Network] {
            let mut detail = Detail::new(resource, "id".to_owned(), "x".to_owned(), Tab::Logs, 0);
            assert!(!detail.has_logs(), "{resource:?} has no logs");
            assert_eq!(detail.tab(), Tab::Inspect, "{resource:?} opens on inspect");
            for code in [
                KeyCode::Tab,
                KeyCode::BackTab,
                KeyCode::Char('l'),
                KeyCode::Char('f'),
            ] {
                detail.handle_key(key(code));
                assert_eq!(detail.tab(), Tab::Inspect, "{code:?} cannot leave inspect");
            }
        }
    }

    #[test]
    fn tabs_switch_by_key() {
        let mut detail = detail(Tab::Logs);
        detail.handle_key(key(KeyCode::Tab));
        assert_eq!(detail.tab(), Tab::Inspect, "tab toggles");
        detail.handle_key(key(KeyCode::Char('l')));
        assert_eq!(detail.tab(), Tab::Logs, "l is logs");
        detail.handle_key(key(KeyCode::Char('i')));
        assert_eq!(detail.tab(), Tab::Inspect, "i is inspect");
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
