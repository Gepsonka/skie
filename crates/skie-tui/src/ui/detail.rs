//! The detail view: tabs of logs and other scrollable texts about one thing.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use super::paint;
use crate::describe;
use crate::detail::{Detail, Inspect, LogState, Tab};
use crate::engine::Resource;
use crate::theme;

pub(super) fn render(detail: &Detail, frame: &mut Frame<'_>, area: Rect) {
    let block = theme::panel().title(title(detail));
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
                    theme::quiet(),
                ));
            }
            Paragraph::new(lines)
        }
        _ => match detail.text() {
            Inspect::Loading => Paragraph::new("Loading…").alignment(Alignment::Center),
            Inspect::Failed(error) => Paragraph::new(error.as_str())
                .style(Style::new().fg(theme::red()))
                .wrap(Wrap { trim: false }),
            Inspect::Ready(_) => Paragraph::new(text(detail, rows)),
        },
    };
    frame.render_widget(paragraph.block(block), area);
}

/// The lines of a text tab, each in the colours of what it is.
fn text(detail: &Detail, rows: usize) -> Vec<Line<'_>> {
    let (needle, _) = detail.search();
    let lines = detail.visible_text(rows);
    let mut before = detail.line_above();
    let mut painted = Vec::with_capacity(lines.len());
    for line in lines {
        let starts = before.is_none_or(str::is_empty);
        painted.push(match detail.tab() {
            // What is found stands out more in a line without other colours.
            _ if !needle.is_empty() && line.to_lowercase().contains(&needle.to_lowercase()) => {
                marked(line, needle)
            }
            Tab::Inspect | Tab::Kube => paint::data(line),
            Tab::Checks if starts => Line::styled(line, theme::heading()),
            Tab::Checks => check(line),
            Tab::Summary if starts && !line.contains("  ") => Line::styled(line, theme::heading()),
            Tab::Summary => paint::labelled(line),
            // The names of the columns.
            Tab::Processes | Tab::History if before.is_none() => {
                Line::styled(line, theme::quiet().add_modifier(Modifier::BOLD))
            }
            Tab::Processes | Tab::History | Tab::Logs => Line::from(line),
        });
        before = Some(line);
    }
    painted
}

/// One thing an extension looked at in an image, in the colour of how it went.
fn check(line: &str) -> Line<'_> {
    let Some((mark, rest)) = line.split_once(' ') else {
        return Line::from(line);
    };
    let colour = match (mark, rest.trim_start()) {
        (describe::PASSED, _) => theme::green(),
        (describe::FAILED, what) if what.starts_with("low") || what.starts_with("medium") => {
            theme::amber()
        }
        (describe::FAILED, _) => theme::red(),
        _ => return Line::styled(line, theme::quiet()),
    };
    Line::from(vec![
        Span::styled(mark, Style::new().fg(colour)),
        Span::raw(" "),
        Span::raw(rest),
    ])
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
        spans.push(Span::styled(hit, theme::filled(theme::amber())));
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
    for tab in detail.tabs() {
        let title = detail.tab_title(*tab);
        spans.push(Span::raw(" "));
        spans.push(if *tab == detail.tab() {
            Span::styled(format!("[{title}]"), theme::heading())
        } else {
            Span::styled(title, theme::quiet())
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
            LogState::Ended(Some(_)) => Style::new().fg(theme::red()),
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
