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
        FieldKind::Text if field.text.is_empty() && !focused => Span::styled(
            clip_start(field.hint, value_width),
            Style::new().add_modifier(Modifier::DIM),
        ),
        FieldKind::Text => {
            let cursor = if focused { "█" } else { "" };
            Span::raw(format!(
                "{}{cursor}",
                clip_end(&field.text, value_width.saturating_sub(1))
            ))
        }
    };
    let hint = if focused && field.kind == FieldKind::Text && field.text.is_empty() {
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

/// The last `width` characters of `text`, so the end being typed stays visible.
fn clip_end(text: &str, width: usize) -> String {
    let count = text.chars().count();
    text.chars().skip(count.saturating_sub(width)).collect()
}

/// The key hint line for `form`.
pub(super) fn help(form: &Form) -> String {
    format!(
        " Tab/↓ next   Shift-Tab/↑ back   Space: toggle   Ctrl-U: clear   Enter: {}   Esc: cancel ",
        form.submit_label().to_lowercase()
    )
}

#[cfg(test)]
mod tests {
    use super::{clip_end, clip_start};

    #[test]
    fn clipping_keeps_the_right_end_and_respects_characters() {
        assert_eq!(clip_start("abcdef", 3), "abc", "start");
        assert_eq!(clip_end("abcdef", 3), "def", "end");
        assert_eq!(clip_end("ab", 5), "ab", "short text unchanged");
        assert_eq!(
            clip_end("héllo✓", 2),
            "o✓",
            "multi-byte characters count as one"
        );
        assert_eq!(clip_end("abc", 0), "", "zero width");
    }
}
