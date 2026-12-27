//! Keyboard shortcuts and the command palette (⌘K / Ctrl+K).
//!
//! The palette is a fuzzy-searchable list built fresh from live state every time it renders:
//! navigation, general actions, per-container and per-image actions, and the commands
//! contributed by extensions. [`fuzzy_match`] is the (UI-free, unit-tested) ranking function.

#![allow(
    clippy::indexing_slicing,
    reason = "the fuzzy matcher is a dynamic-programming scorer over `query x text` matrices whose indices are bounded by the loops that build them"
)]

use crate::ui::Clickable as _;
use gpui::{
    Action, App, ClickEvent, Context, Div, Entity, FontWeight, KeyBinding, KeyDownEvent,
    MouseButton, Subscription, Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    extensions::Extensions,
    settings::{self, Appearance},
    theme,
    ui::eid,
};

actions_eq!(
    skie,
    [
        OpenPalette,
        FocusSearch,
        Refresh,
        OpenSettings,
        GoToPage1,
        GoToPage2,
        GoToPage3,
        GoToPage4,
        GoToPage5,
        GoToPage6,
        GoToPage7,
        GoToPage8,
        GoToPage9,
        GoToPage10,
        GoToPage11,
        GoToPage12,
        GoToPage13,
        GoToPage14,
        GoToPage15,
        GoToPage16,
        GoToPage17,
        GoToPage18,
    ]
);

/// `secondary` is ⌘ on macOS and Ctrl elsewhere.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("secondary-k", OpenPalette, None),
        KeyBinding::new("secondary-shift-p", OpenPalette, None),
        KeyBinding::new("secondary-f", FocusSearch, None),
        KeyBinding::new("secondary-r", Refresh, None),
        KeyBinding::new("secondary-,", OpenSettings, None),
        KeyBinding::new("secondary-1", GoToPage1, None),
        KeyBinding::new("secondary-2", GoToPage2, None),
        KeyBinding::new("secondary-3", GoToPage3, None),
        KeyBinding::new("secondary-4", GoToPage4, None),
        KeyBinding::new("secondary-5", GoToPage5, None),
        KeyBinding::new("secondary-6", GoToPage6, None),
        KeyBinding::new("secondary-7", GoToPage7, None),
        KeyBinding::new("secondary-8", GoToPage8, None),
        KeyBinding::new("secondary-9", GoToPage9, None),
        // Past the ninth: ⌘0 is the tenth, ⌘⇧1…⌘⇧8 the eleventh to eighteenth.
        KeyBinding::new("secondary-0", GoToPage10, None),
        KeyBinding::new("secondary-shift-1", GoToPage11, None),
        KeyBinding::new("secondary-shift-2", GoToPage12, None),
        KeyBinding::new("secondary-shift-3", GoToPage13, None),
        KeyBinding::new("secondary-shift-4", GoToPage14, None),
        KeyBinding::new("secondary-shift-5", GoToPage15, None),
        KeyBinding::new("secondary-shift-6", GoToPage16, None),
        KeyBinding::new("secondary-shift-7", GoToPage17, None),
        KeyBinding::new("secondary-shift-8", GoToPage18, None),
    ]);
}

/// The action that opens each page, in [`Page::ALL`] order (for the menu bar).
pub fn page_actions() -> [Box<dyn Action>; Page::ALL.len()] {
    [
        Box::new(GoToPage1),
        Box::new(GoToPage2),
        Box::new(GoToPage3),
        Box::new(GoToPage4),
        Box::new(GoToPage5),
        Box::new(GoToPage6),
        Box::new(GoToPage7),
        Box::new(GoToPage8),
        Box::new(GoToPage9),
        Box::new(GoToPage10),
        Box::new(GoToPage11),
        Box::new(GoToPage12),
        Box::new(GoToPage13),
        Box::new(GoToPage14),
        Box::new(GoToPage15),
        Box::new(GoToPage16),
        Box::new(GoToPage17),
        Box::new(GoToPage18),
    ]
}

/// The shortcut shown next to a page in the palette and sidebar, e.g. `⌘2`.
pub fn page_shortcut(page: Page) -> Option<String> {
    let n = Page::ALL.iter().position(|p| *p == page)? + 1;
    shortcut_for_position(n)
}

/// The label for the n-th (1-based) sidebar page: `⌘1`…`⌘9`, `⌘0`, then `⌘⇧1`…`⌘⇧8`.
fn shortcut_for_position(n: usize) -> Option<String> {
    let m = modifier_glyph();
    let shift = if cfg!(target_os = "macos") {
        "⇧"
    } else {
        "Shift+"
    };
    match n {
        1..=9 => Some(format!("{m}{n}")),
        10 => Some(format!("{m}0")),
        11..=18 => Some(format!("{m}{shift}{}", n - 10)),
        _ => None,
    }
}

pub const fn modifier_glyph() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    }
}

// ---------------------------------------------------------------------------------------------
// Fuzzy matching
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    /// Char indices of `text` that matched the query, ascending.
    pub positions: Vec<usize>,
}

/// `n` as an `i32` for scoring, saturating (texts are far shorter than `i32::MAX`).
fn to_i32(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// Case-insensitive subsequence match of `query` against `text`, returning the best-scoring
/// alignment. Consecutive runs, word starts and early matches score higher; gaps cost a little.
/// Whitespace in the query is ignored. `None` if `query` is not a subsequence of `text`.
#[allow(
    clippy::items_after_statements,
    reason = "the DP sentinel sits next to the matrices it sizes"
)]
#[allow(
    clippy::useless_let_if_seq,
    reason = "mirrors the scoring recurrence step by step"
)]
pub fn fuzzy_match(query: &str, text: &str) -> Option<Match> {
    let needle: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect();
    if needle.is_empty() {
        return Some(Match {
            score: 0,
            positions: Vec::new(),
        });
    }
    let hay: Vec<char> = text.chars().collect();
    let hay_lower: Vec<char> = hay
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let (hay_len, needle_len) = (hay.len(), needle.len());
    if needle_len > hay_len {
        return None;
    }

    let word_start = |j: usize| -> bool {
        j == 0
            || !hay[j - 1].is_alphanumeric()
            || (hay[j - 1].is_lowercase() && hay[j].is_uppercase())
    };
    let char_score = |j: usize| -> i32 {
        let mut s = 10;
        if word_start(j) {
            s += 12;
        }
        if j == 0 {
            s += 6;
        }
        s
    };

    const NONE: i32 = i32::MIN / 2;
    // best[i][j]: best score with needle[i] matched at hay[j]; from[i][j]: where needle[i-1] matched.
    let mut best = vec![vec![NONE; hay_len]; needle_len];
    let mut from = vec![vec![usize::MAX; hay_len]; needle_len];
    for j in 0..hay_len {
        if hay_lower[j] == needle[0] {
            // Starting later in the text costs a little (capped).
            best[0][j] = char_score(j) - to_i32(j).min(6);
        }
    }
    for i in 1..needle_len {
        // Running max over k <= j-2 of best[i-1][k] + k, so skipping g chars costs g.
        let mut run_val = NONE;
        let mut run_at = usize::MAX;
        for j in i..hay_len {
            if j >= 2 {
                let k = j - 2;
                if best[i - 1][k] > NONE && best[i - 1][k] + to_i32(k) > run_val {
                    run_val = best[i - 1][k] + to_i32(k);
                    run_at = k;
                }
            }
            if hay_lower[j] != needle[i] {
                continue;
            }
            let mut cand = NONE;
            let mut cand_from = usize::MAX;
            // Adjacent to the previous match: consecutive bonus.
            if best[i - 1][j - 1] > NONE {
                cand = best[i - 1][j - 1] + char_score(j) + 16;
                cand_from = j - 1;
            }
            // Gapped: any earlier predecessor, minus the skipped distance.
            if run_at != usize::MAX {
                let g = run_val - to_i32(j) + 1;
                let s = g + char_score(j);
                if s > cand {
                    cand = s;
                    cand_from = run_at;
                }
            }
            if cand > NONE {
                best[i][j] = cand;
                from[i][j] = cand_from;
            }
        }
    }

    let (mut j, score) = (0..hay_len)
        .map(|j| (j, best[needle_len - 1][j]))
        .filter(|(_, s)| *s > NONE)
        .max_by_key(|(j, s)| (*s, std::cmp::Reverse(*j)))?;
    let mut positions = vec![0; needle_len];
    for i in (0..needle_len).rev() {
        positions[i] = j;
        if i > 0 {
            j = from[i][j];
        }
    }
    // Favor shorter candidates when everything else is equal.
    Some(Match {
        score: score * 4 - (to_i32(hay_len) - to_i32(needle_len)).min(40) / 4,
        positions,
    })
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerOp {
    Start,
    Stop,
    Pause,
    Kill,
    Restart,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Go(Route),
    Refresh,
    FocusSearch,
    SetAppearance(Appearance),
    ReloadExtensions,
    PullImage(String),
    Container(ContainerOp, String),
    RemoveImage(String),
    Extension { extension: String, command: String },
    Quit,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub title: String,
    /// Dim text shown to the right of the title.
    pub detail: String,
    pub group: &'static str,
    pub command: Command,
    /// Shown when the query is empty (per-container/image items only appear once you type).
    pub on_empty: bool,
    /// Not fuzzy-ranked; always listed last when the query is non-empty.
    pub pinned_last: bool,
}

impl Item {
    fn new(group: &'static str, title: impl Into<String>, command: Command) -> Self {
        Self {
            title: title.into(),
            detail: String::new(),
            group,
            command,
            on_empty: true,
            pinned_last: false,
        }
    }

    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = d.into();
        self
    }

    const fn typed_only(mut self) -> Self {
        self.on_empty = false;
        self
    }
}

/// Everything the palette can do right now.
pub fn build_items(engine: &Engine, ext: &Extensions, query: &str) -> Vec<Item> {
    let mut items = Vec::new();

    for page in Page::ALL {
        let mut item = Item::new(
            "Navigate",
            format!("Go to {}", page.label()),
            Command::Go(Route::Page(page)),
        );
        if let Some(sc) = page_shortcut(page) {
            item = item.detail(sc);
        }
        items.push(item);
    }

    let mod_ = modifier_glyph();
    items.push(Item::new("Action", "Refresh", Command::Refresh).detail(format!("{mod_}R")));
    items
        .push(Item::new("Action", "Focus search", Command::FocusSearch).detail(format!("{mod_}F")));
    for a in Appearance::ALL {
        items.push(Item::new(
            "Appearance",
            format!("Appearance: {}", a.label()),
            Command::SetAppearance(a),
        ));
    }
    items.push(Item::new(
        "Action",
        "Run setup again",
        Command::Go(Route::Setup),
    ));
    items.push(Item::new(
        "Action",
        "Troubleshooting",
        Command::Go(Route::Troubleshooting),
    ));
    items.push(Item::new(
        "Action",
        "Reload extensions",
        Command::ReloadExtensions,
    ));
    items.push(Item::new("Action", "Quit Skie", Command::Quit).detail(format!("{mod_}Q")));

    for x in &ext.list {
        for c in x.commands.iter().filter(|c| c.registered) {
            items.push(
                Item::new(
                    "Extension",
                    c.title.clone(),
                    Command::Extension {
                        extension: x.id.clone(),
                        command: c.id.clone(),
                    },
                )
                .detail(x.name.clone()),
            );
        }
    }

    for c in &engine.snapshot.containers {
        let name = c.name().to_owned();
        let go = |op, verb: &str| {
            Item::new(
                "Container",
                format!("{verb} container {name}"),
                Command::Container(op, c.id.clone()),
            )
            .detail(c.image.clone())
            .typed_only()
        };
        items.push(
            Item::new(
                "Container",
                format!("Open container {name}"),
                Command::Go(Route::Container(c.id.clone())),
            )
            .detail(c.image.clone())
            .typed_only(),
        );
        if c.is_running() {
            items.push(go(ContainerOp::Stop, "Stop"));
            items.push(go(ContainerOp::Pause, "Pause"));
            items.push(go(ContainerOp::Kill, "Kill"));
        } else if c.is_paused() {
            items.push(go(ContainerOp::Start, "Resume"));
            items.push(go(ContainerOp::Kill, "Kill"));
        } else {
            items.push(go(ContainerOp::Start, "Start"));
        }
        items.push(go(ContainerOp::Restart, "Restart"));
        items.push(go(ContainerOp::Remove, "Remove"));
    }

    for i in &engine.snapshot.images {
        let (repo, tag) = i.primary_tag();
        let reference = if tag == "<none>" {
            i.id.clone()
        } else {
            format!("{repo}:{tag}")
        };
        let label = if tag == "<none>" {
            i.short_id().to_owned()
        } else {
            reference.clone()
        };
        items.push(
            Item::new(
                "Image",
                format!("Run image {label}"),
                Command::Go(Route::Run(reference)),
            )
            .typed_only(),
        );
        items.push(
            Item::new(
                "Image",
                format!("Remove image {label}"),
                Command::RemoveImage(i.id.clone()),
            )
            .typed_only(),
        );
    }

    let q = query.trim();
    if !q.is_empty() && !q.contains(char::is_whitespace) {
        let mut pull = Item::new(
            "Image",
            format!("Pull image {q}"),
            Command::PullImage(q.into()),
        );
        pull.pinned_last = true;
        items.push(pull);
    }
    items
}

/// Filters and orders `items` for `query`: best fuzzy score first, ties in original order.
pub fn rank(items: &[Item], query: &str) -> Vec<(usize, Match)> {
    let query = query.trim();
    if query.is_empty() {
        return items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.on_empty)
            .map(|(i, _)| {
                (
                    i,
                    Match {
                        score: 0,
                        positions: Vec::new(),
                    },
                )
            })
            .collect();
    }
    let mut hits: Vec<(usize, Match)> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| !it.pinned_last)
        .filter_map(|(i, it)| fuzzy_match(query, &it.title).map(|m| (i, m)))
        .collect();
    hits.sort_by_key(|(i, m)| (std::cmp::Reverse(m.score), *i));
    hits.extend(
        items
            .iter()
            .enumerate()
            .filter(|(_, it)| it.pinned_last)
            .map(|(i, _)| {
                (
                    i,
                    Match {
                        score: i32::MIN,
                        positions: Vec::new(),
                    },
                )
            }),
    );
    hits
}

// ---------------------------------------------------------------------------------------------
// The palette overlay (state lives on `Skie`)
// ---------------------------------------------------------------------------------------------

pub struct Palette {
    pub input: Entity<InputState>,
    pub selected: usize,
    _sub: Subscription,
}

const VISIBLE_ROWS: usize = 10;

impl Skie {
    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.palette.is_some() {
            return;
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Type a command or search…"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change)
                && let Some(p) = &mut this.palette
            {
                p.selected = 0;
                cx.notify();
            }
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        self.palette = Some(Palette {
            input,
            selected: 0,
            _sub: sub,
        });
        cx.notify();
    }

    pub fn close_palette(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.palette.take().is_some() {
            self.focus.focus(window);
            cx.notify();
        }
    }

    /// Current query, the item list and the ranked hits.
    fn palette_hits(&self, cx: &Context<'_, Self>) -> (Vec<Item>, Vec<(usize, Match)>) {
        let query = self
            .palette
            .as_ref()
            .map(|p| p.input.read(cx).value().to_string())
            .unwrap_or_default();
        let items = build_items(self.engine.read(cx), self.extensions.read(cx), &query);
        let hits = rank(&items, &query);
        (items, hits)
    }

    fn palette_move(&mut self, delta: isize, cx: &mut Context<'_, Self>) {
        let (_, hits) = self.palette_hits(cx);
        if let Some(p) = &mut self.palette
            && !hits.is_empty()
        {
            let len = hits.len();
            let step = delta.unsigned_abs() % len;
            let current = p.selected % len;
            p.selected = if delta >= 0 {
                (current + step) % len
            } else {
                (current + len - step) % len
            };
            cx.notify();
        }
    }

    fn palette_accept(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (items, hits) = self.palette_hits(cx);
        let pick = index.or_else(|| self.palette.as_ref().map(|p| p.selected));
        let command = pick
            .and_then(|i| hits.get(i))
            .map(|(item, _)| items[*item].command.clone());
        self.close_palette(window, cx);
        if let Some(command) = command {
            self.run_command(command, window, cx);
        }
    }

    pub fn run_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match command {
            Command::Go(route) => self.go(route, window, cx),
            Command::Refresh => self.refresh_all(cx),
            Command::FocusSearch => self.focus_search(window, cx),
            Command::SetAppearance(a) => {
                settings::update(cx, |s| s.appearance = a);
                settings::apply_appearance(window, cx);
                cx.notify();
            }
            Command::ReloadExtensions => self.extensions.update(cx, Extensions::reload),
            Command::PullImage(reference) => {
                self.engine.update(cx, |e, cx| {
                    e.run_op("pull", cx, move |c| c.pull_image(&reference));
                });
            }
            Command::Container(op, id) => {
                let key = format!("container:{id}");
                self.engine.update(cx, |e, cx| {
                    e.run_op(key, cx, move |c| match op {
                        ContainerOp::Start => c.start_container(&id),
                        ContainerOp::Stop => c.stop_container(&id),
                        ContainerOp::Pause => c.pause_container(&id),
                        ContainerOp::Kill => c.kill_container(&id),
                        ContainerOp::Restart => c.restart_container(&id),
                        ContainerOp::Remove => c.remove_container(&id, true),
                    });
                });
            }
            Command::RemoveImage(id) => {
                let key = format!("image:{id}");
                self.engine.update(cx, |e, cx| {
                    e.run_op(key, cx, move |c| c.remove_image(&id, false));
                });
            }
            Command::Extension { extension, command } => {
                self.extensions
                    .update(cx, |e, cx| e.run_command(extension, command, cx));
            }
            Command::Quit => cx.quit(),
        }
    }

    /// ⌘1…⌘9: the n-th page of the sidebar.
    pub fn go_to_nth(&mut self, n: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(page) = Page::ALL.get(n) {
            self.go(Route::Page(*page), window, cx);
        }
    }

    pub fn refresh_all(&self, cx: &mut Context<'_, Self>) {
        self.engine.update(cx, Engine::refresh);
        self.extensions.update(cx, Extensions::refresh_list);
    }

    /// Focuses the search box of the current list page; elsewhere, jumps to Containers first.
    pub fn focus_search(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let searchable = matches!(
            &self.route,
            Route::Page(
                Page::Containers
                    | Page::Images
                    | Page::Pods
                    | Page::Volumes
                    | Page::Networks
                    | Page::Secrets
            )
        );
        if searchable {
            self.filter.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.go(Route::Page(Page::Containers), window, cx);
        }
    }

    /// Key handling while the palette is open (installed as a capture listener so the text input
    /// doesn't swallow the arrow keys).
    pub fn palette_key(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.palette.is_none() {
            return;
        }
        let k = &ev.keystroke;
        let ctrl = k.modifiers.control;
        match k.key.as_str() {
            "escape" => self.close_palette(window, cx),
            "down" => self.palette_move(1, cx),
            "up" => self.palette_move(-1, cx),
            "n" if ctrl => self.palette_move(1, cx),
            "p" if ctrl => self.palette_move(-1, cx),
            "enter" => self.palette_accept(None, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub fn palette_overlay(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let palette = self.palette.as_ref()?;
        let (items, hits) = self.palette_hits(cx);
        let selected = palette.selected.min(hits.len().saturating_sub(1));
        let start = (selected + 1).saturating_sub(VISIBLE_ROWS);

        let neon = theme::is_neon();
        let rows =
            hits.iter()
                .enumerate()
                .skip(start)
                .take(VISIBLE_ROWS)
                .map(|(row, (item_ix, m))| {
                    let item = &items[*item_ix];
                    let active = row == selected;
                    div()
                        .id(eid(format!("palette-row-{row}")))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .px_3()
                        .h(px(34.))
                        .map(|d| {
                            if neon {
                                // Like the sidebar: the selected command is outlined in lavender;
                                // every row keeps a 2px border so nothing shifts.
                                d.rounded(px(9.))
                                    .border_2()
                                    .border_color(if active {
                                        theme::accent()
                                    } else {
                                        gpui::rgba(0)
                                    })
                                    .clickable_outlined()
                                    .when(active, |d| d.bg(theme::row_hover()))
                                    .hover(|s| s.bg(theme::row_hover()))
                            } else {
                                d.rounded_md()
                                    .clickable()
                                    .when(active, |d| d.bg(theme::surface_hover()))
                                    .hover(|s| s.bg(theme::surface_hover()))
                            }
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.palette_accept(Some(row), window, cx);
                        }))
                        .child(highlighted(&item.title, &m.positions))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_3()
                                .text_xs()
                                .text_color(theme::text_faint())
                                .child(div().truncate().max_w(px(180.)).child(item.detail.clone()))
                                .child(div().w(px(70.)).child(item.group)),
                        )
                });

        let list = if hits.is_empty() {
            div()
                .p_4()
                .text_sm()
                .text_color(theme::text_dim())
                .child("No matching commands")
        } else {
            div().flex().flex_col().p_1().children(rows)
        };

        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .justify_center()
                .items_start()
                .pt(px(90.))
                .bg(gpui::rgba(if theme::is_dark() {
                    0x0000_0066
                } else {
                    0x1b1b_2233
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close_palette(window, cx)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w(px(600.))
                        .when(neon, |d| d.rounded(px(16.)))
                        .when(!neon, Styled::rounded_lg)
                        .bg(theme::surface())
                        .border_2()
                        .border_color(theme::border())
                        .shadow_lg()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            this.palette_key(ev, window, cx);
                        }))
                        .child(
                            div()
                                .p_2()
                                .border_b_2()
                                .border_color(theme::border())
                                .child(Input::new(&palette.input).appearance(false)),
                        )
                        .child(list),
                ),
        )
    }
}

/// A title with the fuzzy-matched characters emphasized.
fn highlighted(text: &str, positions: &[usize]) -> Div {
    let mut segments: Vec<(String, bool)> = Vec::new();
    for (i, ch) in text.chars().enumerate() {
        let hit = positions.binary_search(&i).is_ok();
        match segments.last_mut() {
            Some((s, h)) if *h == hit => s.push(ch),
            _ => segments.push((ch.to_string(), hit)),
        }
    }
    div()
        .flex()
        .min_w_0()
        .text_sm()
        .children(segments.into_iter().map(|(s, hit)| {
            div()
                .when(hit, |d| {
                    d.text_color(theme::accent_text())
                        .font_weight(FontWeight::BOLD)
                })
                .child(s)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(q: &str, t: &str) -> Option<i32> {
        fuzzy_match(q, t).map(|m| m.score)
    }

    #[test]
    fn empty_query_matches_everything() {
        let m = fuzzy_match("", "Anything").unwrap();
        assert_eq!(m.score, 0);
        assert!(m.positions.is_empty());
        assert!(fuzzy_match("   ", "Anything").is_some());
    }

    #[test]
    fn requires_a_subsequence() {
        assert!(fuzzy_match("xyz", "Containers").is_none());
        assert!(fuzzy_match("sc", "Containers").is_none(), "order matters");
        assert!(
            fuzzy_match("containerss", "Containers").is_none(),
            "longer than text"
        );
        assert!(fuzzy_match("cnt", "Containers").is_some());
    }

    #[test]
    fn is_case_insensitive_and_reports_positions() {
        let m = fuzzy_match("GTC", "Go to Containers").unwrap();
        assert_eq!(m.positions.len(), 3);
        let chars: Vec<char> = "Go to Containers".chars().collect();
        let picked: String = m.positions.iter().map(|&i| chars[i]).collect();
        assert_eq!(picked.to_lowercase(), "gtc");
        assert!(m.positions.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn prefers_consecutive_and_word_start_matches() {
        // Contiguous prefix beats a scattered match.
        assert!(score("cont", "Containers") > score("cont", "Copy new text"));
        // Word-initial letters beat mid-word ones.
        assert!(score("gc", "Go to Containers") > score("gc", "Big cat"));
        // Exact/prefix beats substring further in.
        assert!(score("run", "Run image") > score("run", "Reload extensions run"));
    }

    #[test]
    fn prefers_shorter_text_on_ties() {
        assert!(score("pod", "Pods") > score("pod", "Pods and other things"));
    }

    #[test]
    fn positions_follow_the_best_alignment() {
        // "ab" should align on the contiguous "ab", not the early scattered a…b.
        let m = fuzzy_match("ab", "a xx ab").unwrap();
        assert_eq!(m.positions, vec![5, 6]);
    }

    fn item(title: &str, on_empty: bool) -> Item {
        let mut i = Item::new("Test", title, Command::Refresh);
        i.on_empty = on_empty;
        i
    }

    #[test]
    fn rank_filters_and_orders() {
        let items = vec![
            item("Go to Images", true),
            item("Go to Containers", true),
            item("Refresh", true),
            item("Stop container web", false),
        ];
        // Empty query: only on_empty items, original order.
        let all: Vec<usize> = rank(&items, "").into_iter().map(|(i, _)| i).collect();
        assert_eq!(all, vec![0, 1, 2]);

        let hits: Vec<usize> = rank(&items, "cont").into_iter().map(|(i, _)| i).collect();
        assert_eq!(hits.len(), 2, "only the two 'container' items match");
        assert!(hits.contains(&1) && hits.contains(&3));
        assert!(!hits.contains(&2));

        // Initials pick the navigation entry over the container action.
        let hits: Vec<usize> = rank(&items, "gtc").into_iter().map(|(i, _)| i).collect();
        assert_eq!(hits.first(), Some(&1));

        assert!(rank(&items, "zzz").is_empty());
    }

    #[test]
    fn pinned_items_sort_last() {
        let mut pull = item("Pull image co", true);
        pull.pinned_last = true;
        let items = vec![pull, item("Go to Containers", true)];
        let hits = rank(&items, "co");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].0, 1);
        assert_eq!(hits[1].0, 0);
    }

    #[test]
    fn page_shortcuts_follow_nav_order() {
        let first = page_shortcut(Page::ALL[0]).unwrap();
        assert!(first.ends_with('1'));
    }

    #[test]
    fn every_page_has_a_shortcut_label() {
        let labels: Vec<String> = Page::ALL
            .iter()
            .map(|p| page_shortcut(*p).unwrap_or_else(|| panic!("{p:?} has no shortcut")))
            .collect();
        let m = modifier_glyph();
        assert_eq!(labels[8], format!("{m}9"));
        assert_eq!(labels[9], format!("{m}0"));
        assert!(labels[10].ends_with('1') && labels[10].contains('⇧') == cfg!(target_os = "macos"));
        let unique: std::collections::HashSet<_> = labels.iter().collect();
        assert_eq!(unique.len(), labels.len(), "labels must be unique");
        assert_eq!(shortcut_for_position(19), None);
    }
}
