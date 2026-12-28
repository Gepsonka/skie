//! The detail view: tabs of logs and other scrollable texts about one thing.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::detail::{Detail, Inspect, LogState, Tab};
use crate::engine::Resource;

pub(super) fn render(detail: &Detail, frame: &mut Frame<'_>, area: Rect) {
    let block = Block::bordered().title(title(detail));
    let inner = block.inner(area);
    // Scroll limits depend on how much fits; tell the state before it handles the next key.
    detail.note_viewport(usize::from(inner.height));
    let rows = usize::from(inner.height);
    let (needle, _) = detail.search();

    let paragraph = match detail.tab() {
        Tab::Logs => {
            let mut lines: Vec<Line<'_>> = detail
                .visible_logs(rows)
                .into_iter()
                .map(|line| marked(line, needle))
                .collect();
            if lines.is_empty() {
                lines.push(Line::styled(
                    match detail.log_state() {
                        LogState::Streaming => "Waiting for output…",
                        LogState::Ended(_) => "No output.",
                    },
                    Style::new().add_modifier(Modifier::DIM),
                ));
            }
            Paragraph::new(lines)
        }
        _ => match detail.text() {
            Inspect::Loading => Paragraph::new("Loading…").alignment(Alignment::Center),
            Inspect::Failed(error) => {
                Paragraph::new(Span::styled(error.clone(), Style::new().fg(Color::Red)))
            }
            Inspect::Ready(_) => Paragraph::new(
                detail
                    .visible_text(rows)
                    .into_iter()
                    .map(|line| marked(line, needle))
                    .collect::<Vec<_>>(),
            ),
        },
    };
    frame.render_widget(paragraph.block(block), area);
}

/// The line with what is searched for highlighted.
fn marked<'a>(line: &'a str, needle: &str) -> Line<'a> {
    let lower = line.to_lowercase();
    // Lowercasing can change where characters are; then the line is shown without marks.
    if needle.is_empty() || lower.len() != line.len() {
        return Line::from(line);
    }
    let needle = needle.to_lowercase();
    let mut spans = Vec::new();
    let mut rest = line;
    let mut at = 0_usize;
    while let Some(found) = lower.get(at..).and_then(|left| left.find(&needle))
        && let Some((before, from)) = rest.split_at_checked(found)
        && let Some((hit, after)) = from.split_at_checked(needle.len())
    {
        spans.push(Span::raw(before));
        spans.push(Span::styled(
            hit,
            Style::new().fg(Color::Black).bg(Color::Yellow),
        ));
        rest = after;
        at = at.saturating_add(found).saturating_add(needle.len());
    }
    spans.push(Span::raw(rest));
    Line::from(spans)
}

/// ` container web · Summary [Logs] Processes … · following `.
fn title(detail: &Detail) -> Line<'static> {
    // What is from a cluster or a quadlet says what it is by its name.
    let noun = match detail.resource() {
        Resource::Kube => String::new(),
        resource => format!("{} ", resource.noun()),
    };
    let mut spans = vec![Span::raw(format!(" {noun}{} ·", detail.name()))];
    for tab in Tab::of(detail.resource()) {
        let title = detail.tab_title(*tab);
        spans.push(Span::raw(" "));
        spans.push(if *tab == detail.tab() {
            Span::styled(
                format!("[{title}]"),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(title)
        });
    }
    if detail.tab() == Tab::Logs {
        let state = match detail.log_state() {
            LogState::Streaming if detail.following() => " · following",
            LogState::Streaming => " · paused (G to follow)",
            LogState::Ended(None) => " · log ended",
            LogState::Ended(Some(_)) => " · failed",
        };
        let style = match detail.log_state() {
            LogState::Ended(Some(_)) => Style::new().fg(Color::Red),
            LogState::Streaming | LogState::Ended(None) => Style::new(),
        };
        spans.push(Span::styled(state, style));
    }
    if detail.tab() == Tab::Kube && detail.service() {
        spans.push(Span::raw(" · with a Service"));
    }
    let (needle, typing) = detail.search();
    if typing || !needle.is_empty() {
        let cursor = if typing { "█" } else { "" };
        spans.push(Span::raw(format!(" · /{needle}{cursor}")));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}
