//! The GPUI side: an entity owning the emulator and session, and an element that paints the grid.

#![allow(
    clippy::indexing_slicing,
    reason = "paints the terminal grid: every index is a row/column inside the snapshot being drawn"
)]

use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver};
use gpui::{
    App, BorderStyle, Bounds, ClipboardItem, Context, Edges, Element, ElementId, Entity,
    FocusHandle, Focusable, Font, FontFeatures, FontStyle, FontWeight, GlobalElementId, Hsla,
    InspectorElementId, InteractiveElement as _, IntoElement, KeyDownEvent, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render,
    ScrollWheelEvent, SharedString, StrikethroughStyle, Style, Styled as _, Task, TextRun,
    UnderlineStyle, Window, div, fill, outline, point, px, relative, size,
};
use skie_podman::Client;

use crate::{
    emulator::{Cell, Cursor, Emulator, Palette, Rgb, Snapshot},
    keys,
    session::{Program, Session, SessionEvent},
};

const FONT_FAMILY: &str = crate::MONO_FONT;
const FONT_SIZE: f32 = 12.5;
const PADDING: f32 = 8.0;

/// A grid dimension as `u16`, the type the TTY size uses; grids never get anywhere near that big.
fn grid_u16(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

/// A cell count or index as `f32`, for pixel maths. Goes through `u16` (see [`grid_u16`]) so the
/// conversion is lossless.
fn cells_f32(n: usize) -> f32 {
    f32::from(grid_u16(n))
}

/// How many whole cells of size `cell` fit in `len` pixels.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "flooring a pixel quotient to a cell count is the point; `as` saturates, and \
              callers clamp the result to the grid"
)]
fn whole_cells(len: f32, cell: f32) -> usize {
    (len / cell) as usize
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Waiting for the first layout so the session can start at the right size.
    Idle,
    Connecting,
    Running,
    Closed,
}

/// What a terminal shows.
#[derive(Clone)]
pub enum Source {
    /// A new shell in the container with this id.
    Shell(Client, String),
    /// The main process of the container with this id, which must have a TTY.
    Main(Client, String),
    /// A program on this computer that opens a shell somewhere, like `kubectl exec`.
    Program(Program),
}

impl Source {
    /// Blocks until there is a connection.
    fn open(
        &self,
        cols: u16,
        rows: u16,
    ) -> Result<(Session, UnboundedReceiver<SessionEvent>), String> {
        let (failed, session) = match self {
            Self::Shell(client, container) => (
                "could not start a shell",
                Session::start(client, container, cols, rows).map_err(|e| e.to_string()),
            ),
            Self::Main(client, container) => (
                "could not attach",
                Session::attach(client, container, cols, rows).map_err(|e| e.to_string()),
            ),
            Self::Program(program) => (
                "could not start a shell",
                Session::program(program, cols, rows),
            ),
        };
        session.map_err(|e| format!("{failed}: {e}"))
    }
}

/// A terminal inside a running container.
pub struct TerminalView {
    source: Source,
    emu: Emulator,
    session: Option<Session>,
    state: State,
    focus: FocusHandle,
    wants_focus: bool,
    /// Cell and grid geometry from the last paint, for mouse hit-testing.
    cell: (Pixels, Pixels),
    origin: Point<Pixels>,
    scroll_remainder: f32,
    selecting: bool,
    #[allow(dead_code, reason = "held only to keep the session task alive")]
    session_task: Option<Task<()>>,
}

impl TerminalView {
    #[must_use]
    pub fn new(source: Source, palette: Palette, cx: &Context<'_, Self>) -> Self {
        Self {
            source,
            emu: Emulator::new(80, 24, palette),
            session: None,
            state: State::Idle,
            focus: cx.focus_handle(),
            wants_focus: true,
            cell: (px(8.), px(16.)),
            origin: point(px(0.), px(0.)),
            scroll_remainder: 0.0,
            selecting: false,
            session_task: None,
        }
    }

    /// The visible screen as text, one line per row with trailing blanks trimmed. For tests and
    /// accessibility tooling; the view paints from the same grid.
    #[must_use]
    pub fn screen_text(&self) -> String {
        let snapshot = self.emu.snapshot();
        (0..self.emu.rows())
            .map(|row| snapshot.row_text(row))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Whether the shell session has ended (or never could start).
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.state == State::Closed
    }

    /// Called from paint whenever the available pixels imply a grid size.
    fn on_grid_size(&mut self, cols: usize, rows: usize, cx: &mut Context<'_, Self>) {
        let resized = cols != self.emu.cols() || rows != self.emu.rows();
        if resized {
            self.emu.resize(cols, rows);
            if let Some(session) = &self.session {
                session.resize(grid_u16(cols), grid_u16(rows));
            }
        }
        if self.state == State::Idle {
            self.connect(cx);
        }
        if resized {
            cx.notify();
        }
    }

    fn connect(&mut self, cx: &Context<'_, Self>) {
        self.state = State::Connecting;
        let (cols, rows) = (grid_u16(self.emu.cols()), grid_u16(self.emu.rows()));
        let source = self.source.clone();
        self.session_task = Some(cx.spawn(async move |this, cx| {
            let started = cx
                .background_executor()
                .spawn(async move { source.open(cols, rows) })
                .await;
            let (session, mut events) = match started {
                Ok(pair) => pair,
                Err(e) => {
                    this.update(cx, |this, cx| {
                        this.print_status(&e, true);
                        this.state = State::Closed;
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            if this
                .update(cx, |this, cx| {
                    this.session = Some(session);
                    this.state = State::Running;
                    // The window may have been resized while connecting.
                    if let Some(s) = &this.session {
                        s.resize(grid_u16(this.emu.cols()), grid_u16(this.emu.rows()));
                    }
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            while let Some(first) = events.next().await {
                // Drain whatever else is already queued so a burst costs a single repaint.
                let mut batch = vec![first];
                while let Ok(next) = events.try_recv() {
                    batch.push(next);
                }
                let alive = this.update(cx, |this, cx| {
                    for event in batch {
                        this.on_event(event);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
            }
        }));
    }

    fn on_event(&mut self, event: SessionEvent) {
        match event {
            SessionEvent::Output(bytes) => {
                let reply = self.emu.feed(&bytes);
                if !reply.is_empty()
                    && let Some(s) = &self.session
                {
                    s.write(reply);
                }
            }
            SessionEvent::Replay(bytes) => {
                self.emu.feed(&bytes);
            }
            SessionEvent::Closed(code) => {
                self.session = None;
                self.state = State::Closed;
                let text = match (&self.source, code) {
                    (Source::Main(..), None) => "connection closed".to_owned(),
                    (Source::Main(..), Some(c)) => {
                        format!("the main process ended (exit code {c})")
                    }
                    (_, Some(0) | None) => "session closed".to_owned(),
                    (_, Some(c)) => format!("session closed (exit code {c})"),
                };
                self.print_status(&text, false);
            }
        }
    }

    /// Writes a dimmed (or red, for errors) status line into the screen itself.
    fn print_status(&mut self, text: &str, error: bool) {
        let colour = if error { "31" } else { "2" };
        let msg = format!("\r\n\x1b[{colour}m[{text} — press Enter to reconnect]\x1b[0m\r\n");
        self.emu.feed(msg.as_bytes());
        self.emu.scroll_to_bottom();
    }

    fn reconnect(&mut self, cx: &Context<'_, Self>) {
        self.session = None;
        self.connect(cx);
    }

    fn send(&self, bytes: Vec<u8>) {
        if let Some(s) = &self.session {
            s.write(bytes);
        }
    }

    /// Copies the selected text, if any, to the clipboard.
    pub fn copy(&self, cx: &Context<'_, Self>) {
        if let Some(text) = self.emu.selection_text() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Sends the clipboard's text to the process.
    pub fn paste(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
            let bytes = keys::paste_bytes(&text, self.emu.modes());
            self.emu.scroll_to_bottom();
            self.send(bytes);
            cx.notify();
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<'_, Self>) {
        let ks = &ev.keystroke;
        if ks.modifiers.platform && !ks.modifiers.control && !ks.modifiers.alt {
            match ks.key.as_str() {
                "c" => self.copy(cx),
                "v" => self.paste(cx),
                "k" => {
                    // Clear screen and scrollback, like Terminal.app.
                    self.emu.feed(b"\x1b[3J\x1b[H\x1b[2J");
                    self.send(b"\x0c".to_vec());
                    cx.notify();
                }
                _ => {}
            }
            return;
        }
        if self.state == State::Closed {
            if ks.key == "enter" {
                self.reconnect(cx);
                cx.notify();
            }
            return;
        }
        if let Some(bytes) = keys::encode(ks, self.emu.modes()) {
            self.emu.clear_selection();
            self.emu.scroll_to_bottom();
            self.send(bytes);
            cx.notify();
        }
    }

    /// Maps a window position to `(col, row, right_half_of_cell)`.
    fn cell_at(&self, pos: Point<Pixels>) -> (usize, usize, bool) {
        let (w, h) = self.cell;
        let x = f32::from(pos.x - self.origin.x).max(0.0);
        let y = f32::from(pos.y - self.origin.y).max(0.0);
        let (cw, ch) = (f32::from(w), f32::from(h));
        let col = whole_cells(x, cw);
        let row = whole_cells(y, ch);
        (
            col.min(self.emu.cols() - 1),
            row.min(self.emu.rows() - 1),
            (x % cw) > cw / 2.0,
        )
    }

    fn on_scroll(&mut self, ev: &ScrollWheelEvent, cx: &mut Context<'_, Self>) {
        let line_height = self.cell.1;
        let dy = f32::from(ev.delta.pixel_delta(line_height).y) / f32::from(line_height);
        self.scroll_remainder += dy;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the whole-line part of a scroll delta; `as` saturates on absurd values"
        )]
        let lines = self.scroll_remainder.trunc() as i32;
        if lines == 0 {
            return;
        }
        // Keep the fractional part for the next event (`fract` is `self - self.trunc()`).
        self.scroll_remainder = self.scroll_remainder.fract();
        let modes = self.emu.modes();
        if modes.alt_screen && modes.alternate_scroll {
            // Full-screen programs (less, vim) have no scrollback: translate to arrow keys.
            let arrow = match (lines > 0, modes.app_cursor) {
                (true, true) => &b"\x1bOA"[..],
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            self.send(arrow.repeat(lines.unsigned_abs() as usize));
        } else {
            self.emu.scroll(lines);
        }
        cx.notify();
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if std::mem::take(&mut self.wants_focus) {
            window.focus(&self.focus);
        }
        let bg = to_hsla(self.emu.palette().background);
        div()
            .id("terminal")
            .size_full()
            .overflow_hidden()
            .rounded_lg()
            .p(px(PADDING))
            .bg(bg)
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                this.on_key(ev, cx);
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus);
                    let (col, row, right) = this.cell_at(ev.position);
                    this.emu.clear_selection();
                    this.emu.start_selection(col, row, right);
                    this.selecting = true;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _: &MouseDownEvent, _, cx| this.paste(cx)),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.selecting && ev.dragging() {
                    let (col, row, right) = this.cell_at(ev.position);
                    this.emu.update_selection(col, row, right);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.selecting = false;
                    // A plain click leaves an empty selection behind: drop it.
                    if this.emu.selection_text().is_none() {
                        this.emu.clear_selection();
                        cx.notify();
                    }
                }),
            )
            .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                this.on_scroll(ev, cx);
                cx.stop_propagation();
            }))
            .child(TerminalElement {
                view: cx.entity(),
                focus: self.focus.clone(),
            })
    }
}

fn to_hsla(c: Rgb) -> Hsla {
    gpui::rgb((u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b)).into()
}

fn font(bold: bool, italic: bool) -> Font {
    Font {
        family: SharedString::new_static(FONT_FAMILY),
        features: FontFeatures::default(),
        fallbacks: None,
        weight: if bold {
            FontWeight::BOLD
        } else {
            FontWeight::NORMAL
        },
        style: if italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        },
    }
}

struct TerminalElement {
    view: Entity<TerminalView>,
    focus: FocusHandle,
}

struct Prepaint {
    snapshot: Snapshot,
    cell_w: Pixels,
    cell_h: Pixels,
    origin: Point<Pixels>,
    focused: bool,
}

impl IntoElement for TerminalElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            size: size(relative(1.).into(), relative(1.).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        (): &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let font_size = px(FONT_SIZE);
        let text_system = std::sync::Arc::clone(window.text_system());
        let font_id = text_system.resolve_font(&font(false, false));
        let cell_w = text_system
            .advance(font_id, font_size, 'm')
            .map_or(px(7.5), |s| s.width);
        let cell_h = (font_size * 1.32).round();
        let cols = whole_cells(f32::from(bounds.size.width), f32::from(cell_w)).max(2);
        let rows = whole_cells(f32::from(bounds.size.height), f32::from(cell_h)).max(1);
        let origin = bounds.origin;
        self.view.update(cx, |view, cx| {
            view.cell = (cell_w, cell_h);
            view.origin = origin;
            view.on_grid_size(cols, rows, cx);
        });
        Prepaint {
            snapshot: self.view.read(cx).emu.snapshot(),
            cell_w,
            cell_h,
            origin,
            focused: self.focus.is_focused(window),
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        (): &mut (),
        prepaint: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let palette = self.view.read(cx).emu.palette().clone();
        let default_bg = palette.background;
        let font_size = px(FONT_SIZE);
        let (cw, ch) = (prepaint.cell_w, prepaint.cell_h);
        let snap = &mut prepaint.snapshot;

        // A focused block cursor is drawn as an inverted cell; otherwise as an outline below.
        if let Some(cur) = snap.cursor
            && prepaint.focused
            && cur.shape == Cursor::Block
        {
            let cell = &mut snap.cells[cur.row * snap.cols + cur.col];
            cell.bg = palette.cursor;
            cell.fg = default_bg;
        }

        for row in 0..snap.rows {
            let y = prepaint.origin.y + ch * cells_f32(row);
            let cells = &snap.cells[row * snap.cols..(row + 1) * snap.cols];

            // Backgrounds: merge runs of equal colour into one quad.
            let mut col = 0;
            while col < cells.len() {
                let bg = cells[col].bg;
                let start = col;
                while col < cells.len() && cells[col].bg == bg {
                    col += 1;
                }
                if bg != default_bg {
                    let b = Bounds {
                        origin: point(prepaint.origin.x + cw * cells_f32(start), y),
                        size: size(cw * cells_f32(col - start), ch),
                    };
                    window.paint_quad(fill(b, to_hsla(bg)));
                }
            }

            // Text: runs of narrow cells share one shaped line; wide characters stand alone so
            // they keep their two-cell footprint.
            let mut col = 0;
            while col < cells.len() {
                if cells[col].spacer {
                    col += 1;
                    continue;
                }
                let wide = cells.get(col + 1).is_some_and(|c| c.spacer);
                let start = col;
                let mut text = String::new();
                let mut runs: Vec<TextRun> = Vec::new();
                if wide {
                    push_cell(&mut text, &mut runs, cells[col]);
                    col += 2;
                } else {
                    while col < cells.len()
                        && !cells[col].spacer
                        && !cells.get(col + 1).is_some_and(|c| c.spacer)
                    {
                        push_cell(&mut text, &mut runs, cells[col]);
                        col += 1;
                    }
                }
                if text.chars().all(|c| c == ' ') && runs.iter().all(|r| r.underline.is_none()) {
                    continue;
                }
                let shaped = window.text_system().shape_line(
                    text.into(),
                    font_size,
                    &runs,
                    Some(if wide { cw * 2.0 } else { cw }),
                );
                let _ = shaped.paint(
                    point(prepaint.origin.x + cw * cells_f32(start), y),
                    ch,
                    window,
                    cx,
                );
            }
        }

        if let Some(cur) = snap.cursor {
            let b = Bounds {
                origin: point(
                    prepaint.origin.x + cw * cells_f32(cur.col),
                    prepaint.origin.y + ch * cells_f32(cur.row),
                ),
                size: size(cw, ch),
            };
            let color = to_hsla(palette.cursor);
            match (cur.shape, prepaint.focused) {
                (Cursor::Block, false) => {
                    // gpui's `outline` is 1px; Skie draws every outline at 2px.
                    let mut ring = outline(b, color, BorderStyle::Solid);
                    ring.border_widths = Edges::all(px(2.));
                    window.paint_quad(ring);
                }
                (Cursor::Block, true) => {}
                (Cursor::Underline, _) => window.paint_quad(fill(
                    Bounds {
                        origin: point(b.origin.x, b.origin.y + ch - px(2.)),
                        size: size(cw, px(2.)),
                    },
                    color,
                )),
                (Cursor::Beam, _) => window.paint_quad(fill(
                    Bounds {
                        origin: b.origin,
                        size: size(px(2.), ch),
                    },
                    color,
                )),
            }
        }
    }
}

fn push_cell(text: &mut String, runs: &mut Vec<TextRun>, cell: Cell) {
    let ch = if cell.ch == '\0' { ' ' } else { cell.ch };
    let color = to_hsla(cell.fg);
    let len = ch.len_utf8();
    text.push(ch);
    let underline = cell.underline.then(|| UnderlineStyle {
        thickness: px(1.),
        color: Some(color),
        wavy: false,
    });
    let strikethrough = cell.strikeout.then(|| StrikethroughStyle {
        thickness: px(1.),
        color: Some(color),
    });
    let f = font(cell.bold, cell.italic);
    if let Some(last) = runs.last_mut()
        && last.font == f
        && last.color == color
        && last.underline == underline
        && last.strikethrough == strikethrough
    {
        last.len += len;
        return;
    }
    runs.push(TextRun {
        len,
        font: f,
        color,
        background_color: None,
        underline,
        strikethrough,
    });
}
