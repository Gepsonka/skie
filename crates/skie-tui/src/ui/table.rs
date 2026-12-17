//! A filterable table with a selection and the shared remove/prompt popups, used by every list
//! page.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table, TableState};

use super::popup;
use crate::list::{ListState, Mode, Row as ListRow};

/// What differs between pages: the words, the columns, and how a row becomes cells.
pub(super) struct Spec<'a, T> {
    /// The page name in the border title (`Pods`).
    pub title: &'a str,
    /// What the rows are, lowercase and plural, for "No pods match the filter."
    pub noun: &'a str,
    /// Shown when there are no rows at all.
    pub empty: &'a str,
    /// Column headings.
    pub header: &'a [&'a str],
    /// Column widths, one per heading.
    pub widths: &'a [Constraint],
    /// The cells of one row.
    pub cells: &'a dyn Fn(&T) -> Vec<Cell<'static>>,
    /// The question asked before removing the row with this name.
    pub confirm: &'a dyn Fn(&str) -> String,
    /// The question asked before pruning everything unused, if the page can prune.
    pub prune: &'a str,
    /// The label in front of the text prompt, if the page has one.
    pub prompt: &'a str,
}

/// The state being drawn.
pub(super) struct Data<'a, T> {
    /// Prompt state.
    pub mode: &'a Mode,
    /// Filter text.
    pub filter: &'a str,
    /// The rows that passed the filter, in display order.
    pub rows: &'a [&'a T],
    /// The highlighted row.
    pub selected: Option<usize>,
    /// How many rows there are before filtering.
    pub total: usize,
}

/// Draw a page whose state is a plain [`ListState`].
pub(super) fn render_list<T: ListRow>(
    frame: &mut Frame<'_>,
    area: Rect,
    spec: &Spec<'_, T>,
    list: &ListState,
    all: &[T],
) {
    let rows = list.visible(all);
    let data = Data {
        mode: list.mode(),
        filter: list.filter(),
        selected: list.selected_index(&rows),
        rows: &rows,
        total: all.len(),
    };
    render(frame, area, spec, &data);
}

pub(super) fn render<T>(frame: &mut Frame<'_>, area: Rect, spec: &Spec<'_, T>, data: &Data<'_, T>) {
    let filter = match data.mode {
        Mode::Filtering => format!("/{}█ ", data.filter),
        _ if data.filter.is_empty() => String::new(),
        _ => format!("/{} ", data.filter),
    };
    let block = Block::bordered().title(format!(
        " {} ({}/{}) {filter}",
        spec.title,
        data.rows.len(),
        data.total
    ));

    if data.rows.is_empty() {
        let text = if data.total == 0 {
            spec.empty.to_owned()
        } else {
            format!("No {} match the filter.", spec.noun)
        };
        frame.render_widget(
            Paragraph::new(text)
                .alignment(Alignment::Center)
                .block(block),
            area,
        );
    } else {
        let header = Row::new(spec.header.iter().copied())
            .style(Style::new().add_modifier(Modifier::BOLD | Modifier::DIM));
        let body = data.rows.iter().map(|row| Row::new((spec.cells)(row)));
        let table = Table::new(body, spec.widths.iter().copied())
            .header(header)
            .block(block)
            .highlight_symbol("▶ ")
            .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED));
        let mut state = TableState::default().with_selected(data.selected);
        frame.render_stateful_widget(table, area, &mut state);
    }

    match data.mode {
        Mode::ConfirmPrune => popup(frame, area, spec.prune.to_owned(), Color::Red),
        Mode::ConfirmRemove { name, .. } => popup(frame, area, (spec.confirm)(name), Color::Red),
        Mode::Prompting(text) => {
            popup(frame, area, format!("{} {text}█", spec.prompt), Color::Cyan);
        }
        Mode::Browsing | Mode::Filtering => {}
    }
}
