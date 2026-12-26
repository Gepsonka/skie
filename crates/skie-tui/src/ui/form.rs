//! A form: one line per field, the focused one highlighted, errors in red.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::form::{Field, FieldKind, Form};

/// Width reserved for the label column.
const LABEL_WIDTH: usize = 24;

pub(super) fn render(form: &Form, frame: &mut Frame<'_>, area: Rect) {
    let block = Block::bordered().title(format!(" {} ", form.title()));
    let inner = block.inner(area);
    let rows = usize::from(inner.height);
    let error_rows = usize::from(form.error().is_some());
    // Rows left for fields once the error line (if any) has its place at the bottom.
    let field_rows = rows.saturating_sub(error_rows).max(1);
    // Scroll just far enough that the focused field is the last visible one.
    let first = form.focus().saturating_add(1).saturating_sub(field_rows);
    let value_width = usize::from(inner.width).saturating_sub(LABEL_WIDTH.saturating_add(4));

    let mut lines: Vec<Line<'_>> = form
        .fields()
        .iter()
        .enumerate()
        .skip(first)
        .take(field_rows)
        .map(|(index, field)| field_line(field, index == form.focus(), value_width))
        .collect();
    if let Some(error) = form.error() {
        // Pad so the error sits on the last row even when the fields do not fill the box.
        while lines.len() < field_rows {
            lines.push(Line::raw(""));
        }
        lines.push(Line::styled(error.to_owned(), Style::new().fg(Color::Red)));
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn field_line(field: &Field, focused: bool, value_width: usize) -> Line<'static> {
    let marker = if focused { "▶ " } else { "  " };
    let label_style = if focused {
        Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    };
    let label = Span::styled(
        format!("{marker}{:<LABEL_WIDTH$}", field.label),
        label_style,
    );
    let value = match field.kind {
        FieldKind::Toggle => Span::raw(if field.on { "[x]" } else { "[ ]" }),
        FieldKind::Choice(_) => Span::raw(format!("‹ {} ›", field.text)),
        FieldKind::Text | FieldKind::Path | FieldKind::Hidden
            if field.text.is_empty() && !focused =>
        {
            Span::styled(
                clip_start(field.hint, value_width),
                Style::new().add_modifier(Modifier::DIM),
            )
        }
        FieldKind::Text | FieldKind::Path | FieldKind::Hidden => {
            let shown = if field.kind == FieldKind::Hidden {
                "•".repeat(field.text.chars().count())
            } else {
                field.text.clone()
            };
            if focused {
                let (before, at, after) = around(&shown, field.cursor, value_width);
                return Line::from(vec![
                    label,
                    Span::raw(before),
                    Span::styled(at, Style::new().add_modifier(Modifier::REVERSED)),
                    if field.text.is_empty() {
                        Span::styled(
                            format!(" {}", clip_start(field.hint, value_width.saturating_sub(2))),
                            Style::new().add_modifier(Modifier::DIM),
                        )
                    } else {
                        Span::raw(after)
                    },
                ]);
            }
            Span::raw(clip_start(&shown, value_width))
        }
    };
    let hint = if focused && !field.kind.is_typed() && !field.hint.is_empty() {
        Span::styled(
            format!(" {}", clip_start(field.hint, value_width.saturating_sub(1))),
            Style::new().add_modifier(Modifier::DIM),
        )
    } else {
        Span::raw("")
    };
    Line::from(vec![label, value, hint])
}

/// The first `width` characters of `text`.
fn clip_start(text: &str, width: usize) -> String {
    text.chars().take(width).collect()
}

/// The part of `text` that fits in `width` with the character at `cursor` in it: what is before
/// it, the character itself (a space at the end), and what is after.
fn around(text: &str, cursor: usize, width: usize) -> (String, String, String) {
    let first = cursor.saturating_add(1).saturating_sub(width.max(1));
    let mut shown = text.chars().skip(first).take(width.max(1));
    let before = shown.by_ref().take(cursor.saturating_sub(first)).collect();
    let at = shown.next().unwrap_or(' ').to_string();
    (before, at, shown.collect())
}

/// The key hint line for `form`.
pub(super) fn help(form: &Form) -> String {
    format!(
        " Enter: {}   Tab/↓ next   Shift-Tab/↑ back   Space: change   → complete   Esc: cancel ",
        form.submit_label().to_lowercase()
    )
}

#[cfg(test)]
mod tests {
    use super::{around, clip_start};

    #[test]
    fn the_cursor_stays_visible_and_characters_count_once() {
        assert_eq!(clip_start("abcdef", 3), "abc", "start");
        let parts = |text, cursor, width| {
            let (before, at, after) = around(text, cursor, width);
            format!("{before}[{at}]{after}")
        };
        assert_eq!(parts("ab", 2, 5), "ab[ ]", "at the end");
        assert_eq!(parts("abcdef", 6, 3), "ef[ ]", "a long text ends in view");
        assert_eq!(parts("abcdef", 0, 3), "[a]bc", "and starts in view");
        assert_eq!(parts("héllo✓", 5, 9), "héllo[✓]", "multi-byte");
        assert_eq!(parts("abc", 1, 0), "[b]", "no room at all");
    }
}
