//! The container detail view: a tabbed, scrollable log or `inspect` viewer.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::detail::{Detail, Inspect, LogState, Tab};

pub(super) fn render(detail: &Detail, frame: &mut Frame<'_>, area: Rect) {
    let block = Block::bordered().title(title(detail));
    let inner = block.inner(area);
    // Scroll limits depend on how much fits; tell the state before it handles the next key.
    detail.note_viewport(usize::from(inner.height));
    let rows = usize::from(inner.height);

    let paragraph = match detail.tab() {
        Tab::Logs => {
            let mut lines: Vec<Line<'_>> = detail
                .visible_logs(rows)
                .into_iter()
                .map(Line::from)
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
        Tab::Inspect => match detail.inspect() {
            Inspect::Loading => Paragraph::new("Loading…").alignment(Alignment::Center),
            Inspect::Failed(error) => {
                Paragraph::new(Span::styled(error.clone(), Style::new().fg(Color::Red)))
            }
            Inspect::Ready(_) => Paragraph::new(
                detail
                    .visible_inspect(rows)
                    .into_iter()
                    .map(Line::from)
                    .collect::<Vec<_>>(),
            ),
        },
    };
    frame.render_widget(paragraph.block(block), area);
}

/// ` web · [Logs] Inspect · following `, or ` pod web · Inspect ` for resources without logs.
fn title(detail: &Detail) -> Line<'static> {
    let tab = |tab: Tab| {
        let title = if tab == Tab::Inspect {
            detail.inspect_label()
        } else {
            tab.title()
        };
        if tab == detail.tab() {
            Span::styled(
                format!("[{title}]"),
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )
        } else {
            Span::raw(title)
        }
    };
    // Only containers have logs, so for anything else the title names the kind and has one tab.
    let mut spans = if detail.has_logs() {
        vec![
            Span::raw(format!(" {} · ", detail.name())),
            tab(Tab::Logs),
            Span::raw(" "),
            tab(Tab::Inspect),
        ]
    } else {
        vec![
            Span::raw(format!(
                " {} {} · ",
                detail.resource().noun(),
                detail.name()
            )),
            tab(Tab::Inspect),
        ]
    };
    if detail.tab() == Tab::Logs {
        let state = match detail.log_state() {
            LogState::Streaming if detail.following() => " · following",
            LogState::Streaming => " · paused (G to follow)",
            LogState::Ended(None) => " · log ended",
            LogState::Ended(Some(_)) => " · log failed",
        };
        spans.push(Span::raw(state));
        if let LogState::Ended(Some(error)) = detail.log_state() {
            spans.push(Span::styled(
                format!(": {error}"),
                Style::new().fg(Color::Red),
            ));
        }
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

/// The key hint line for the detail view of `detail`.
pub(super) const fn help(detail: &Detail) -> &'static str {
    if detail.has_logs() {
        " j/k: scroll   PgUp/PgDn   g/G: top/bottom   f: follow   Tab: logs/inspect   q/Esc: back "
    } else {
        " j/k: scroll   PgUp/PgDn   g/G: top/bottom   q/Esc: back "
    }
}
