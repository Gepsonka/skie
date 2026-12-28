//! State shared by every list page: the selected row, the filter, and the prompts.
//!
//! A page supplies its rows through [`Row`] and gets selection that survives refreshes,
//! filtering, a remove confirmation and a one-line text prompt. Everything here is pure, so it is
//! tested without a terminal or an engine.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::detail::Tab;
use crate::engine::{Command, Resource};
use crate::forms::FormKind;
use crate::picker::Picker;

/// What a row is sorted by in one column.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SortKey {
    /// Alphabetically, ignoring case.
    Text(String),
    /// By number: a size or a time.
    Number(i64),
    /// By the number the page set for the row's id with [`ListState::set_weights`].
    Weight,
}

/// What a list page needs to know about one of its rows.
pub trait Row {
    /// A stable identity; the selection follows it across refreshes. Owned when it is built from
    /// several fields (`namespace/name`).
    fn id(&self) -> Cow<'_, str>;
    /// The name shown in prompts and used to sort the rows.
    fn label(&self) -> String;
    /// Whether the row matches the filter. `needle` is lowercase and never empty.
    fn matches(&self, needle: &str) -> bool;
    /// What the rows can be sorted by; the first is the order they start in.
    #[must_use]
    fn sort_columns() -> &'static [&'static str]
    where
        Self: Sized,
    {
        &["name"]
    }
    /// The row's place in the order of `column`, a position in [`Row::sort_columns`].
    fn sort_key(&self, column: usize) -> SortKey {
        let _ = column;
        SortKey::Text(self.label().to_lowercase())
    }
}

/// Rows Page Up and Page Down move by.
const PAGE: usize = 10;

/// What the page is currently asking of the keyboard.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Mode {
    /// Moving around and triggering actions.
    #[default]
    Browsing,
    /// Typing a filter.
    Filtering,
    /// Typing a line of text for the page (for example an image to pull).
    Prompting(String),
    /// Waiting for `y` before pruning everything unused.
    ConfirmPrune,
    /// Waiting for `y` before removing a row.
    ConfirmRemove {
        /// The row's id.
        id: String,
        /// The row's display name.
        name: String,
    },
    /// Waiting for `y` before removing several marked rows, as (id, name) pairs.
    ConfirmRemoveMarked(Vec<(String, String)>),
}

/// What the generic list handling made of a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListKey {
    /// Not a list key; the page may interpret it.
    Unhandled,
    /// Consumed, nothing else to do.
    Handled,
    /// The user asked to re-fetch.
    Refresh,
    /// The user confirmed removing a row.
    Remove {
        /// The row's id.
        id: String,
        /// The row's display name.
        name: String,
    },
    /// The user confirmed removing several rows, as (id, name) pairs.
    RemoveMarked(Vec<(String, String)>),
    /// The user confirmed pruning.
    Prune,
    /// The user submitted the text prompt.
    Submitted(String),
}

/// How a list page dealt with a key press.
#[derive(Debug, Clone, PartialEq)]
pub enum PageKey {
    /// Not for this page; the caller may treat it as a global key.
    Ignored,
    /// Consumed, nothing else to do.
    Handled,
    /// Consumed, and the engine should do something.
    Command(Command),
    /// Consumed, and the engine should do these things, in order.
    Commands(Vec<Command>),
    /// Consumed; ask first, and do these things only on `y`.
    Confirm {
        /// What to ask, without the `(y/N)`.
        question: String,
        /// What to do on `y`.
        commands: Vec<Command>,
    },
    /// Consumed; let the user choose.
    Pick(Picker),
    /// Consumed, but it cannot be done; says why.
    Refused(String),
    /// Consumed; show some text fetched by `command` (YAML, describe, logs) in a viewer.
    Text {
        /// Identifies the answer; the viewer and the reply share it.
        id: String,
        /// What the viewer is titled.
        name: String,
        /// The viewer's tab label.
        label: &'static str,
        /// The request that fetches the text.
        command: Command,
    },
    /// Consumed; show this text in a viewer.
    Show {
        /// Identifies the viewer, for bringing the text up to date.
        id: String,
        /// What the viewer is titled.
        name: String,
        /// The viewer's tab label.
        label: &'static str,
        /// What to show.
        text: String,
    },
    /// Consumed; open a form.
    Form(FormKind),
    /// Consumed; show the detail view of a resource.
    Open {
        /// What kind of resource it is.
        resource: Resource,
        /// Its id.
        id: String,
        /// Its display name.
        name: String,
        /// Which tab to start on.
        tab: Tab,
    },
}

/// Handle a key on a list page that needs nothing beyond the shared behaviour plus a few keys
/// of its own.
///
/// `remove` turns a confirmed removal into the page's command, `prune` is the command a
/// confirmed prune runs (if the page has one); `own` interprets any key the shared list handling
/// left alone (it is never called for Ctrl combinations).
pub fn dispatch<T: Row>(
    list: &mut ListState,
    key: KeyEvent,
    all: &[T],
    remove: fn(String, String) -> Command,
    prune: Option<Command>,
    own: fn(&mut ListState, KeyEvent, &[T]) -> PageKey,
) -> PageKey {
    match list.handle_key(key, all) {
        ListKey::Handled | ListKey::Submitted(_) => PageKey::Handled,
        ListKey::Refresh => PageKey::Command(Command::Refresh),
        ListKey::Remove { id, name } => PageKey::Command(remove(id, name)),
        ListKey::RemoveMarked(rows) => PageKey::Commands(
            rows.into_iter()
                .map(|(id, name)| remove(id, name))
                .collect(),
        ),
        ListKey::Prune => prune.map_or(PageKey::Handled, PageKey::Command),
        ListKey::Unhandled if key.modifiers.contains(KeyModifiers::CONTROL) => PageKey::Ignored,
        ListKey::Unhandled => own(list, key, all),
    }
}

/// Selection, filter and prompt state for one list.
#[derive(Debug, Default)]
pub struct ListState {
    /// The selected row; survives refreshes that reorder or add rows.
    selected_id: Option<String>,
    /// Row to land on when `selected_id` is gone (it was removed, or filtered out).
    fallback: usize,
    filter: String,
    mode: Mode,
    /// The ids of the rows marked for an action on several at once.
    marked: BTreeSet<String>,
    /// Position in [`Row::sort_columns`].
    sort: usize,
    descending: bool,
    /// Numbers by row id, for sorting by something the rows do not know themselves.
    weights: BTreeMap<String, i64>,
}

impl ListState {
    /// The current prompt state.
    #[must_use]
    pub const fn mode(&self) -> &Mode {
        &self.mode
    }

    /// The filter text, empty when none is set.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// The rows matching the filter, sorted by label ignoring case.
    pub fn visible<'a, T: Row>(&self, all: &'a [T]) -> Vec<&'a T> {
        let needle = self.filter.to_lowercase();
        let mut rows: Vec<&T> = all
            .iter()
            .filter(|row| needle.is_empty() || row.matches(&needle))
            .collect();
        let key = |row: &&T| {
            let main = match row.sort_key(self.sort) {
                SortKey::Weight => {
                    SortKey::Number(self.weights.get(&*row.id()).copied().unwrap_or(-1))
                }
                other => other,
            };
            (main, row.label().to_lowercase())
        };
        if self.descending {
            rows.sort_by_cached_key(|row| Reverse(key(row)));
        } else {
            rows.sort_by_cached_key(key);
        }
        rows
    }

    /// Whether the row with this id is marked.
    #[must_use]
    pub fn is_marked(&self, id: &str) -> bool {
        self.marked.contains(id)
    }

    /// How many rows are marked, including ones the filter hides.
    #[must_use]
    pub fn marked_count(&self) -> usize {
        self.marked.len()
    }

    /// What the rows are sorted by and whether from last to first, when it is not the order they
    /// start in.
    #[must_use]
    pub fn sorting<T: Row>(&self) -> Option<(&'static str, bool)> {
        (self.sort > 0 || self.descending)
            .then(|| T::sort_columns().get(self.sort).copied())
            .flatten()
            .map(|column| (column, self.descending))
    }

    /// The numbers [`SortKey::Weight`] sorts by, for each row id.
    pub fn set_weights(&mut self, weights: BTreeMap<String, i64>) {
        self.weights = weights;
    }

    /// The rows an action is about: the marked ones that still exist, else the selected one.
    pub fn targets<'a, T: Row>(&self, all: &'a [T]) -> Vec<&'a T> {
        let marked: Vec<&T> = self
            .visible(all)
            .into_iter()
            .filter(|row| self.is_marked(&row.id()))
            .collect();
        if marked.is_empty() {
            self.selected(all).into_iter().collect()
        } else {
            marked
        }
    }

    fn toggle_mark<T: Row>(&mut self, all: &[T]) {
        let Some(id) = self.selected(all).map(|row| row.id().into_owned()) else {
            return;
        };
        if !self.marked.remove(&id) {
            self.marked.insert(id);
        }
        self.move_by(all, true);
    }

    /// Mark every row the filter shows, or none if they all are already.
    fn toggle_all<T: Row>(&mut self, all: &[T]) {
        let ids: BTreeSet<String> = self
            .visible(all)
            .iter()
            .map(|row| row.id().into_owned())
            .collect();
        if ids.is_subset(&self.marked) {
            self.marked.clear();
        } else {
            self.marked.extend(ids);
        }
    }

    fn sort_by_next<T: Row>(&mut self) {
        let last = T::sort_columns().len().saturating_sub(1);
        self.sort = if self.sort >= last {
            0
        } else {
            self.sort.saturating_add(1)
        };
        self.descending = false;
    }

    /// Insert pasted text wherever text is being typed.
    pub fn paste(&mut self, text: &str) {
        let typed = text.chars().filter(|letter| !letter.is_control());
        match &mut self.mode {
            Mode::Filtering => self.filter.extend(typed),
            Mode::Prompting(prompt) => prompt.extend(typed),
            _ => {}
        }
    }

    /// The row to highlight in `rows`, if there are any.
    pub fn selected_index<T: Row>(&self, rows: &[&T]) -> Option<usize> {
        let last = rows.len().checked_sub(1)?;
        let by_id = self
            .selected_id
            .as_ref()
            .and_then(|id| rows.iter().position(|row| row.id() == id.as_str()));
        Some(by_id.unwrap_or_else(|| self.fallback.min(last)))
    }

    /// The row under the cursor.
    pub fn selected<'a, T: Row>(&self, all: &'a [T]) -> Option<&'a T> {
        let rows = self.visible(all);
        let index = self.selected_index(&rows)?;
        rows.get(index).copied()
    }

    /// Move the cursor to the row with this id, showing it if the filter hides it.
    pub fn select_id(&mut self, id: &str) {
        self.filter.clear();
        self.mode = Mode::Browsing;
        self.selected_id = Some(id.to_owned());
    }

    /// Ask for confirmation before removing the selected row.
    pub fn ask_remove<T: Row>(&mut self, all: &[T]) {
        let targets = self.targets(all);
        if targets.len() > 1 {
            self.mode = Mode::ConfirmRemoveMarked(
                targets
                    .into_iter()
                    .map(|row| (row.id().into_owned(), row.label()))
                    .collect(),
            );
        } else if let Some(row) = targets.first() {
            self.mode = Mode::ConfirmRemove {
                id: row.id().into_owned(),
                name: row.label(),
            };
        }
    }

    /// Ask for confirmation before pruning everything unused.
    pub fn ask_prune(&mut self) {
        self.mode = Mode::ConfirmPrune;
    }

    /// Start an empty text prompt.
    pub fn start_prompt(&mut self) {
        self.mode = Mode::Prompting(String::new());
    }

    fn select<T: Row>(&mut self, rows: &[&T], index: usize) {
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let index = index.min(last);
        self.fallback = index;
        self.selected_id = rows.get(index).map(|row| row.id().into_owned());
    }

    fn move_by<T: Row>(&mut self, all: &[T], down: bool) {
        let rows = self.visible(all);
        let current = self.selected_index(&rows).unwrap_or(0);
        let next = if down {
            current.saturating_add(1)
        } else {
            current.saturating_sub(1)
        };
        self.select(&rows, next);
    }

    /// Handle one key press against the current rows.
    pub fn handle_key<T: Row>(&mut self, key: KeyEvent, all: &[T]) -> ListKey {
        match &self.mode {
            Mode::Filtering => self.filtering_key(key),
            Mode::Prompting(_) => self.prompting_key(key),
            Mode::ConfirmRemove { .. } | Mode::ConfirmRemoveMarked(_) | Mode::ConfirmPrune => {
                self.confirm_key(key)
            }
            Mode::Browsing => self.browsing_key(key, all),
        }
    }

    fn filtering_key(&mut self, key: KeyEvent) -> ListKey {
        match key.code {
            KeyCode::Enter => self.mode = Mode::Browsing,
            KeyCode::Esc => {
                self.filter.clear();
                self.mode = Mode::Browsing;
            }
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Char(typed) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter.push(typed);
            }
            _ => {}
        }
        ListKey::Handled
    }

    fn prompting_key(&mut self, key: KeyEvent) -> ListKey {
        let Mode::Prompting(text) = &mut self.mode else {
            return ListKey::Handled;
        };
        match key.code {
            KeyCode::Enter => {
                let submitted = text.trim().to_owned();
                self.mode = Mode::Browsing;
                if !submitted.is_empty() {
                    return ListKey::Submitted(submitted);
                }
            }
            KeyCode::Esc => self.mode = Mode::Browsing,
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(typed) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                text.push(typed);
            }
            _ => {}
        }
        ListKey::Handled
    }

    fn confirm_key(&mut self, key: KeyEvent) -> ListKey {
        let asked = std::mem::take(&mut self.mode);
        if !matches!(key.code, KeyCode::Char('y' | 'Y')) {
            return ListKey::Handled;
        }
        match asked {
            Mode::ConfirmRemove { id, name } => {
                self.marked.remove(&id);
                ListKey::Remove { id, name }
            }
            Mode::ConfirmRemoveMarked(rows) => {
                self.marked.clear();
                ListKey::RemoveMarked(rows)
            }
            Mode::ConfirmPrune => ListKey::Prune,
            Mode::Browsing | Mode::Filtering | Mode::Prompting(_) => ListKey::Handled,
        }
    }

    fn browsing_key<T: Row>(&mut self, key: KeyEvent, all: &[T]) -> ListKey {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('a') {
                self.toggle_all(all);
                return ListKey::Handled;
            }
            return ListKey::Unhandled;
        }
        match key.code {
            KeyCode::PageDown => (0..PAGE).for_each(|_| self.move_by(all, true)),
            KeyCode::PageUp => (0..PAGE).for_each(|_| self.move_by(all, false)),
            KeyCode::Char(' ') => self.toggle_mark(all),
            KeyCode::Char('S') => self.sort_by_next::<T>(),
            KeyCode::Char('O') => self.descending = !self.descending,
            KeyCode::Esc if !self.marked.is_empty() => self.marked.clear(),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(all, true),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(all, false),
            KeyCode::Home | KeyCode::Char('g') => {
                let rows = self.visible(all);
                self.select(&rows, 0);
            }
            KeyCode::End | KeyCode::Char('G') => {
                let rows = self.visible(all);
                self.select(&rows, rows.len().saturating_sub(1));
            }
            KeyCode::Char('/') => self.mode = Mode::Filtering,
            KeyCode::Char('R') | KeyCode::F(5) => return ListKey::Refresh,
            KeyCode::Esc if !self.filter.is_empty() => self.filter.clear(),
            _ => return ListKey::Unhandled,
        }
        ListKey::Handled
    }
}

/// The commands for the marked rows (or the selected one) that `applies` to, or why there are
/// none.
pub fn each<R: Row>(
    list: &ListState,
    all: &[R],
    applies: impl Fn(&R) -> bool,
    refusal: &str,
    command: impl Fn(&R) -> Command,
) -> PageKey {
    let targets = list.targets(all);
    let mut commands: Vec<Command> = targets
        .iter()
        .filter(|row| applies(row))
        .map(|row| command(row))
        .collect();
    match (commands.len(), targets.as_slice()) {
        (_, []) => PageKey::Handled,
        (0, [one]) => PageKey::Refused(format!("{} {refusal}", one.label())),
        (0, _) => PageKey::Refused(format!("None of them: each {refusal}")),
        (1, _) => commands.pop().map_or(PageKey::Handled, PageKey::Command),
        _ => PageKey::Commands(commands),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::{ListKey, ListState, Mode, Row};

    struct Item(&'static str);

    const NONE: &[Item] = &[];

    impl Row for Item {
        fn id(&self) -> Cow<'_, str> {
            Cow::Borrowed(self.0)
        }
        fn label(&self) -> String {
            self.0.to_owned()
        }
        fn matches(&self, needle: &str) -> bool {
            self.0.to_lowercase().contains(needle)
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(list: &mut ListState, text: &str, items: &[Item]) {
        for typed in text.chars() {
            list.handle_key(key(KeyCode::Char(typed)), items);
        }
    }

    #[test]
    fn the_prompt_collects_text_and_submits_it_trimmed() {
        let mut list = ListState::default();
        list.start_prompt();
        type_text(&mut list, " alpine ", &[]);
        assert_eq!(
            *list.mode(),
            Mode::Prompting(" alpine ".to_owned()),
            "typed text is kept as is until submitted"
        );
        list.handle_key(key(KeyCode::Backspace), NONE);
        type_text(&mut list, "x", &[]);
        assert_eq!(
            list.handle_key(key(KeyCode::Enter), NONE),
            ListKey::Submitted("alpinex".to_owned()),
            "submitted text is trimmed"
        );
        assert_eq!(*list.mode(), Mode::Browsing, "prompt closes");
    }

    #[test]
    fn an_empty_prompt_submits_nothing_and_esc_cancels() {
        let mut list = ListState::default();
        list.start_prompt();
        assert_eq!(
            list.handle_key(key(KeyCode::Enter), NONE),
            ListKey::Handled,
            "empty input is not a submission"
        );
        assert_eq!(*list.mode(), Mode::Browsing, "closed anyway");

        list.start_prompt();
        type_text(&mut list, "abc", &[]);
        assert_eq!(
            list.handle_key(key(KeyCode::Esc), NONE),
            ListKey::Handled,
            "esc is consumed"
        );
        assert_eq!(*list.mode(), Mode::Browsing, "esc cancels");
    }

    #[test]
    fn prompt_text_never_triggers_navigation_keys() {
        let items = [Item("a"), Item("b")];
        let mut list = ListState::default();
        list.start_prompt();
        type_text(&mut list, "jjq/R", &items);
        assert_eq!(
            *list.mode(),
            Mode::Prompting("jjq/R".to_owned()),
            "everything typed is text"
        );
        assert_eq!(
            list.selected(&items).map(Row::label),
            Some("a".to_owned()),
            "the selection did not move"
        );
    }

    #[test]
    fn removal_is_confirmed_by_y_only() {
        let items = [Item("a"), Item("b")];
        let mut list = ListState::default();
        list.ask_remove(&items);
        assert_eq!(
            list.handle_key(key(KeyCode::Char('y')), &items),
            ListKey::Remove {
                id: "a".to_owned(),
                name: "a".to_owned()
            },
            "y confirms"
        );
        list.ask_remove(&items);
        assert_eq!(
            list.handle_key(key(KeyCode::Enter), &items),
            ListKey::Handled,
            "anything else cancels"
        );
        assert_eq!(*list.mode(), Mode::Browsing, "prompt closed");
    }

    #[test]
    fn pruning_is_confirmed_by_y_only() {
        let mut list = ListState::default();
        list.ask_prune();
        assert_eq!(*list.mode(), Mode::ConfirmPrune, "asks first");
        assert_eq!(
            list.handle_key(key(KeyCode::Char('y')), NONE),
            ListKey::Prune,
            "y confirms"
        );
        assert_eq!(*list.mode(), Mode::Browsing, "prompt closed");
        list.ask_prune();
        assert_eq!(
            list.handle_key(key(KeyCode::Enter), NONE),
            ListKey::Handled,
            "anything else cancels"
        );
        assert_eq!(*list.mode(), Mode::Browsing, "cancelled");
    }

    #[test]
    fn unknown_keys_are_left_to_the_page() {
        let items = [Item("a")];
        let mut list = ListState::default();
        assert_eq!(
            list.handle_key(key(KeyCode::Char('x')), &items),
            ListKey::Unhandled,
            "page-specific key"
        );
        assert_eq!(
            list.handle_key(key(KeyCode::Char('R')), &items),
            ListKey::Refresh,
            "R refreshes"
        );
    }
}
