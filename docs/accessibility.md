# Accessibility and scalable text: audit notes

Status of an accessibility pass over the app as of M3 (macOS/Linux, GPUI 0.2.2). It lists what is
broken or missing, what was fixed cheaply, and what needs real work. File references are to
`crates/skie-app/src/`.

## Fixed in this pass

| Gap | Fix |
| --- | --- |
| Text could not be scaled at all (root size was a hard-coded `px(13.)`). | `a11y.rs`: text presets (`text_xs/sm/lg`, root size now `rems(13/16)`) follow the window rem size. `cmd/ctrl` `=`/`-` change the scale (75%–200%) and `cmd/ctrl-shift-0` resets it (`cmd/ctrl-0` goes to the 10th page); `SKIE_TEXT_SCALE=1.25` sets the start value. |
| Buttons, sidebar entries and clickable rows were not keyboard-reachable. | `ui::Clickable::clickable()` replaces every bare `cursor_pointer()`: the element becomes a tab stop, shows a 2px `accent_text` focus ring (a border with a matching negative margin, so nothing shifts; a box shadow does not work, GPUI paints it as a filled rectangle), and Enter or Space fire its click handler (GPUI does that for focused elements, on key release). Tab / Shift+Tab come from gpui-component's `Root`. The title bar's window buttons stay mouse-only (the OS provides Alt+Space and Win+arrows for the same actions). Covered by `tab_reaches_sidebar_entries_and_enter_activates_them` and `buttons_are_tab_stops_that_enter_can_press`. |
| Several text colours were below WCAG AA (4.5:1). | `text_faint`, `gray`, `amber`, `green`, `red` and `accent` were retuned in both themes, a lighter `accent_text` was added for accent-coloured text and links (`accent` itself is a fill carrying a white label), and destructive buttons go to a new `red_fill` on hover with a white label. `theme.rs` tests (`text_colours_meet_wcag_aa_on_every_surface`, `labels_on_filled_controls_meet_wcag_aa`, `subtle_button_labels_meet_wcag_aa`) check every text colour on every surface in both themes, so a regression fails the build. |
| Text scaling did nothing in the running app, and large text cut things off. | gpui-component's `Root` resets the window rem size from `Theme::font_size` every frame (and `Theme::change` resets that), so the old window-only scaling was undone at once; the scale is now a per-app global pushed into the theme (`a11y::apply_to_theme`, also after every theme switch). Reset moved to cmd/ctrl-shift-0 because cmd/ctrl-0 is the 10th-page shortcut. Layout now follows the text: the sidebar width, table column widths, row/header heights, page header and toast width are in rems; the sidebar list scrolls; flexible columns keep a minimum width; tables scroll sideways when the columns need more room than the window has (`table_min_width`). Covered by `text_scale_shortcuts_resize_all_text_and_survive_theme_changes` and `tables_scroll_sideways_instead_of_squeezing_columns_at_large_text`; checked in the app at 150%. |
| Text in log and inspect views could not be selected or copied in part. | `selection.rs`: drag, Shift-click, double-click (word) and triple-click (line) select in container logs and in every `ui::code_block` (inspect, YAML, Quadlets, build output); cmd/ctrl-C copies and cmd/ctrl-A selects all. Both are tab stops with the usual focus ring. Holding a drag past the edge does not scroll yet: scroll, then Shift-click. |
| Shortcuts stopped working when the focused element went away, e.g. after leaving a container's terminal. | `Skie` takes the focus back (`on_focus_lost`). |

Measured contrast now (dark theme / light theme, lowest of `bg`, `surface`, `sidebar`, `surface_hover`):

| Token | Dark | Light |
| --- | --- | --- |
| `text` | 12.5 | 14.2 |
| `text_dim` | 5.5 | 5.8 |
| `text_faint` | 4.6 | 4.6 |
| `accent_text` | 4.7 | 4.9 |
| `gray` | 4.7 | 4.7 |
| white label on `accent` / `accent_hover` / `red_fill` | 5.1 / 4.6 / 4.8 | 5.9 / 7.0 / 5.4 |

## Open gaps

Ordered by user impact. "Cheap" means under an hour and local; "Needs design" touches shared
components or depends on GPUI capabilities.

### 1. No screen-reader support (needs upstream)
GPUI 0.2.2 has no accessibility tree (no AccessKit/NSAccessibility bridge), so VoiceOver, Orca and
NVDA see one opaque canvas. Nothing in Skie can fix this alone. Options: track upstream GPUI for an
accessibility API; until then, document the limitation and keep every function reachable by
keyboard and via the CLI. Also gates any claim of WCAG conformance.

### 2. State conveyed by color alone (cheap)
`ui::badge` shows status as a colored dot plus text, which is fine, but list-row hover/selection
and the engine connection indicator in the sidebar rely on color for state. Keep a text label
wherever a dot is used (the badge already does; verify new pages follow it).

### 3. Small type (cheap, policy)
Many controls use `text_xs` (12 px at 100%): buttons, badges, table cells (19 uses). Below the usual
12–13 px comfort minimum for dense UI. Keeping 12 px at 100% is acceptable now that text scales, but
consider bumping buttons to `text_sm`.

### 4. No reduced-motion/high-contrast handling (low)
Skie has no animations yet, so reduced motion is moot today. There is no OS "increase contrast"
integration; a high-contrast theme variant belongs in the theming work.

### 5. Icon-only and unlabeled controls (watch item)
The only icon use is the search field prefix (decorative). Future icon-only buttons need a tooltip
and an accessible name once GPUI exposes one (see gap 1).

## Manual checklist for each release
- Launch with `SKIE_TEXT_SCALE=1.5` and `2.0`; walk every page; note clipped text.
- Tab through every page: every action reachable, focus always visible (the ring is `accent_text`; the title bar buttons are deliberately skipped).
- Add any new text colour to `TEXT` in the `theme.rs` contrast test (and any new filled control to the label test); both themes must pass.
- Check the window at the minimum size (820×520) at 150% text.
