//! A VT100/xterm emulator: bytes from the container's TTY go in, a grid of coloured cells comes
//! out.
//!
//! This wraps `alacritty_terminal`'s `Term` and keeps everything GPUI-free so it can be
//! unit-tested with plain strings.

#![allow(
    clippy::indexing_slicing,
    reason = "the terminal grid is a flat `rows * cols` buffer indexed by row/column values already clamped to the grid size"
)]

use std::sync::{Arc, Mutex};

pub use alacritty_terminal::vte::ansi::Rgb;
use alacritty_terminal::{
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{Config, Term, TermMode, cell::Flags},
    vte::ansi::{Color, CursorShape, NamedColor, Processor},
};

const SCROLLBACK_LINES: usize = 10_000;

/// Colours used to resolve the 16 ANSI colours and the default foreground/background.
#[derive(Debug, Clone)]
pub struct Palette {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub selection: Rgb,
    /// Black, red, green, yellow, blue, magenta, cyan, white, then their bright variants.
    pub ansi: [Rgb; 16],
}

const fn rgb(hex: u32) -> Rgb {
    let [_, r, g, b] = hex.to_be_bytes();
    Rgb { r, g, b }
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            foreground: rgb(0x00d7_dae0),
            background: rgb(0x0014_161a),
            cursor: rgb(0x00d7_dae0),
            selection: rgb(0x003b_4a66),
            ansi: [
                rgb(0x001f_2329),
                rgb(0x00e0_6c75),
                rgb(0x0098_c379),
                rgb(0x00e5_c07b),
                rgb(0x0061_afef),
                rgb(0x00c6_78dd),
                rgb(0x0056_b6c2),
                rgb(0x00ab_b2bf),
                rgb(0x005c_6370),
                rgb(0x00ff_7b86),
                rgb(0x00b1_e18b),
                rgb(0x00f0_d197),
                rgb(0x007e_c2ff),
                rgb(0x00db_8cf2),
                rgb(0x006f_d0dd),
                rgb(0x00ff_ffff),
            ],
        }
    }
}

impl Palette {
    /// The default ANSI colours with a custom foreground/background (`0xRRGGBB`), so the
    /// terminal can match the host app's theme.
    #[must_use]
    pub fn themed(foreground: u32, background: u32) -> Self {
        Self {
            foreground: rgb(foreground),
            background: rgb(background),
            cursor: rgb(foreground),
            ..Self::default()
        }
    }

    /// Resolves a terminal colour to RGB. `bold` brightens the eight base colours.
    fn resolve(&self, color: Color, bold: bool) -> Rgb {
        match color {
            Color::Spec(c) => c,
            Color::Indexed(i) => self.indexed(i, bold),
            Color::Named(n) => match n {
                NamedColor::Foreground | NamedColor::BrightForeground => self.foreground,
                NamedColor::Background => self.background,
                NamedColor::Cursor => self.cursor,
                NamedColor::DimForeground => dim(self.foreground),
                n => {
                    let i = n as usize;
                    match u8::try_from(i) {
                        Ok(idx) if idx < 16 => self.indexed(idx, bold),
                        // Dim variants of the eight base colours.
                        _ if i >= NamedColor::DimBlack as usize => {
                            dim(self.ansi[i - NamedColor::DimBlack as usize])
                        }
                        _ => self.foreground,
                    }
                }
            },
        }
    }

    fn indexed(&self, i: u8, bold: bool) -> Rgb {
        match i {
            0..=7 => self.ansi[(i + if bold { 8 } else { 0 }) as usize],
            8..=15 => self.ansi[i as usize],
            16..=231 => {
                let i = i - 16;
                let level = |n: u8| if n == 0 { 0 } else { 55 + n * 40 };
                Rgb {
                    r: level(i / 36),
                    g: level((i / 6) % 6),
                    b: level(i % 6),
                }
            }
            232..=255 => {
                let v = 8 + (i - 232) * 10;
                Rgb { r: v, g: v, b: v }
            }
        }
    }

    /// Looks up a colour by the index used in OSC 4/10/11 queries.
    fn by_index(&self, i: usize) -> Rgb {
        if let Ok(i) = u8::try_from(i) {
            return self.indexed(i, false);
        }
        match i {
            257 => self.background,
            258 => self.cursor,
            // 256 is the foreground; anything unknown falls back to it too.
            _ => self.foreground,
        }
    }
}

fn dim(c: Rgb) -> Rgb {
    // Two thirds of a `u8` always fits back into a `u8`.
    let f = |v: u8| u8::try_from(u16::from(v) * 2 / 3).unwrap_or(u8::MAX);
    Rgb {
        r: f(c.r),
        g: f(c.g),
        b: f(c.b),
    }
}

/// One rendered cell of the visible screen, with colours already resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    /// The right half of a double-width character; draw nothing.
    pub spacer: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cursor {
    Block,
    Underline,
    Beam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPos {
    pub col: usize,
    pub row: usize,
    pub shape: Cursor,
}

/// The visible screen, row-major (`cells[row * cols + col]`).
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<Cell>,
    pub cursor: Option<CursorPos>,
    /// How many lines the view is scrolled back from the live screen.
    pub display_offset: usize,
}

impl Snapshot {
    #[must_use]
    pub fn row_text(&self, row: usize) -> String {
        self.cells[row * self.cols..(row + 1) * self.cols]
            .iter()
            .filter(|c| !c.spacer)
            .map(|c| c.ch)
            .collect::<String>()
            .trim_end()
            .to_owned()
    }
}

/// Terminal modes the input layer needs to know about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modes {
    /// DECCKM: arrows/home/end send `ESC O x` instead of `ESC [ x`.
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub alt_screen: bool,
    /// Alternate-scroll: the wheel sends arrow keys while the alternate screen is active.
    pub alternate_scroll: bool,
}

#[derive(Clone)]
struct Listener {
    replies: Arc<Mutex<Vec<u8>>>,
    palette: Arc<Palette>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        let reply = match event {
            // Answers to queries such as `ESC [ 6 n` (cursor position) from the shell.
            Event::PtyWrite(text) => text,
            Event::ColorRequest(index, format) => format(self.palette.by_index(index)),
            _ => return,
        };
        self.replies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(reply.as_bytes());
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct Emulator {
    term: Term<Listener>,
    parser: Processor,
    replies: Arc<Mutex<Vec<u8>>>,
    palette: Arc<Palette>,
}

impl Emulator {
    #[must_use]
    pub fn new(cols: usize, rows: usize, palette: Palette) -> Self {
        let replies = Arc::new(Mutex::new(Vec::new()));
        let palette = Arc::new(palette);
        let config = Config {
            scrolling_history: SCROLLBACK_LINES,
            ..Config::default()
        };
        let listener = Listener {
            replies: Arc::clone(&replies),
            palette: Arc::clone(&palette),
        };
        let size = Size {
            cols: cols.max(2),
            rows: rows.max(1),
        };
        Self {
            term: Term::new(config, &size, listener),
            parser: Processor::new(),
            replies,
            palette,
        }
    }

    #[must_use]
    pub fn palette(&self) -> &Palette {
        &self.palette
    }

    #[must_use]
    pub fn cols(&self) -> usize {
        self.term.columns()
    }

    #[must_use]
    pub fn rows(&self) -> usize {
        self.term.screen_lines()
    }

    /// Feeds bytes from the container. Returns bytes the terminal wants sent back to it
    /// (answers to device-status and colour queries).
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.advance(&mut self.term, bytes);
        std::mem::take(
            &mut *self
                .replies
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if cols != self.cols() || rows != self.rows() {
            self.term.resize(Size { cols, rows });
        }
    }

    #[must_use]
    pub fn modes(&self) -> Modes {
        let m = self.term.mode();
        Modes {
            app_cursor: m.contains(TermMode::APP_CURSOR),
            bracketed_paste: m.contains(TermMode::BRACKETED_PASTE),
            alt_screen: m.contains(TermMode::ALT_SCREEN),
            alternate_scroll: m.contains(TermMode::ALTERNATE_SCROLL),
        }
    }

    /// Scrolls the viewport through history; positive moves towards older output.
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    #[must_use]
    pub fn display_offset(&self) -> usize {
        self.term.grid().display_offset()
    }

    #[must_use]
    pub fn history_size(&self) -> usize {
        self.term.history_size()
    }

    fn point(&self, col: usize, row: usize) -> Point {
        let col = col.min(self.cols().saturating_sub(1));
        let row = row.min(self.rows().saturating_sub(1));
        let row = i32::try_from(row).unwrap_or(i32::MAX);
        let offset = i32::try_from(self.display_offset()).unwrap_or(i32::MAX);
        Point::new(Line(row.saturating_sub(offset)), Column(col))
    }

    /// Starts a selection at a screen cell; `right_half` says which half of the cell was hit.
    pub fn start_selection(&mut self, col: usize, row: usize, right_half: bool) {
        let p = self.point(col, row);
        let side = if right_half { Side::Right } else { Side::Left };
        self.term.selection = Some(Selection::new(SelectionType::Simple, p, side));
    }

    pub fn update_selection(&mut self, col: usize, row: usize, right_half: bool) {
        let p = self.point(col, row);
        let side = if right_half { Side::Right } else { Side::Left };
        if let Some(sel) = &mut self.term.selection {
            sel.update(p, side);
        }
    }

    pub const fn clear_selection(&mut self) {
        self.term.selection = None;
    }

    #[must_use]
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let (cols, rows) = (self.cols(), self.rows());
        let content = self.term.renderable_content();
        let display_offset = content.display_offset;
        let offset = i32::try_from(display_offset).unwrap_or(i32::MAX);
        let selection = content.selection;
        let p = &self.palette;
        let blank = Cell {
            ch: ' ',
            fg: p.foreground,
            bg: p.background,
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            spacer: false,
        };
        let mut cells = vec![blank; cols * rows];
        for indexed in content.display_iter {
            let col = indexed.point.column.0;
            let Ok(row) = usize::try_from(indexed.point.line.0 + offset) else {
                continue;
            };
            if row >= rows || col >= cols {
                continue;
            }
            let cell = indexed.cell;
            let flags = cell.flags;
            let bold = flags.intersects(Flags::BOLD);
            let mut fg = p.resolve(cell.fg, bold);
            let mut bg = p.resolve(cell.bg, false);
            if flags.contains(Flags::DIM) {
                fg = dim(fg);
            }
            if flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if selection.is_some_and(|s| s.contains(indexed.point)) {
                bg = p.selection;
            }
            cells[row * cols + col] = Cell {
                ch: if flags.contains(Flags::HIDDEN) {
                    ' '
                } else {
                    cell.c
                },
                fg,
                bg,
                bold,
                italic: flags.intersects(Flags::ITALIC),
                underline: flags.intersects(Flags::ALL_UNDERLINES),
                strikeout: flags.contains(Flags::STRIKEOUT),
                spacer: flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER),
            };
        }
        let cursor = (content.mode.contains(TermMode::SHOW_CURSOR)
            && content.cursor.shape != CursorShape::Hidden)
            .then(|| {
                let row = usize::try_from(content.cursor.point.line.0 + offset).ok()?;
                (row < rows).then_some(CursorPos {
                    col: content.cursor.point.column.0.min(cols.saturating_sub(1)),
                    row,
                    shape: match content.cursor.shape {
                        CursorShape::Underline => Cursor::Underline,
                        CursorShape::Beam => Cursor::Beam,
                        _ => Cursor::Block,
                    },
                })
            })
            .flatten();
        Snapshot {
            cols,
            rows,
            cells,
            cursor,
            display_offset,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emu(cols: usize, rows: usize) -> Emulator {
        Emulator::new(cols, rows, Palette::default())
    }

    fn screen(e: &Emulator) -> Vec<String> {
        let s = e.snapshot();
        (0..s.rows).map(|r| s.row_text(r)).collect()
    }

    #[test]
    fn plain_text_and_newlines() {
        let mut e = emu(20, 4);
        e.feed(b"hello\r\nworld");
        assert_eq!(screen(&e), ["hello", "world", "", ""]);
        let cursor = e.snapshot().cursor.unwrap();
        assert_eq!((cursor.col, cursor.row), (5, 1));
    }

    #[test]
    fn sgr_colours_resolve_through_the_palette() {
        let mut e = emu(20, 2);
        e.feed(b"\x1b[31mred\x1b[0m \x1b[1;32mbold\x1b[0m \x1b[38;5;196mx\x1b[38;2;1;2;3my");
        let s = e.snapshot();
        let p = Palette::default();
        assert_eq!(s.cells[0].fg, p.ansi[1]);
        assert_eq!(s.cells[3].fg, p.foreground, "reset restores the default");
        // Bold green is promoted to the bright variant.
        assert_eq!(s.cells[4].fg, p.ansi[10]);
        assert!(s.cells[4].bold);
        // 256-colour index 196 is pure red in the 6x6x6 cube.
        assert_eq!(s.cells[9].fg, Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(s.cells[10].fg, Rgb { r: 1, g: 2, b: 3 });
    }

    #[test]
    fn inverse_swaps_colours() {
        let mut e = emu(10, 1);
        e.feed(b"\x1b[7mx");
        let c = e.snapshot().cells[0];
        let p = Palette::default();
        assert_eq!((c.fg, c.bg), (p.background, p.foreground));
    }

    #[test]
    fn cursor_movement_and_erase() {
        let mut e = emu(10, 3);
        e.feed(b"abc\x1b[2;1Hxyz\x1b[1;2H\x1b[K");
        assert_eq!(screen(&e), ["a", "xyz", ""]);
        e.feed(b"\x1b[2J");
        assert_eq!(screen(&e), ["", "", ""]);
    }

    #[test]
    fn answers_cursor_position_queries() {
        let mut e = emu(20, 5);
        e.feed(b"\r\n\r\nab");
        assert_eq!(e.feed(b"\x1b[6n"), b"\x1b[3;3R");
    }

    #[test]
    fn answers_colour_queries() {
        let mut e = emu(20, 5);
        let reply = String::from_utf8(e.feed(b"\x1b]11;?\x07")).unwrap();
        assert!(reply.starts_with("\x1b]11;rgb:"), "{reply:?}");
    }

    #[test]
    fn scrollback_and_viewport_scrolling() {
        let mut e = emu(10, 3);
        for i in 0..10 {
            e.feed(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(screen(&e), ["line8", "line9", ""]);
        assert!(e.history_size() >= 7);
        e.scroll(2);
        assert_eq!(e.display_offset(), 2);
        assert_eq!(screen(&e), ["line6", "line7", "line8"]);
        // The cursor is below the viewport while scrolled back.
        assert!(e.snapshot().cursor.is_none());
        e.scroll_to_bottom();
        assert_eq!(screen(&e), ["line8", "line9", ""]);
    }

    #[test]
    fn resize_keeps_content_and_changes_dimensions() {
        let mut e = emu(10, 3);
        e.feed(b"abc");
        e.resize(30, 6);
        let s = e.snapshot();
        assert_eq!((s.cols, s.rows), (30, 6));
        assert_eq!(s.row_text(0), "abc");
    }

    #[test]
    fn tracks_input_relevant_modes() {
        let mut e = emu(10, 3);
        // Alternate-scroll is on by default in xterm-compatible terminals.
        assert_eq!(
            e.modes(),
            Modes {
                alternate_scroll: true,
                ..Modes::default()
            }
        );
        e.feed(b"\x1b[?1h\x1b[?2004h");
        assert!(e.modes().app_cursor && e.modes().bracketed_paste);
        e.feed(b"\x1b[?1049h");
        assert!(e.modes().alt_screen);
        e.feed(b"\x1b[?1l\x1b[?2004l\x1b[?1049l");
        assert!(!e.modes().app_cursor);
        assert!(!e.modes().alt_screen);
    }

    #[test]
    fn selection_yields_text() {
        let mut e = emu(20, 3);
        e.feed(b"hello world\r\nsecond line");
        e.start_selection(6, 0, false);
        e.update_selection(10, 0, true);
        assert_eq!(e.selection_text().as_deref(), Some("world"));
        assert_eq!(e.snapshot().cells[7].bg, e.palette().selection);
        e.clear_selection();
        assert_eq!(e.selection_text(), None);
    }

    #[test]
    fn wide_characters_mark_a_spacer() {
        let mut e = emu(10, 1);
        e.feed("漢a".as_bytes());
        let s = e.snapshot();
        assert_eq!(s.cells[0].ch, '漢');
        assert!(s.cells[1].spacer);
        assert_eq!(s.cells[2].ch, 'a');
        assert_eq!(s.row_text(0), "漢a");
    }

    #[test]
    fn partial_utf8_and_escape_sequences_span_feeds() {
        let mut e = emu(10, 1);
        let bytes = "é\x1b[31mr".as_bytes();
        for b in bytes {
            e.feed(std::slice::from_ref(b));
        }
        let s = e.snapshot();
        assert_eq!(s.cells[0].ch, 'é');
        assert_eq!(s.cells[1].fg, Palette::default().ansi[1]);
    }
}
