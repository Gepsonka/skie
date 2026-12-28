//! A filterable table with a selection and the shared remove/prompt popups, used by every list
//! page.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Modifier, Style, Styled};
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState};

use super::popup;
use crate::list::{ListState, Mode, Row as ListRow};
use crate::theme;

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
struct Data<'a, T> {
    /// Prompt state.
    mode: &'a Mode,
    /// Filter text.
    filter: &'a str,
    /// The rows that passed the filter, in display order.
    rows: &'a [&'a T],
    /// The highlighted row.
    selected: Option<usize>,
    /// How many rows there are before filtering.
    total: usize,
    /// How many rows are marked.
    marked: usize,
    /// Whether the row at this position in `rows` is marked.
    is_marked: &'a dyn Fn(&T) -> bool,
    /// What the rows are sorted by, and whether the other way around, if it is not as usual.
    sorting: Option<(&'static str, bool)>,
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
        marked: list.marked_count(),
        is_marked: &|row| list.is_marked(&row.id()),
        sorting: list.sorting::<T>(),
    };
    render(frame, area, spec, &data);
}

fn render<T>(frame: &mut Frame<'_>, area: Rect, spec: &Spec<'_, T>, data: &Data<'_, T>) {
    let filter = match data.mode {
        Mode::Filtering => format!("/{}█ ", data.filter),
        _ if data.filter.is_empty() => String::new(),
        _ => format!("/{} ", data.filter),
    };
    let mut title = if data.rows.len() == data.total {
        format!(" {} ({}) ", spec.title, data.total)
    } else {
        format!(" {} ({}/{}) ", spec.title, data.rows.len(), data.total)
    };
    if data.marked > 0 {
        title = format!("{title}{} marked ", data.marked);
    }
    if let Some((column, descending)) = data.sorting {
        let arrow = if descending { "↓" } else { "↑" };
        title = format!("{title}by {column} {arrow} ");
    }
    title.push_str(&filter);
    let block = theme::panel().title(title);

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
        // Marks have a column of their own while there are any: color alone is not enough.
        let marks = usize::from(data.marked > 0);
        let header = Row::new(
            vec![""; marks]
                .into_iter()
                .chain(spec.header.iter().copied()),
        )
        .style(theme::quiet().add_modifier(Modifier::BOLD));
        let body = data.rows.iter().map(|row| {
            let (mark, style) = if (data.is_marked)(row) {
                let style = Style::new().fg(theme::peach()).add_modifier(Modifier::BOLD);
                ("✓", style)
            } else {
                ("", Style::new())
            };
            let mut cells: Vec<Cell<'static>> = (spec.cells)(row)
                .into_iter()
                .zip(spec.header)
                .map(|(cell, heading)| {
                    // What a cell says about itself, such as a state, goes first.
                    let own = Styled::style(&cell);
                    cell.style(theme::column(heading).patch(own))
                })
                .collect();
            if marks > 0 {
                cells.insert(0, Cell::from(mark));
            }
            Row::new(cells).style(style)
        });
        let widths = vec![Constraint::Length(1); marks]
            .into_iter()
            .chain(spec.widths.iter().copied());
        let table = Table::new(body, widths)
            .header(header)
            .block(block)
            .highlight_symbol("▶ ")
            .row_highlight_style(theme::selected());
        let mut state = TableState::default().with_selected(data.selected);
        frame.render_stateful_widget(table, area, &mut state);
    }

    match data.mode {
        Mode::ConfirmPrune => popup(frame, area, spec.prune.to_owned(), theme::red()),
        Mode::ConfirmRemove { name, .. } => popup(frame, area, (spec.confirm)(name), theme::red()),
        Mode::Prompting(text) => {
            popup(
                frame,
                area,
                format!("{} {text}█", spec.prompt),
                theme::accent_text(),
            );
        }
        Mode::ConfirmRemoveMarked(rows) => {
            let question = format!("Remove {} {}? (y/N)", rows.len(), spec.noun);
            popup(frame, area, question, theme::red());
        }
        Mode::Browsing | Mode::Filtering => {}
    }
}
