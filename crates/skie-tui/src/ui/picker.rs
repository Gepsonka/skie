//! Menus, the command palette and other choices, drawn over the page.

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::picker::{Item, Picker, key_name};
use crate::theme;

/// The most rows and columns it takes.
const MAX_ROWS: usize = 24;
const MAX_WIDTH: u16 = 90;

pub(super) fn render(picker: &Picker, frame: &mut Frame<'_>, area: Rect) {
    let items = picker.visible();
    let filter_rows = usize::from(!picker.is_menu());
    // Typing narrows the list; the box keeps its place while it does.
    let wanted = picker
        .total()
        .clamp(1, MAX_ROWS)
        .saturating_add(filter_rows);
    let height = u16::try_from(wanted.saturating_add(2)).unwrap_or(u16::MAX);
    let [row] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    let [place] = Layout::horizontal([Constraint::Length(MAX_WIDTH.min(area.width))])
        .flex(Flex::Center)
        .areas(row);
    let block = theme::panel()
        .title(format!(" {} ", picker.title()))
        .border_style(Style::new().fg(theme::accent_text()));
    let inner = block.inner(place);
    let room = usize::from(inner.height).saturating_sub(filter_rows);
    // Scroll just far enough that the highlighted item is in view.
    let first = picker
        .selected()
        .saturating_add(1)
        .saturating_sub(room.max(1));

    let mut lines: Vec<Line<'_>> = Vec::new();
    if !picker.is_menu() {
        lines.push(Line::from(vec![
            Span::styled("› ", Style::new().fg(theme::accent_text())),
            Span::raw(format!("{}█", picker.filter())),
        ]));
    }
    if items.is_empty() {
        lines.push(Line::styled("  Nothing matches.", dim()));
    }
    for (index, item) in items.iter().enumerate().skip(first).take(room) {
        lines.push(line(item, picker, index == picker.selected(), inner.width));
    }
    frame.render_widget(Clear, place);
    frame.render_widget(Paragraph::new(lines).block(block), place);
}

fn dim() -> Style {
    theme::quiet()
}

fn line<'a>(item: &'a Item, picker: &Picker, selected: bool, width: u16) -> Line<'a> {
    let mut spans = vec![Span::raw(if selected { "▶ " } else { "  " })];
    if picker.is_menu() {
        spans.push(Span::styled(
            format!("{:<6}", item.key.map(key_name).unwrap_or_default()),
            theme::heading(),
        ));
    }
    spans.push(Span::raw(item.label.as_str()));
    let used: usize = spans.iter().map(Span::width).sum();
    let room = usize::from(width).saturating_sub(used.saturating_add(2));
    if !item.note.is_empty() && room > 0 {
        let note: String = item.note.chars().take(room).collect();
        spans.push(Span::styled(format!("  {note}"), dim()));
    }
    if selected {
        // The whole row is marked, not only its text.
        let used: usize = spans.iter().map(Span::width).sum();
        spans.push(Span::raw(
            " ".repeat(usize::from(width).saturating_sub(used)),
        ));
    }
    let line = Line::from(spans);
    if selected {
        line.style(theme::selected())
    } else {
        line
    }
}

/// The key hint line while `picker` is open.
pub(super) const fn help(picker: &Picker) -> &'static str {
    if picker.is_menu() {
        " a key or Enter: do it   j/k: move   Esc: close "
    } else {
        " type to narrow it down   ↓/↑: move   Enter: choose   Esc: close "
    }
}
