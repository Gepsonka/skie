//! Small, stateless UI building blocks shared by every page.

use gpui::{
    Div, ElementId, FontWeight, IntoElement, Rgba, SharedString, Stateful, div, prelude::*, px,
    rems,
};

use crate::theme;

/// Makes a clickable element usable from the keyboard: Tab reaches it, a ring shows it has focus,
/// and Enter or Space fire its `on_click` handler (GPUI does that for focused elements). Use it
/// everywhere instead of a bare `cursor_pointer()`.
///
/// The ring is a 2px border with a compensating -2px margin, so focusing never moves anything.
/// Elements that already draw a border use [`Clickable::clickable_outlined`] instead.
/// (A box shadow is no good here: GPUI paints it as a filled rectangle behind the element, which
/// only looks like a ring when the element has an opaque background.) No clickable element sets
/// its own margin; one that did would lose it while focused.
pub trait Clickable: StatefulInteractiveElement + Styled + Sized {
    fn clickable(self) -> Self {
        self.cursor_pointer().tab_index(0).focus(|style| {
            // The border grows the box by 2px a side; the matching negative margin keeps
            // the content and its siblings where they were.
            style.border_2().border_color(theme::focus()).m(px(-2.))
        })
    }

    /// [`clickable`](Self::clickable) for an element that draws its own 2px border (chips,
    /// checkboxes): the ring recolours that border instead of adding one, so focusing never
    /// changes the element's size or position.
    fn clickable_outlined(self) -> Self {
        self.cursor_pointer()
            .tab_index(0)
            .focus(|style| style.border_color(theme::focus()))
    }
}

impl<T: StatefulInteractiveElement + Styled> Clickable for T {}

pub fn page(
    title: &str,
    subtitle: Option<String>,
    actions: impl IntoElement,
    body: impl IntoElement,
) -> Div {
    // Pastel neon's page header is larger and airier: a 30px title, a 14px subtitle, 40px side
    // margins and more room above the body.
    let neon = theme::is_neon();
    div()
        .flex()
        .flex_col()
        .size_full()
        .min_h_0()
        .child(
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .items_center()
                .justify_between()
                // Wraps (title above the actions) when large text leaves no room for both.
                .gap_x_3()
                .when(neon, |d| d.px_10().pt_6().pb_4().gap_y_2())
                .when(!neon, |d| d.px_6().py_2())
                .min_h(rems(4.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .when(neon, Styled::gap_1)
                        .child(
                            div()
                                .when(neon, Styled::text_3xl)
                                .when(!neon, Styled::text_xl)
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(title.to_owned()),
                        )
                        .children(subtitle.map(|s| {
                            div()
                                .when(neon, Styled::text_sm)
                                .when(!neon, Styled::text_xs)
                                .text_color(theme::text_dim())
                                .child(s)
                        })),
                )
                .child(actions),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .when(neon, |d| d.px_10().pb_8().gap_4())
                .when(!neon, |d| d.px_6().pb_6().gap_3())
                .child(body),
        )
}

pub fn card() -> Div {
    let neon = theme::is_neon();
    div()
        .flex()
        .flex_col()
        .gap_2()
        .p_4()
        // Pastel neon: rounder (16px) and outlined with the quieter divider.
        .when(neon, |d| d.px_5().rounded(px(16.)))
        .when(!neon, Styled::rounded_lg)
        .bg(theme::surface())
        .border_2()
        .border_color(theme::divider())
}

/// A status label. Dark and light draw a coloured dot and text; pastel neon draws an outlined
/// pill in the status colour.
pub fn badge(text: impl Into<String>, color: Rgba) -> Div {
    if theme::is_neon() {
        // The pill sits in a row so it keeps its natural width even inside a column that
        // stretches its children (the sidebar's status line).
        return div().flex().child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .px(px(10.))
                .py(px(1.))
                .rounded_full()
                .border_2()
                .border_color(color)
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(text.into()),
        );
    }
    div()
        .flex()
        .items_center()
        .gap_1p5()
        .child(div().size_2().rounded_full().bg(color))
        .child(div().text_xs().text_color(color).child(text.into()))
}

/// Pastel neon's soft glow behind accented elements (primary buttons, the active page).
/// Nothing in the other themes. GPUI paints a shadow as a blurred rectangle behind the element,
/// so use it only on elements with an opaque background.
pub fn glow(color: Rgba) -> Vec<gpui::BoxShadow> {
    if !theme::is_neon() {
        return Vec::new();
    }
    vec![gpui::BoxShadow {
        color: gpui::Hsla::from(color).opacity(0.35),
        offset: gpui::point(px(0.), px(0.)),
        blur_radius: px(14.),
        spread_radius: px(0.),
    }]
}

/// A 10px status dot. `lit` (a running engine or machine) adds pastel neon's soft glow; a grey
/// (stopped) dot is drawn as a ring under pastel neon, as in the machine cards.
pub fn status_dot(color: Rgba, lit: bool) -> Div {
    let d = div().size(px(10.)).flex_none().rounded_full();
    if theme::is_neon() && color == theme::gray() {
        return d.border_2().border_color(color);
    }
    d.bg(color).when(lit && theme::is_neon(), |d| {
        d.shadow(vec![gpui::BoxShadow {
            color: gpui::Hsla::from(color).opacity(0.7),
            offset: gpui::point(px(0.), px(0.)),
            blur_radius: px(10.),
            spread_radius: px(0.),
        }])
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Subtle,
    Danger,
}

pub fn button(
    id: impl Into<SharedString>,
    label: &str,
    kind: Kind,
    disabled: bool,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    let selector = id.to_string();
    if theme::is_neon() {
        return neon_button(id, selector, label, kind, disabled);
    }
    let (bg, hover, fg, hover_fg) = match kind {
        Kind::Primary => (
            theme::accent(),
            theme::accent_hover(),
            theme::on_accent(),
            theme::on_accent(),
        ),
        Kind::Subtle => (
            theme::surface_hover(),
            theme::border(),
            theme::text(),
            theme::text(),
        ),
        Kind::Danger => (
            theme::surface_hover(),
            theme::red_fill(),
            theme::text(),
            theme::on_accent(),
        ),
    };
    div()
        .id(ElementId::Name(id))
        // Lets GPUI tests find and click the button; a no-op outside tests.
        .debug_selector(move || selector)
        .px_3()
        .py_1()
        .rounded_md()
        .text_xs()
        .text_color(fg)
        .bg(bg)
        .child(label.to_owned())
        .when(disabled, |d| d.opacity(0.4))
        .when(!disabled, |d| {
            d.clickable()
                .hover(move |s| s.bg(hover).text_color(hover_fg))
        })
}

/// Pastel neon buttons are outlined: a lavender fill with a black label and a glow for the
/// primary action, a 2px border on a transparent fill for the rest.
fn neon_button(
    id: SharedString,
    selector: String,
    label: &str,
    kind: Kind,
    disabled: bool,
) -> Stateful<Div> {
    // (fill, border, label, hover fill, hover label)
    let transparent = gpui::rgba(0);
    let (bg, border, fg, hover, hover_fg) = match kind {
        Kind::Primary => (
            theme::accent(),
            theme::accent(),
            theme::on_accent(),
            theme::accent_hover(),
            theme::on_accent(),
        ),
        Kind::Subtle => (
            transparent,
            theme::border(),
            theme::text(),
            theme::surface_hover(),
            theme::text(),
        ),
        Kind::Danger => (
            transparent,
            theme::red(),
            theme::red(),
            theme::red_fill(),
            theme::on_accent(),
        ),
    };
    div()
        .id(ElementId::Name(id))
        .debug_selector(move || selector)
        .px_3()
        .py_1()
        .rounded(px(9.))
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .bg(bg)
        .border_2()
        .border_color(border)
        .when(kind == Kind::Primary && !disabled, |d| {
            d.shadow(glow(theme::accent()))
        })
        .child(label.to_owned())
        .when(disabled, |d| d.opacity(0.4))
        .when(!disabled, |d| {
            // Outlined buttons already draw a border, so focus recolours it instead of adding one.
            d.clickable_outlined()
                .hover(move |s| s.bg(hover).text_color(hover_fg))
        })
}

pub fn empty(title: &str, hint: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap_1()
        .child(div().text_lg().child(title.to_owned()))
        .child(
            div()
                .text_sm()
                .text_color(theme::text_dim())
                .child(hint.to_owned()),
        )
}

/// Column width: fixed pixels, or flexible (shares the remaining space).
/// The narrowest a flexible column gets, in rems.
const FLEX_MIN_REMS: f32 = 4.5;

#[derive(Clone, Copy)]
pub enum W {
    Fixed(f32),
    Flex,
}

pub fn cell(w: W, child: impl IntoElement) -> Div {
    // The cell clips its content (for truncation), so it leaves 2px (the focus ring) free around
    // a button; the left and right paddings still add up to the old 12px.
    let d = div()
        .flex()
        .items_center()
        .py(px(3.))
        .pl(px(2.))
        .pr(px(10.));
    match w {
        // Widths are in rems (the value is the width in pixels at 100%), so columns grow with
        // the text instead of cutting it off.
        W::Fixed(px_) => d.w(rems(px_ / 16.)).flex_none().overflow_hidden(),
        // Never so narrow that a name or an image reference shrinks to a couple of letters.
        W::Flex => d.flex_1().min_w(rems(FLEX_MIN_REMS)).overflow_hidden(),
    }
    .child(child)
}

pub fn text_cell(w: W, text: impl Into<String>) -> Div {
    cell(w, div().min_w_0().truncate().child(text.into()))
}

#[allow(
    dead_code,
    reason = "shared table helper; not every page builds a header row"
)]
/// The narrowest, in rems, a table with these columns may get before it scrolls sideways instead
/// of squeezing them: fixed columns as declared, flexible ones at their minimum, plus the row
/// padding. `extra` is any column not in `cols` (a leading checkbox, say), in pixels at 100%.
pub fn table_min_width(cols: &[(&str, W)], extra: f32) -> f32 {
    1.5 + extra / 16.
        + cols
            .iter()
            .map(|(_, w)| match w {
                W::Fixed(px_) => px_ / 16.,
                W::Flex => FLEX_MIN_REMS,
            })
            .sum::<f32>()
}

pub fn table_header(cols: &[(&str, W)]) -> Div {
    let min_width = table_min_width(cols, 0.);
    let neon = theme::is_neon();
    div()
        .flex()
        .flex_none()
        .items_center()
        // Pastel neon: a taller header in the dim (not faint) text, semibold.
        .h(rems(if neon { 2.5 } else { 2. }))
        .min_w(rems(min_width))
        .px_3()
        .border_b_2()
        .border_color(theme::border())
        .text_xs()
        .when(neon, |d| {
            d.text_color(theme::text_dim())
                .font_weight(FontWeight::SEMIBOLD)
        })
        .when(!neon, |d| d.text_color(theme::text_faint()))
        .children(cols.iter().map(|(title, w)| cell(*w, title.to_uppercase())))
}

pub fn table_row() -> Div {
    let neon = theme::is_neon();
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(rems(if neon { 3. } else { 2.75 }))
        .px_3()
        .text_sm()
        .border_b_2()
        .border_color(theme::divider())
        // Pastel neon highlights the row under the pointer.
        .when(neon, |d| d.hover(|s| s.bg(theme::row_hover())))
}

/// A scrollable table body. `id` must be unique per page. Scrolls sideways when the window (or
/// the text size) leaves less room than the columns need, and vertically through the rows.
pub fn table(id: &'static str, mut header: Div, mut rows: Vec<Div>) -> Div {
    let min_width = header.style().min_size.width;
    let neon = theme::is_neon();
    // Pastel neon: the card's own outline closes the table, so the last row draws no rule.
    if neon && let Some(last) = rows.last_mut() {
        last.style().border_widths.bottom = Some(px(0.).into());
    }
    let mut grid = div()
        .flex()
        .flex_col()
        .h_full()
        .w_full()
        .debug_selector(move || format!("{id}-grid"));
    grid.style().min_size.width = min_width;
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .when(neon, |d| d.rounded(px(16.)))
        .when(!neon, Styled::rounded_lg)
        .bg(theme::surface())
        .border_2()
        .border_color(theme::divider())
        .overflow_hidden()
        .child(
            div()
                .id(eid(format!("{id}-x")))
                .debug_selector(move || format!("{id}-x"))
                .flex_1()
                .min_h_0()
                .overflow_x_scroll()
                .child(
                    grid.child(header).child(
                        div()
                            .id(id)
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .children(rows),
                    ),
                ),
        )
}

pub fn eid(id: impl Into<SharedString>) -> ElementId {
    ElementId::Name(id.into())
}

pub const MONO: &str = skie_terminal::MONO_FONT;

/// Monospace, scrollable text block (logs, JSON). Pass a `ScrollHandle` to control scrolling.
pub fn code_block(id: &'static str, text: &str, scroll: &gpui::ScrollHandle) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .p_3()
        .rounded_lg()
        .bg(theme::sidebar())
        .border_2()
        .border_color(theme::border())
        .font_family(MONO)
        .text_xs()
        .children(text.lines().map(|l| {
            div().child(if l.is_empty() {
                "\u{a0}".to_owned()
            } else {
                l.to_owned()
            })
        }))
}

pub fn kv(k: &str, v: impl Into<String>) -> Div {
    div()
        .flex()
        .gap_4()
        .child(
            div()
                .w(px(120.))
                .flex_none()
                .text_color(theme::text_dim())
                .child(k.to_owned()),
        )
        .child(div().flex_1().min_w_0().child(v.into()))
}

/// Opens `url` in the default browser. Fire and forget.
pub fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    #[cfg(windows)]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        skie_podman::process::no_console(&mut c);
        c
    };
    let _ = cmd.arg(url).spawn();
}
