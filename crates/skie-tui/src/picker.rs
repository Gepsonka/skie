//! A keyboard-driven chooser drawn over the page: the action menu, the command palette, and
//! questions with several answers.
//!
//! Pure state, like the lists and forms: key presses go in, the chosen item comes out.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::detail::Tab;
use crate::engine::{Command, Resource};
use crate::forms::FormKind;
use crate::page::Page;

/// What choosing an item does.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    /// The same as pressing this key.
    Press(KeyCode),
    /// The same as pressing this key on the page, even with a detail view open over it.
    PagePress(KeyCode),
    /// Show a page.
    Page(Page),
    /// Carry out a command.
    Run(Command),
    /// Carry out a command after asking.
    Ask {
        /// What to ask, without the `(y/N)`.
        question: String,
        /// What to do on `y`.
        command: Command,
    },
    /// Open a form.
    Form(FormKind),
    /// Leave things as they are.
    Nothing,
    /// Ask further.
    More(Box<Picker>),
    /// Show some text fetched by a command in a viewer, as `PageKey::Text` does.
    Text {
        /// Identifies the answer; the viewer and the reply share it.
        id: String,
        /// What the viewer is titled.
        name: String,
        /// The viewer's tab label.
        label: &'static str,
        /// The request that fetches the text.
        command: Box<Command>,
    },
    /// Show a resource's detail view.
    Open {
        /// What kind of resource it is.
        resource: Resource,
        /// Its id.
        id: String,
        /// Its display name.
        name: String,
        /// The tab to start on.
        tab: Tab,
    },
}

/// One line of a picker.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// The key that chooses it, shown in front (menus only).
    pub key: Option<KeyCode>,
    /// What it is.
    pub label: String,
    /// More about it, dimmed.
    pub note: String,
    /// What choosing it does.
    pub choice: Choice,
}

impl Item {
    /// An item without a key of its own.
    #[must_use]
    pub fn new(label: impl Into<String>, note: impl Into<String>, choice: Choice) -> Self {
        Self {
            key: None,
            label: label.into(),
            note: note.into(),
            choice,
        }
    }
}

/// What a key press in a picker means for the app.
#[derive(Debug, Clone, PartialEq)]
pub enum PickerKey {
    /// Consumed.
    Handled,
    /// Leave without choosing.
    Close,
    /// This was chosen.
    Chosen(Choice),
}

/// The items, the filter and the selection.
#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
    title: String,
    items: Vec<Item>,
    /// Typing presses an item's key instead of filtering.
    by_key: bool,
    filter: String,
    selected: usize,
}

impl Picker {
    /// A picker that filters as you type.
    #[must_use]
    pub fn new(title: impl Into<String>, items: Vec<Item>) -> Self {
        Self {
            title: title.into(),
            items,
            by_key: false,
            filter: String::new(),
            selected: 0,
        }
    }

    /// A menu: typing an item's key chooses it.
    #[must_use]
    pub fn menu(title: impl Into<String>, items: Vec<Item>) -> Self {
        Self {
            by_key: true,
            ..Self::new(title, items)
        }
    }

    /// The window title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Whether typing chooses by key instead of filtering.
    #[must_use]
    pub const fn is_menu(&self) -> bool {
        self.by_key
    }

    /// What has been typed.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// The position of the highlighted item among the [`Picker::visible`] ones.
    #[must_use]
    pub const fn selected(&self) -> usize {
        self.selected
    }

    /// How many choices there are without the filter.
    #[must_use]
    pub const fn total(&self) -> usize {
        self.items.len()
    }

    /// The items that match what was typed, best matches first.
    #[must_use]
    pub fn visible(&self) -> Vec<&Item> {
        let needle = self.filter.to_lowercase();
        let mut found: Vec<(u8, &Item)> = self
            .items
            .iter()
            .filter_map(|item| rank(&needle, item).map(|rank| (rank, item)))
            .collect();
        // Stable, so equally good matches keep the order they were given in.
        found.sort_by_key(|(rank, _)| *rank);
        found.into_iter().map(|(_, item)| item).collect()
    }

    fn move_by(&mut self, down: bool) {
        let last = self.visible().len().saturating_sub(1);
        self.selected = if down {
            if self.selected >= last {
                0
            } else {
                self.selected.saturating_add(1)
            }
        } else {
            self.selected.checked_sub(1).unwrap_or(last)
        };
    }

    fn choose(&self) -> PickerKey {
        self.visible()
            .get(self.selected)
            .map_or(PickerKey::Handled, |item| {
                PickerKey::Chosen(item.choice.clone())
            })
    }

    /// Insert pasted text into the filter.
    pub fn paste(&mut self, text: &str) {
        if !self.by_key {
            self.filter
                .extend(text.chars().filter(|typed| !typed.is_control()));
            self.selected = 0;
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> PickerKey {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return PickerKey::Close,
            KeyCode::Enter => return self.choose(),
            KeyCode::Down | KeyCode::Tab => self.move_by(true),
            KeyCode::Up | KeyCode::BackTab => self.move_by(false),
            KeyCode::Char('n') if control => self.move_by(true),
            KeyCode::Char('p') if control => self.move_by(false),
            KeyCode::Char('u') if control => {
                self.filter.clear();
                self.selected = 0;
            }
            KeyCode::Char(_) if control => {}
            code if self.by_key => {
                // An item's own key wins over moving with j and k and closing with q.
                if let Some(item) = self.items.iter().find(|item| item.key == Some(code)) {
                    return PickerKey::Chosen(item.choice.clone());
                }
                match code {
                    KeyCode::Char('j') => self.move_by(true),
                    KeyCode::Char('k') => self.move_by(false),
                    KeyCode::Char('q' | 'm') | KeyCode::Backspace => return PickerKey::Close,
                    _ => {}
                }
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.selected = 0;
            }
            KeyCode::Char(typed) => {
                self.filter.push(typed);
                self.selected = 0;
            }
            _ => {}
        }
        PickerKey::Handled
    }
}

/// How well `item` matches (lower is better), or `None` when a typed word is nowhere in it.
fn rank(needle: &str, item: &Item) -> Option<u8> {
    let label = item.label.to_lowercase();
    let note = item.note.to_lowercase();
    if needle
        .split_whitespace()
        .any(|word| !label.contains(word) && !note.contains(word))
    {
        return None;
    }
    let first = needle.trim();
    Some(if label.starts_with(first) {
        0
    } else if label
        .split(|letter: char| !letter.is_alphanumeric())
        .any(|word| word.starts_with(first))
    {
        1
    } else {
        2
    })
}

/// How a key is written in menus and hints.
#[must_use]
pub fn key_name(code: KeyCode) -> String {
    match code {
        KeyCode::Char(' ') => "Space".to_owned(),
        KeyCode::Char(typed) => typed.to_string(),
        KeyCode::Enter => "Enter".to_owned(),
        KeyCode::Backspace => "Backspace".to_owned(),
        KeyCode::F(number) => format!("F{number}"),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::{Choice, Item, Picker, PickerKey};
    use crate::page::Page;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn typed(picker: &mut Picker, text: &str) {
        for letter in text.chars() {
            picker.handle_key(key(KeyCode::Char(letter)));
        }
    }

    fn pages() -> Picker {
        Picker::new(
            "Go to",
            vec![
                Item::new("Containers", "page", Choice::Page(Page::Containers)),
                Item::new(
                    "Run a container",
                    "action",
                    Choice::Press(KeyCode::Char('n')),
                ),
                Item::new("Networks", "page", Choice::Page(Page::Networks)),
            ],
        )
    }

    #[test]
    fn typing_filters_and_ranks_and_enter_chooses() {
        let mut picker = pages();
        typed(&mut picker, "cont");
        let labels: Vec<&str> = picker.visible().iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["Containers", "Run a container"], "best first");
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(
            picker.handle_key(key(KeyCode::Enter)),
            PickerKey::Chosen(Choice::Press(KeyCode::Char('n')))
        );
        typed(&mut picker, " page");
        assert_eq!(picker.visible().len(), 1, "every word has to match");
        typed(&mut picker, "zzz");
        assert_eq!(
            picker.handle_key(key(KeyCode::Enter)),
            PickerKey::Handled,
            "nothing to choose"
        );
        assert_eq!(picker.handle_key(key(KeyCode::Esc)), PickerKey::Close);
    }

    #[test]
    fn the_selection_wraps_around() {
        let mut picker = pages();
        picker.handle_key(key(KeyCode::Up));
        assert_eq!(picker.selected(), 2, "up from the first");
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(picker.selected(), 0, "down from the last");
    }

    #[test]
    fn a_menu_chooses_by_key_and_keeps_moving_keys() {
        let press = |code| Choice::Press(KeyCode::Char(code));
        let item = |code, label: &str| Item {
            key: Some(KeyCode::Char(code)),
            ..Item::new(label, "", press(code))
        };
        let mut menu = Picker::menu("web", vec![item('s', "Start"), item('x', "Stop")]);
        menu.handle_key(key(KeyCode::Char('j')));
        assert_eq!(
            menu.handle_key(key(KeyCode::Enter)),
            PickerKey::Chosen(press('x')),
            "j moves down"
        );
        assert_eq!(
            menu.handle_key(key(KeyCode::Char('s'))),
            PickerKey::Chosen(press('s')),
            "its key"
        );
        assert_eq!(menu.handle_key(key(KeyCode::Char('q'))), PickerKey::Close);
    }
}
