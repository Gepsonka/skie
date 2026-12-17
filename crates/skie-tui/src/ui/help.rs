//! The key reference overlay.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::help::sections;
use crate::page::Page;

/// Width of the key column.
const KEY_WIDTH: usize = 26;

pub(super) fn render(page: Page, frame: &mut Frame<'_>, area: Rect) {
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
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:<KEY_WIDTH$}", entry.keys),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
                Span::raw(entry.what),
            ]));
        }
    }
    let block = Block::bordered().title(format!(" Keys · {} ", page.title()));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// The key hint line while the overlay is open.
pub(super) const HELP: &str = " any key: close help ";
