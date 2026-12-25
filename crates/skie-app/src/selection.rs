//! Selecting and copying part of a block of read-only text (container logs, inspect output, YAML).
//!
//! gpui draws text but has no notion of selecting it. Here a view that shows text one row per line
//! implements [`SelectableText`], draws its lines with [`row`] and wraps them in [`area`]:
//!
//! * drag to select, Shift-click to extend, double-click for a word, triple-click for a line;
//! * ⌘C / Ctrl+C (and Edit > Copy) copy the selection, ⌘A / Ctrl+A select everything.
//!
//! Positions are a line id and a byte offset into that line, so a selection stays on its text
//! while the view scrolls or new lines arrive.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui::{
    App, ClipboardItem, Div, Entity, FocusHandle, HighlightStyle, Hsla, KeyBinding, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, StyledText, TextLayout, canvas,
    div, point, prelude::*, px,
};
use gpui_component::input::{Copy, SelectAll};

use crate::theme;

const CONTEXT: &str = "SelectableText";

/// Binds copy and select all while selectable text has focus.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("secondary-c", Copy, Some(CONTEXT)),
        KeyBinding::new("secondary-a", SelectAll, Some(CONTEXT)),
    ]);
}

/// A place between two characters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    line: usize,
    /// Byte offset into the line.
    col: usize,
}

#[derive(Debug, Default)]
pub struct Selection {
    /// Where the selection started; `None` until the first click.
    anchor: Option<Position>,
    /// Where it ends, before or after the anchor.
    head: Position,
    dragging: bool,
}

impl Selection {
    /// The selected range in text order, or `None` when nothing is selected.
    fn range(&self) -> Option<(Position, Position)> {
        let anchor = self.anchor?;
        (anchor != self.head).then(|| (anchor.min(self.head), anchor.max(self.head)))
    }

    /// Whether the mouse button is down after a press on the text.
    pub const fn dragging(&self) -> bool {
        self.dragging
    }

    const fn select(&mut self, from: Position, to: Position) {
        self.anchor = Some(from);
        self.head = to;
    }

    /// The selected bytes of `text`, which is line `line`. Always on character boundaries, even
    /// if the text changed since it was selected.
    pub fn on_line(&self, line: usize, text: &str) -> Option<Range<usize>> {
        let (start, end) = self.range()?;
        if !(start.line..=end.line).contains(&line) {
            return None;
        }
        let from = if line == start.line { start.col } else { 0 };
        let to = if line == end.line {
            end.col
        } else {
            text.len()
        };
        let from = floor_boundary(text, from);
        Some(from..floor_boundary(text, to).max(from))
    }
}

/// The last character boundary of `text` at or before `ix`.
fn floor_boundary(text: &str, ix: usize) -> usize {
    let mut ix = ix.min(text.len());
    while !text.is_char_boundary(ix) {
        ix -= 1;
    }
    ix
}

/// The word around byte `col` of `text`: a run of letters, digits and the punctuation that names,
/// paths and image references are made of. Anything else is a word of one character.
fn word_at(text: &str, col: usize) -> Range<usize> {
    let is_word = |c: char| c.is_alphanumeric() || "_-./".contains(c);
    let col = floor_boundary(text, col);
    let (before, after) = text.split_at(col);
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| is_word(*c))
        .last()
        .map_or(col, |(ix, _)| ix);
    let end = col
        + after
            .char_indices()
            .find(|(_, c)| !is_word(*c))
            .map_or(after.len(), |(ix, _)| ix);
    if start == end {
        return col..col + after.chars().next().map_or(0, char::len_utf8);
    }
    start..end
}

/// A view that shows selectable text.
pub trait SelectableText: Sized + 'static {
    fn selection(&self) -> &Selection;
    fn selection_mut(&mut self) -> &mut Selection;
    /// The ids of the lines there are now. Ids never move to another line.
    fn line_ids(&self) -> Range<usize>;
    /// The text of these lines, which all exist.
    fn lines(&self, ids: Range<usize>) -> Vec<String>;
    /// Called while a drag changes the selection.
    fn on_drag(&mut self) {}
}

/// The selected text, or `None` when nothing (that still exists) is selected.
pub fn selected_text(view: &impl SelectableText) -> Option<String> {
    let (start, end) = view.selection().range()?;
    let all = view.line_ids();
    let ids = start.line.max(all.start)..(end.line + 1).min(all.end);
    if ids.is_empty() {
        return None;
    }
    let parts: Vec<String> = ids
        .clone()
        .zip(view.lines(ids))
        .filter_map(|(id, line)| {
            let range = view.selection().on_line(id, &line)?;
            line.get(range).map(str::to_owned)
        })
        .collect();
    Some(parts.join("\n"))
}

fn select_all(view: &mut impl SelectableText) {
    let ids = view.line_ids();
    let Some(last) = ids.clone().next_back() else {
        return;
    };
    let len = view.lines(last..last + 1).first().map_or(0, String::len);
    view.selection_mut().select(
        Position {
            line: ids.start,
            col: 0,
        },
        Position {
            line: last,
            col: len,
        },
    );
}

struct Row {
    id: usize,
    text: String,
    layout: TextLayout,
}

/// The rows on screen, top to bottom, for finding the text under the pointer. Make a new one for
/// every render: rows add themselves as they are laid out.
#[derive(Clone, Default)]
pub struct Rows(Rc<RefCell<Vec<Row>>>);

impl Rows {
    /// The position nearest to `at` and the text of its line.
    fn hit(&self, at: Point<Pixels>) -> Option<(Position, String)> {
        let rows = self.0.borrow();
        let row = rows
            .iter()
            .find(|r| at.y < r.layout.bounds().bottom())
            .or_else(|| rows.last())?;
        let bounds = row.layout.bounds();
        let col = if at.y < bounds.top() {
            0
        } else if at.y >= bounds.bottom() {
            row.text.len()
        } else {
            let offset = point(at.x - bounds.left(), at.y - bounds.top());
            let line = row.layout.line_layout_for_index(0)?;
            let (Ok(ix) | Err(ix)) =
                line.closest_index_for_position(offset, row.layout.line_height());
            floor_boundary(&row.text, ix)
        };
        Some((Position { line: row.id, col }, row.text.clone()))
    }
}

/// One line of text, with its selected part highlighted.
pub fn row(id: usize, text: String, selection: &Selection, color: Hsla, rows: &Rows) -> Div {
    // A blank line still needs a height, and something to highlight.
    let blank = text.is_empty();
    let shown = if blank { "\u{a0}".into() } else { text.clone() };
    let selected = selection
        .on_line(id, &text)
        .map(|range| if blank { 0..shown.len() } else { range })
        .filter(|range| !range.is_empty());
    let styled = StyledText::new(shown).with_highlights(selected.map(|range| {
        (
            range,
            HighlightStyle {
                background_color: Some(color),
                ..HighlightStyle::default()
            },
        )
    }));
    let layout = styled.layout().clone();
    let rows = rows.clone();
    div().child(styled).on_children_prepainted(move |_, _, _| {
        rows.0.borrow_mut().push(Row {
            id,
            text: text.clone(),
            layout: layout.clone(),
        });
    })
}

/// Makes `element`, which contains the [`row`]s in `rows`, react to the mouse and keyboard.
/// It becomes a tab stop, and must draw a 2px border, which shows the focus. `dragging` is
/// [`Selection::dragging`]; it is passed in because `view` may be the one being rendered, which
/// cannot be read.
pub fn area<V, E>(
    element: E,
    view: &Entity<V>,
    focus: &FocusHandle,
    rows: &Rows,
    dragging: bool,
) -> E
where
    V: SelectableText,
    E: InteractiveElement + ParentElement + Styled,
{
    let (on_down, on_copy, on_all) = (view.clone(), view.clone(), view.clone());
    let (down_rows, down_focus) = (rows.clone(), focus.clone());
    element
        .key_context(CONTEXT)
        .track_focus(&focus.clone().tab_index(0).tab_stop(true))
        .focus(|style| style.border_color(theme::focus()))
        .cursor_text()
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            let Some((at, line)) = down_rows.hit(ev.position) else {
                return;
            };
            window.focus(&down_focus);
            on_down.update(cx, |view, cx| {
                mouse_down(view.selection_mut(), ev, at, &line);
                cx.notify();
            });
        })
        .on_action(
            move |_: &Copy, _, cx| match selected_text(on_copy.read(cx)) {
                Some(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                None => cx.propagate(),
            },
        )
        .on_action(move |_: &SelectAll, _, cx| {
            on_all.update(cx, |view, cx| {
                select_all(view);
                cx.notify();
            });
        })
        .children(dragging.then(|| drag_tracker(view.clone(), rows.clone())))
}

fn mouse_down(selection: &mut Selection, ev: &MouseDownEvent, at: Position, line: &str) {
    let on_line = |col| Position { line: at.line, col };
    match ev.click_count {
        0 | 1 => {
            let anchor = selection.anchor.filter(|_| ev.modifiers.shift);
            selection.select(anchor.unwrap_or(at), at);
        }
        2 => {
            let word = word_at(line, at.col);
            selection.select(on_line(word.start), on_line(word.end));
        }
        _ => selection.select(on_line(0), on_line(line.len())),
    }
    // Not after a double-click: the slightest movement would replace the word.
    selection.dragging = ev.click_count <= 1;
}

/// Follows a drag, also outside the element, where its own mouse handlers no longer fire.
fn drag_tracker<V: SelectableText>(view: Entity<V>, rows: Rows) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            let up = view.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                if !phase.bubble() {
                    return;
                }
                let held = ev.pressed_button == Some(MouseButton::Left);
                let hit = rows.hit(ev.position).filter(|_| held);
                view.update(cx, |view, cx| {
                    let selection = view.selection_mut();
                    selection.dragging = held;
                    if let Some((at, _)) = hit
                        && selection.head != at
                    {
                        selection.head = at;
                        view.on_drag();
                    }
                    cx.notify();
                });
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, _, cx| {
                if phase.bubble() && ev.button == MouseButton::Left {
                    up.update(cx, |view, cx| {
                        view.selection_mut().dragging = false;
                        cx.notify();
                    });
                }
            });
        },
    )
    .absolute()
    .size(px(0.))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Text {
        first: usize,
        lines: Vec<&'static str>,
        selection: Selection,
    }

    impl SelectableText for Text {
        fn selection(&self) -> &Selection {
            &self.selection
        }
        fn selection_mut(&mut self) -> &mut Selection {
            &mut self.selection
        }
        fn line_ids(&self) -> Range<usize> {
            self.first..self.first + self.lines.len()
        }
        fn lines(&self, ids: Range<usize>) -> Vec<String> {
            ids.map(|id| self.lines[id - self.first].to_owned())
                .collect()
        }
    }

    fn text(first: usize, lines: &[&'static str]) -> Text {
        Text {
            first,
            lines: lines.to_vec(),
            selection: Selection::default(),
        }
    }

    const fn at(line: usize, col: usize) -> Position {
        Position { line, col }
    }

    #[test]
    fn copies_part_of_a_line_and_whole_lines_between() {
        let mut t = text(0, &["one two", "", "three"]);
        assert_eq!(selected_text(&t), None);
        t.selection.select(at(0, 4), at(0, 7));
        assert_eq!(selected_text(&t).unwrap(), "two");
        // Backwards works the same.
        t.selection.select(at(2, 2), at(0, 4));
        assert_eq!(selected_text(&t).unwrap(), "two\n\nth");
        // A click selects nothing.
        t.selection.select(at(1, 0), at(1, 0));
        assert_eq!(selected_text(&t), None);
    }

    #[test]
    fn select_all_covers_every_line() {
        let mut t = text(5, &["a", "b", "cd"]);
        select_all(&mut t);
        assert_eq!(selected_text(&t).unwrap(), "a\nb\ncd");
        let mut none = text(0, &[]);
        select_all(&mut none);
        assert_eq!(selected_text(&none), None);
    }

    #[test]
    fn lines_that_are_gone_are_left_out() {
        // Selected from line 1, but the log has since dropped everything before line 3.
        let mut t = text(3, &["three", "four"]);
        t.selection.select(at(1, 2), at(4, 2));
        assert_eq!(selected_text(&t).unwrap(), "three\nfo");
        t.selection.select(at(0, 0), at(2, 2));
        assert_eq!(selected_text(&t), None);
    }

    #[test]
    fn offsets_stay_on_character_boundaries() {
        let mut t = text(0, &["aé"]);
        // Offset 2 is inside the two-byte é, and 9 is past the end.
        t.selection.select(at(0, 0), at(0, 2));
        assert_eq!(selected_text(&t).unwrap(), "a");
        t.selection.select(at(0, 0), at(0, 9));
        assert_eq!(selected_text(&t).unwrap(), "aé");
    }

    #[test]
    fn words_include_the_punctuation_of_names_and_paths() {
        let line = r#""image": "docker.io/library/nginx","#;
        let word = |col| &line[word_at(line, col)];
        assert_eq!(word(3), "image");
        assert_eq!(word(1), "image");
        assert_eq!(word(6), "image");
        assert_eq!(word(15), "docker.io/library/nginx");
        assert_eq!(word(8), " ");
        assert_eq!(word_at("", 0), 0..0);
        assert_eq!(word_at("é", 2), 0..2);
    }
}
