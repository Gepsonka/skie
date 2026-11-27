# Accessibility and scalable text: audit notes

Status of an accessibility pass over the app as of M3 (macOS/Linux, GPUI 0.2.2). It lists what is
broken or missing, what was fixed cheaply, and what needs real work. File references are to
`crates/skie-app/src/`.

## Fixed in this pass

| Gap | Fix |
| --- | --- |
| Text could not be scaled at all (root size was a hard-coded `px(13.)`). | `a11y.rs`: text presets (`text_xs/sm/lg`, root size now `rems(13/16)`) follow the window rem size. `cmd/ctrl` `=`/`-`/`0` change/reset the scale (75%–200%); `SKIE_TEXT_SCALE=1.25` sets the start value. |

## Open gaps

Ordered by user impact. "Cheap" means under an hour and local; "Needs design" touches shared
components or depends on GPUI capabilities.

### 1. No screen-reader support (needs upstream)
GPUI 0.2.2 has no accessibility tree (no AccessKit/NSAccessibility bridge), so VoiceOver, Orca and
NVDA see one opaque canvas. Nothing in Skie can fix this alone. Options: track upstream GPUI for an
accessibility API; until then, document the limitation and keep every function reachable by
keyboard and via the CLI. Also gates any claim of WCAG conformance.

### 2. Buttons and rows are not keyboard-focusable (needs design)
`ui::button` (`ui.rs`) and clickable rows/sidebar items (33 `on_click`/`cursor_pointer` sites,
mostly `app.rs` and `pages.rs`) are plain `div`s with a click handler: no `FocusHandle`, no tab
stop, no Enter/Space activation, no focus ring. Only `gpui-component` inputs take focus.
Suggested fix: give `ui::button` and a shared `ui::row` an optional `FocusHandle`, `.tab_stop(true)`,
a `Enter`/`Space` key handler that fires the same callback, and a visible `focus-visible` ring
(2px `theme::accent`). Because every page constructs these through `ui.rs`, one change covers all.

### 3. Contrast below WCAG AA (cheap, but in the shared theme file)
Measured against the dark theme (`theme.rs`), WCAG 2.x contrast ratios:

| Token | on `bg` | on `surface` | Verdict |
| --- | --- | --- | --- |
| `text` | 15.1 | 14.0 | pass |
| `text_dim` | 6.7 | 6.3 | pass |
| `text_faint` (11 uses: timestamps, ids, hints) | 3.5 | 3.2 | **fails AA (4.5)** for normal text |
| `accent` as text/links | 4.2 | 4.0 | fails AA for normal text |
| white-ish `text` on `accent` (primary button label, `text_xs`) | 3.6 | n/a | **fails AA** |
| `gray` (status "Machine stopped") | 4.0 | 3.7 | fails AA |

Suggested values: `text_faint` ≈ `0x8a8a97` (≥ 4.5 on `surface`), a darker `accent` button
background ≈ `0x6a47f0` or dark label text, `gray` ≈ `0x8b95a1`. Not changed here because
`theme.rs` is being reworked for light/dark theming; apply the numbers when that lands and re-measure
for the light theme.

### 4. State conveyed by color alone (cheap)
`ui::badge` shows status as a colored dot plus text, which is fine, but list-row hover/selection
and the engine connection indicator in the sidebar rely on color for state. Keep a text label
wherever a dot is used (the badge already does; verify new pages follow it).

### 5. Fixed pixel layout limits text scaling (needs design)
Text scales now, but widths/heights set in `px` do not: sidebar `w(px(220.))` (`app.rs`), table column
widths (`ui.rs` `Col::Fixed`), toast `max_w(px(520.))`, titlebar strip `h(px(28.))`. At 150–200% some
labels truncate or overflow. Convert text-bearing containers to `rems`/`min_w` and let columns
flex; add a test screenshot at 200% to the manual checklist.

### 6. Small type (cheap, policy)
Many controls use `text_xs` (12 px at 100%): buttons, badges, table cells (19 uses). Below the usual
12–13 px comfort minimum for dense UI. Keeping 12 px at 100% is acceptable now that text scales, but
consider bumping buttons to `text_sm`.

### 7. No reduced-motion/high-contrast handling (low)
Skie has no animations yet, so reduced motion is moot today. There is no OS "increase contrast"
integration; a high-contrast theme variant belongs in the theming work.

### 8. Icon-only and unlabeled controls (watch item)
The only icon use is the search field prefix (decorative). Future icon-only buttons need a tooltip
and an accessible name once GPUI exposes one (see gap 1).

### 9. Text selection and copy (needs design)
Log and inspect views render text as `div`s; users cannot select/copy ranges (only whole-view copy
if added). Selectable text is a significant a11y and usability item; plan on a read-only
`gpui-component` text/editor view for logs and JSON inspect.

## Manual checklist for each release
- Launch with `SKIE_TEXT_SCALE=1.5` and `2.0`; walk every page; note clipped text.
- Tab through every page: every action reachable, focus always visible (will fail until gap 2).
- Measure any new color pair with a contrast checker; add it to the table above.
- Check the window at the minimum size (820×520) at 150% text.
