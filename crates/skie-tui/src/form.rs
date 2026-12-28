//! A small form: a list of fields, one of them focused.
//!
//! Pure state, like the list pages: key presses go in, field values come out. What the fields
//! mean is up to [`crate::forms`].

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// What a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Free text.
    Text,
    /// Text that is a file or folder on this computer; `→` at its end completes it.
    Path,
    /// Text that is shown as dots.
    Hidden,
    /// On or off.
    Toggle,
    /// One of a few values, which are in [`Field::text`].
    Choice(&'static [&'static str]),
}

impl FieldKind {
    /// Whether the field is typed into.
    #[must_use]
    pub const fn is_typed(self) -> bool {
        matches!(self, Self::Text | Self::Path | Self::Hidden)
    }
}

/// One row of a form.
#[derive(Clone, PartialEq, Eq)]
pub struct Field {
    /// How [`Form::text`] and [`Form::is_on`] find it.
    pub id: &'static str,
    /// What the user sees in front of the value.
    pub label: &'static str,
    /// A short example or explanation shown beside an empty text field.
    pub hint: &'static str,
    /// Text, toggle or choice.
    pub kind: FieldKind,
    /// The text, or the chosen value (not for toggles).
    pub text: String,
    /// The state (toggles only).
    pub on: bool,
    /// Where typing goes, counted in characters from the start of the text.
    pub cursor: usize,
}

impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let text = if self.kind == FieldKind::Hidden {
            "(hidden)"
        } else {
            &self.text
        };
        f.debug_struct("Field")
            .field("id", &self.id)
            .field("text", &text)
            .field("on", &self.on)
            .finish_non_exhaustive()
    }
}

impl Field {
    /// An empty text field.
    #[must_use]
    pub const fn text(id: &'static str, label: &'static str, hint: &'static str) -> Self {
        Self {
            id,
            label,
            hint,
            kind: FieldKind::Text,
            text: String::new(),
            on: false,
            cursor: 0,
        }
    }

    /// An empty field for a file or folder on this computer.
    #[must_use]
    pub const fn path(id: &'static str, label: &'static str, hint: &'static str) -> Self {
        let mut field = Self::text(id, label, hint);
        field.kind = FieldKind::Path;
        field
    }

    /// An empty text field that does not show what is typed.
    #[must_use]
    pub const fn hidden(id: &'static str, label: &'static str, hint: &'static str) -> Self {
        let mut field = Self::text(id, label, hint);
        field.kind = FieldKind::Hidden;
        field
    }

    /// A toggle that starts as `on`.
    #[must_use]
    pub const fn toggle(id: &'static str, label: &'static str, on: bool) -> Self {
        let mut field = Self::text(id, label, "");
        field.kind = FieldKind::Toggle;
        field.on = on;
        field
    }

    /// A choice between `options`, starting with the first.
    #[must_use]
    pub fn choice(id: &'static str, label: &'static str, options: &'static [&'static str]) -> Self {
        let mut field = Self::text(id, label, "");
        field.kind = FieldKind::Choice(options);
        field.with_text(options.first().copied().unwrap_or_default())
    }

    /// The same field with its text preset.
    #[must_use]
    pub fn with_text(mut self, text: &str) -> Self {
        text.clone_into(&mut self.text);
        self.cursor = self.text.chars().count();
        self
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// The byte position of the cursor.
    fn at(&self) -> usize {
        self.text
            .char_indices()
            .nth(self.cursor)
            .map_or(self.text.len(), |(at, _)| at)
    }

    fn insert(&mut self, typed: char) {
        self.text.insert(self.at(), typed);
        self.cursor = self.cursor.saturating_add(1);
    }

    /// Remove the character under the cursor.
    fn delete(&mut self) {
        if self.cursor < self.len() {
            self.text.remove(self.at());
        }
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor = self.cursor.saturating_sub(1);
            self.delete();
        }
    }

    /// Remove the word before the cursor, and the spaces after it.
    fn delete_word(&mut self) {
        let before = |field: &Self| {
            field
                .cursor
                .checked_sub(1)
                .and_then(|at| field.text.chars().nth(at))
        };
        while before(self).is_some_and(char::is_whitespace) {
            self.backspace();
        }
        while before(self).is_some_and(|letter| !letter.is_whitespace()) {
            self.backspace();
        }
    }

    /// Step through the values of a choice.
    fn cycle(&mut self, forward: bool) {
        let FieldKind::Choice(options) = self.kind else {
            return;
        };
        let now = options
            .iter()
            .position(|option| *option == self.text)
            .unwrap_or(0);
        let last = options.len().saturating_sub(1);
        let next = if forward {
            if now >= last {
                0
            } else {
                now.saturating_add(1)
            }
        } else {
            now.checked_sub(1).unwrap_or(last)
        };
        if let Some(option) = options.get(next) {
            (*option).clone_into(&mut self.text);
        }
    }

    /// `←`/`→`: move in text, change anything else. At the end of a path, `→` completes it.
    fn sideways(&mut self, forward: bool) {
        match self.kind {
            FieldKind::Toggle => self.on = !self.on,
            FieldKind::Choice(_) => self.cycle(forward),
            FieldKind::Path if forward && self.cursor >= self.len() => {
                if let Some(longer) = complete_path(&self.text) {
                    self.text = longer;
                    self.cursor = self.len();
                }
            }
            _ if forward => self.cursor = self.cursor.saturating_add(1).min(self.len()),
            _ => self.cursor = self.cursor.saturating_sub(1),
        }
    }
}

/// `~/x` as a path in the home directory; anything else as it is.
#[must_use]
pub fn expand_home(text: &str) -> PathBuf {
    let rest = match text.strip_prefix('~') {
        Some("") => Some(""),
        Some(rest) => rest.strip_prefix(['/', MAIN_SEPARATOR]),
        None => None,
    };
    match (rest, skie_podman::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(text),
    }
}

/// `text` with as much added as every file it could mean has in common; `None` if that is
/// nothing.
fn complete_path(text: &str) -> Option<String> {
    let split = text
        .rfind(['/', MAIN_SEPARATOR])
        .map_or(0, |at| at.saturating_add(1));
    let (folder, start) = text.split_at_checked(split)?;
    let place = if folder.is_empty() {
        PathBuf::from(".")
    } else {
        expand_home(folder)
    };
    let mut names: Vec<(String, bool)> = std::fs::read_dir(&place)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            // Hidden files only when asked for.
            let wanted =
                name.starts_with(start) && (start.starts_with('.') || !name.starts_with('.'));
            wanted.then(|| {
                let folder = Path::new(&entry.path()).is_dir();
                (name, folder)
            })
        })
        .collect();
    let (first, is_folder) = names.pop()?;
    if names.is_empty() {
        let end = if is_folder { "/" } else { "" };
        return Some(format!("{folder}{first}{end}")).filter(|longer| longer != text);
    }
    let mut common = first;
    for (name, _) in &names {
        common = common
            .chars()
            .zip(name.chars())
            .take_while(|(left, right)| left == right)
            .map(|(left, _)| left)
            .collect();
    }
    Some(format!("{folder}{common}")).filter(|longer| longer.len() > text.len())
}

/// What a key press in a form means for the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKey {
    /// Consumed.
    Handled,
    /// The user wants to submit.
    Submit,
    /// The user wants to leave without submitting.
    Cancel,
}

/// A titled list of fields with a focus and an optional error from the last submit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Form {
    title: String,
    submit: &'static str,
    fields: Vec<Field>,
    focus: usize,
    error: Option<String>,
}

impl Form {
    /// A form; `submit` names what Enter does ("Create", "Run").
    #[must_use]
    pub fn new(title: &str, submit: &'static str, fields: Vec<Field>) -> Self {
        Self {
            title: title.to_owned(),
            submit,
            fields,
            focus: 0,
            error: None,
        }
    }

    /// The same form with these fields instead.
    #[must_use]
    pub fn with_fields(mut self, fields: Vec<Field>) -> Self {
        self.fields = fields;
        self.focus = 0;
        self
    }

    /// The text of a field exactly as typed, for values where spaces count.
    #[must_use]
    pub fn raw(&self, id: &str) -> &str {
        self.fields
            .iter()
            .find(|field| field.id == id)
            .map_or("", |field| field.text.as_str())
    }

    /// The window title.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }

    /// What Enter does, for the key hints.
    #[must_use]
    pub const fn submit_label(&self) -> &'static str {
        self.submit
    }

    /// All fields in order.
    #[must_use]
    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    /// The index of the focused field.
    #[must_use]
    pub const fn focus(&self) -> usize {
        self.focus
    }

    /// Why the last submit was refused, if it was.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Show why a submit was refused.
    pub fn set_error(&mut self, error: String) {
        self.error = Some(error);
    }

    /// Fill in the field `id`, unless something is typed there already.
    pub fn fill_empty(&mut self, id: &str, text: &str) {
        if let Some(field) = self
            .fields
            .iter_mut()
            .find(|field| field.id == id && field.text.is_empty())
        {
            text.clone_into(&mut field.text);
            field.cursor = field.len();
        }
    }

    /// The text of the field `id`, trimmed; empty if there is no such field.
    #[must_use]
    pub fn text(&self, id: &str) -> &str {
        self.fields
            .iter()
            .find(|field| field.id == id)
            .map_or("", |field| field.text.trim())
    }

    /// Whether the toggle `id` is on; `false` if there is no such toggle.
    #[must_use]
    pub fn is_on(&self, id: &str) -> bool {
        self.fields
            .iter()
            .find(|field| field.id == id)
            .is_some_and(|field| field.on)
    }

    fn focused(&mut self) -> Option<&mut Field> {
        self.fields.get_mut(self.focus)
    }

    fn move_focus(&mut self, forward: bool) {
        let count = self.fields.len();
        if count == 0 {
            return;
        }
        let last = count.saturating_sub(1);
        self.focus = if !forward {
            self.focus.checked_sub(1).unwrap_or(last)
        } else if self.focus >= last {
            0
        } else {
            self.focus.saturating_add(1)
        };
    }

    /// Insert pasted text into the focused field; a line break becomes a space.
    pub fn paste(&mut self, text: &str) {
        if let Some(field) = self.focused().filter(|field| field.kind.is_typed()) {
            let text = text.trim_end_matches(['\r', '\n']).replace("\r\n", " ");
            for typed in text.chars() {
                match typed {
                    '\n' | '\t' => field.insert(' '),
                    typed if typed.is_control() => {}
                    typed => field.insert(typed),
                }
            }
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> FormKey {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return FormKey::Cancel,
            KeyCode::Enter => return FormKey::Submit,
            KeyCode::Tab | KeyCode::Down => self.move_focus(true),
            KeyCode::BackTab | KeyCode::Up => self.move_focus(false),
            code => {
                if let Some(field) = self.focused() {
                    field_key(field, code, control);
                }
            }
        }
        FormKey::Handled
    }
}

/// A key press that only concerns the focused field.
fn field_key(field: &mut Field, code: KeyCode, control: bool) {
    let typed = field.kind.is_typed();
    match code {
        KeyCode::Left => field.sideways(false),
        KeyCode::Right => field.sideways(true),
        KeyCode::Char(' ') if !typed => field.sideways(true),
        _ if !typed => {}
        KeyCode::Char('u') if control => {
            field.text.clear();
            field.cursor = 0;
        }
        KeyCode::Char('w') if control => field.delete_word(),
        KeyCode::Char('a') if control => field.cursor = 0,
        KeyCode::Char('e') if control => field.cursor = field.len(),
        KeyCode::Home => field.cursor = 0,
        KeyCode::End => field.cursor = field.len(),
        KeyCode::Backspace => field.backspace(),
        KeyCode::Delete => field.delete(),
        KeyCode::Char(letter) if !control => field.insert(letter),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::{Field, Form, FormKey};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn form() -> Form {
        Form::new(
            "Create thing",
            "Create",
            vec![
                Field::text("name", "Name", "e.g. data"),
                Field::toggle("dns", "DNS", true),
                Field::text("tag", "Tag", "").with_text("latest"),
            ],
        )
    }

    fn type_text(form: &mut Form, text: &str) {
        for typed in text.chars() {
            form.handle_key(key(KeyCode::Char(typed)));
        }
    }

    #[test]
    fn typing_edits_the_focused_text_field_only() {
        let mut form = form();
        type_text(&mut form, "db");
        form.handle_key(key(KeyCode::Backspace));
        type_text(&mut form, "x");
        assert_eq!(form.text("name"), "dx", "typed and backspaced");
        assert_eq!(form.text("tag"), "latest", "other fields untouched");
    }

    #[test]
    fn tab_and_arrows_move_focus_and_wrap() {
        let mut form = form();
        assert_eq!(form.focus(), 0, "starts on the first field");
        form.handle_key(key(KeyCode::Tab));
        form.handle_key(key(KeyCode::Down));
        assert_eq!(form.focus(), 2, "two steps forward");
        form.handle_key(key(KeyCode::Tab));
        assert_eq!(form.focus(), 0, "wraps forward");
        form.handle_key(key(KeyCode::BackTab));
        assert_eq!(form.focus(), 2, "wraps backward");
        form.handle_key(key(KeyCode::Up));
        assert_eq!(form.focus(), 1, "up moves back");
    }

    #[test]
    fn space_and_arrows_toggle_but_other_characters_do_not() {
        let mut form = form();
        form.handle_key(key(KeyCode::Tab));
        assert!(form.is_on("dns"), "starts on");
        form.handle_key(key(KeyCode::Char(' ')));
        assert!(!form.is_on("dns"), "space turns it off");
        form.handle_key(key(KeyCode::Right));
        assert!(form.is_on("dns"), "right toggles");
        form.handle_key(key(KeyCode::Char('x')));
        form.handle_key(key(KeyCode::Backspace));
        assert!(form.is_on("dns"), "typing does nothing to a toggle");
    }

    #[test]
    fn spaces_are_text_in_text_fields_and_arrows_do_not_move_the_cursor() {
        let mut form = form();
        type_text(&mut form, "a b");
        form.handle_key(key(KeyCode::Left));
        assert_eq!(form.text("name"), "a b", "space typed, left ignored");
        assert_eq!(form.focus(), 0, "left does not change the focus");
    }

    #[test]
    fn enter_submits_and_esc_cancels_from_any_field() {
        let mut form = form();
        form.handle_key(key(KeyCode::Tab));
        assert_eq!(
            form.handle_key(key(KeyCode::Enter)),
            FormKey::Submit,
            "enter"
        );
        assert_eq!(form.handle_key(key(KeyCode::Esc)), FormKey::Cancel, "esc");
    }

    #[test]
    fn ctrl_u_clears_a_text_field_and_control_characters_are_not_typed() {
        let mut form = form();
        type_text(&mut form, "abc");
        form.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
        assert_eq!(form.text("name"), "abc", "ctrl-x is not text");
        form.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(form.text("name"), "", "ctrl-u clears");
    }

    #[test]
    fn text_is_trimmed_and_unknown_fields_are_empty() {
        let mut form = form();
        type_text(&mut form, "  padded  ");
        assert_eq!(form.text("name"), "padded", "trimmed");
        assert_eq!(form.text("nope"), "", "unknown field");
        assert!(!form.is_on("nope"), "unknown toggle");
    }

    #[test]
    fn errors_are_kept_until_replaced() {
        let mut form = form();
        assert_eq!(form.error(), None, "none at first");
        form.set_error("name is required".to_owned());
        assert_eq!(form.error(), Some("name is required"), "shown");
    }

    #[test]
    fn a_form_without_fields_is_harmless() {
        let mut form = Form::new("Empty", "OK", Vec::new());
        for code in [
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Char('a'),
            KeyCode::Backspace,
            KeyCode::Left,
        ] {
            assert_eq!(form.handle_key(key(code)), FormKey::Handled, "{code:?}");
        }
    }

    fn typed(form: &mut Form, text: &str) {
        for letter in text.chars() {
            form.handle_key(key(KeyCode::Char(letter)));
        }
    }

    #[test]
    fn text_is_edited_at_the_cursor() {
        let mut form = Form::new("F", "Go", vec![Field::text("name", "Name", "")]);
        typed(&mut form, "héllo wrld");
        for _ in 0..3 {
            form.handle_key(key(KeyCode::Left));
        }
        typed(&mut form, "o");
        assert_eq!(form.text("name"), "héllo world", "inserted in the middle");
        form.handle_key(key(KeyCode::Home));
        form.handle_key(key(KeyCode::Delete));
        assert_eq!(form.text("name"), "éllo world", "deleted under the cursor");
        form.handle_key(key(KeyCode::End));
        form.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(form.text("name"), "éllo", "the last word");
        form.paste("a\nb\n");
        assert!(form.text("name").ends_with("a b"), "{}", form.text("name"));
    }

    #[test]
    fn a_choice_steps_through_its_values() {
        let mut form = Form::new("F", "Go", vec![Field::choice("on", "On", &["a", "b", "c"])]);
        assert_eq!(form.text("on"), "a", "the first");
        form.handle_key(key(KeyCode::Char(' ')));
        assert_eq!(form.text("on"), "b", "the next");
        form.handle_key(key(KeyCode::Left));
        form.handle_key(key(KeyCode::Left));
        assert_eq!(form.text("on"), "c", "wraps");
        typed(&mut form, "x");
        assert_eq!(form.text("on"), "c", "not typed into");
    }

    #[test]
    fn a_path_is_completed_as_far_as_it_is_clear() {
        let dir = tempfile::tempdir().expect("a folder");
        for name in ["report-1.txt", "report-2.txt", ".hidden"] {
            std::fs::write(dir.path().join(name), "").expect("a file");
        }
        std::fs::create_dir(dir.path().join("web")).expect("a folder in it");
        let start = format!("{}/", dir.path().display());
        let after = |text: &str| {
            let mut form = Form::new("F", "Go", vec![Field::path("at", "At", "")]);
            typed(&mut form, &format!("{start}{text}"));
            form.handle_key(key(KeyCode::Right));
            form.text("at").strip_prefix(&start).map(str::to_owned)
        };
        assert_eq!(after("r").as_deref(), Some("report-"), "the common part");
        assert_eq!(after("w").as_deref(), Some("web/"), "a folder");
        assert_eq!(after("report-1").as_deref(), Some("report-1.txt"), "a file");
        assert_eq!(after("zzz").as_deref(), Some("zzz"), "nothing like it");
        assert_eq!(after(".").as_deref(), Some(".hidden"), "when asked for");
    }

    #[test]
    fn hidden_text_stays_out_of_debug_output() {
        let field = Field::hidden("password", "Password", "").with_text("hunter2");
        assert!(!format!("{field:?}").contains("hunter2"));
    }
}
