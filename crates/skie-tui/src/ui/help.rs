//! The key reference overlay.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::help::sections;
use crate::info::{Lines, Look, Scroll};
use crate::page::Page;

/// Width of the key column.
const KEY_WIDTH: usize = 26;

pub(super) fn render(page: Page, scroll: &Scroll, frame: &mut Frame<'_>, area: Rect) {
    let block = Block::bordered().title(format!(" Keys · {} ", page.title()));
    let inner = block.inner(area);
    let width = usize::from(inner.width);
    let room = width.saturating_sub(KEY_WIDTH.saturating_add(3));
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (heading, entries) in sections(page) {
        if !lines.is_empty() {
            lines.push(Line::raw(""));
        }
        lines.push(Line::styled(
            heading,
            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
        ));
        for entry in entries {
            let mut what = Lines::default();
            what.push(Look::Plain, entry.what);
            let mut keys = entry.keys;
            for row in what.wrapped(room) {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {keys:<KEY_WIDTH$} "),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(row.text),
                ]));
                keys = "";
            }
        }
    }
    let height = usize::from(inner.height);
    let first = scroll.first_row(lines.len(), height);
    let shown: Vec<Line<'static>> = lines.into_iter().skip(first).take(height).collect();
    frame.render_widget(Paragraph::new(shown).block(block), area);
}

/// The key hint line while the overlay is open.
pub(super) const HELP: &str = " j/k: scroll   any other key: close help ";
