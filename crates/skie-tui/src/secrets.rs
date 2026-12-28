//! The Secrets page. Podman never hands out a secret's value, so only its name is shown.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::Secret;
use skie_podman::models::parse_rfc3339;

use crate::engine::Command;
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, SortKey, dispatch};
use crate::ops::Op;

impl Row for Secret {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        self.name.to_lowercase().contains(needle)
    }

    fn sort_columns() -> &'static [&'static str] {
        &["name", "newest"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        if column == 1 {
            SortKey::Number(
                parse_rfc3339(&self.updated_at)
                    .unwrap_or(0)
                    .saturating_neg(),
            )
        } else {
            SortKey::Text(self.name.to_lowercase())
        }
    }
}

/// Handle one key press against the current secrets.
pub fn handle_key(list: &mut ListState, key: KeyEvent, all: &[Secret]) -> PageKey {
    dispatch(
        list,
        key,
        all,
        |name, _| Command::Op(Op::RemoveSecret { name }),
        None,
        own_key,
    )
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Secret]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::Secret { replace: None }),
        KeyCode::Char('e') => list.selected(all).map_or(PageKey::Handled, |secret| {
            PageKey::Form(FormKind::Secret {
                replace: Some(secret.name.clone()),
            })
        }),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        _ => PageKey::Ignored,
    }
}
