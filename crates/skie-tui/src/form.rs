//! A small form: a list of text and toggle fields, one of them focused.
//!
//! Pure state, like the list pages: key presses go in, field values come out. What the fields
//! mean is up to [`crate::forms`].

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// What a field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Free text.
    Text,
    /// On or off.
    Toggle,
}

/// One row of a form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// How [`Form::text`] and [`Form::is_on`] find it.
    pub id: &'static str,
    /// What the user sees in front of the value.
    pub label: &'static str,
    /// A short example or explanation shown beside an empty text field.
    pub hint: &'static str,
    /// Text or toggle.
    pub kind: FieldKind,
    /// The text (text fields only).
    pub text: String,
    /// The state (toggles only).
    pub on: bool,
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
        }
    }

    /// A toggle that starts as `on`.
    #[must_use]
    pub const fn toggle(id: &'static str, label: &'static str, on: bool) -> Self {
        Self {
            id,
            label,
            hint: "",
            kind: FieldKind::Toggle,
            text: String::new(),
            on,
        }
    }

    /// The same field with its text preset.
    #[must_use]
    pub fn with_text(mut self, text: &str) -> Self {
        text.clone_into(&mut self.text);
        self
    }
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

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> FormKey {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return FormKey::Cancel,
            KeyCode::Enter => return FormKey::Submit,
            KeyCode::Tab | KeyCode::Down => self.move_focus(true),
            KeyCode::BackTab | KeyCode::Up => self.move_focus(false),
            KeyCode::Char('u') if control => {
                if let Some(field) = self.focused().filter(|field| field.kind == FieldKind::Text) {
                    field.text.clear();
                }
            }
            KeyCode::Backspace => {
                if let Some(field) = self.focused().filter(|field| field.kind == FieldKind::Text) {
                    field.text.pop();
                }
            }
            KeyCode::Char(typed) if !control => {
                if let Some(field) = self.focused() {
                    match field.kind {
                        FieldKind::Text => field.text.push(typed),
                        FieldKind::Toggle if typed == ' ' => field.on = !field.on,
                        FieldKind::Toggle => {}
                    }
                }
            }
            KeyCode::Left | KeyCode::Right => {
                if let Some(field) = self
                    .focused()
                    .filter(|field| field.kind == FieldKind::Toggle)
                {
                    field.on = !field.on;
                }
            }
            _ => {}
        }
        FormKey::Handled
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
}
