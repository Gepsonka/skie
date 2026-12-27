//! Rendering: a pure function from [`App`] state to widgets.

mod containers;
mod detail;
mod form;
mod help;
mod images;
mod kube;
mod lists;
mod paint;
mod picker;
mod table;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::app::{App, UpdateStatus};
use crate::engine::{Connection, Resource};
use crate::help::{DETAIL, NAMES, hints, is_list, keys_now};
use crate::info::{Lines, Look, Scroll};
use crate::list::Mode;
use crate::page::Page;
use crate::theme;

/// Width of the list of pages on the left.
const SIDEBAR: u16 = 22;
/// The least terminal size that has room for it.
const SIDEBAR_FROM: (u16, u16) = (110, 22);

/// Draw the whole interface into `frame`.
pub fn render(app: &App, frame: &mut Frame<'_>) {
    let area = frame.area();
    let (width, height) = SIDEBAR_FROM;
    frame
        .buffer_mut()
        .set_style(area, Style::new().fg(theme::text()).bg(theme::bg()));
    let [main_area, status_area, help_area] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(status_height(app, area)),
        Constraint::Length(1),
    ])
    .areas(area);
    let body_area = if area.width >= width && area.height >= height {
        let [side, body] =
            Layout::horizontal([Constraint::Length(SIDEBAR), Constraint::Min(0)]).areas(main_area);
        sidebar(app, frame, side);
        body
    } else {
        let [tabs, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(main_area);
        frame.render_widget(tab_bar(app.page(), tabs.width), tabs);
        body
    };

    render_body(app, frame, body_area);
    if let Some(open) = app.picker() {
        picker::render(open, frame, body_area);
    }
    if let Some(question) = app.question() {
        popup(frame, body_area, format!("{question} (y/N)"), theme::red());
    }
    frame
        .buffer_mut()
        .set_style(status_area, Style::new().bg(theme::sidebar()));
    render_status(app, frame, status_area);
    let hints = help(app, usize::from(help_area.width));
    frame.render_widget(
        Paragraph::new(hint_line(&hints)).style(Style::new().bg(theme::sidebar())),
        help_area,
    );
}

/// The pages from top to bottom, with their digit and how many things they have.
fn sidebar(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let block = theme::panel()
        .title(" skie ")
        .style(Style::new().fg(theme::text()).bg(theme::sidebar()));
    let inner = usize::from(block.inner(area).width);
    let snapshot = app.snapshot();
    let lines: Vec<Line<'static>> = Page::ALL
        .into_iter()
        .map(|page| {
            let number = match page {
                Page::Containers => snapshot.containers.len(),
                Page::Pods => snapshot.pods.len(),
                Page::Images => snapshot.images.len(),
                Page::Volumes => snapshot.volumes.len(),
                Page::Networks => snapshot.networks.len(),
                Page::Compose => app.projects().len(),
                Page::Secrets => snapshot.secrets.len(),
                Page::Tasks => app.tasks().running().count(),
                Page::Extensions => app.extensions().installed().map_or(0, <[_]>::len),
                _ => 0,
            };
            let number = if number == 0 {
                String::new()
            } else {
                number.to_string()
            };
            let digit = page.digit().unwrap_or(' ');
            let room = inner
                .saturating_sub(page.title().chars().count())
                .saturating_sub(4);
            if page == app.page() {
                return Line::styled(
                    format!(" {digit} {}{number:>room$} ", page.title()),
                    theme::current(),
                );
            }
            let counted = if page == Page::Tasks {
                theme::amber()
            } else {
                theme::info()
            };
            Line::from(vec![
                Span::styled(format!(" {digit} "), Style::new().fg(theme::accent_text())),
                Span::styled(page.title(), Style::new().fg(theme::text_dim())),
                Span::styled(format!("{number:>room$} "), Style::new().fg(counted)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// The pages in one line: as many as fit around the current one, with `‹` and `›` where there
/// are more.
fn tab_bar(current: Page, width: u16) -> Line<'static> {
    let title = |page: Page| {
        page.digit().map_or_else(
            || format!(" {} ", page.title()),
            |digit| format!(" {digit} {} ", page.title()),
        )
    };
    let room = usize::from(width).saturating_sub(2);
    let at = current.index();
    let last = Page::ALL.len().saturating_sub(1);
    let long = |page: &Page| title(*page).chars().count();
    let (mut from, mut to) = (at, at);
    let mut used = long(&current);
    // Grow in turn to the right and to the left while there is room.
    loop {
        let before_growing = (from, to);
        if to < last
            && let Some(more) = Page::ALL.get(to.saturating_add(1)).map(long)
            && used.saturating_add(more) <= room
        {
            to = to.saturating_add(1);
            used = used.saturating_add(more);
        }
        if let Some(before) = from.checked_sub(1)
            && let Some(more) = Page::ALL.get(before).map(long)
            && used.saturating_add(more) <= room
        {
            from = before;
            used = used.saturating_add(more);
        }
        if (from, to) == before_growing {
            break;
        }
    }
    let mut spans = vec![Span::raw(if from > 0 { "‹" } else { " " })];
    for page in Page::ALL.get(from..=to).unwrap_or_default() {
        let style = if *page == current {
            theme::current()
        } else {
            theme::quiet()
        };
        spans.push(Span::styled(title(*page), style));
    }
    spans.push(Span::raw(if to < last { "›" } else { " " }));
    Line::from(spans)
}

fn render_body(app: &App, frame: &mut Frame<'_>, area: Rect) {
    if let Some(scroll) = app.help() {
        help::render(app.page(), scroll, frame, area);
        return;
    }
    if let Some(open) = app.form() {
        form::render(open, frame, area);
        return;
    }
    // An open detail view stays readable even if the engine drops out underneath it.
    if let Some(open) = app.detail() {
        detail::render(open, frame, area);
        return;
    }
    if let Some(lines) = app.lines() {
        text_page(app.page(), &lines, app.scroll(), frame, area);
        return;
    }
    match app.page() {
        Page::Containers => containers::render(app, frame, area),
        Page::Images => images::render(app, frame, area),
        Page::Pods => lists::pods(app, frame, area),
        Page::Volumes => lists::volumes(app, frame, area),
        Page::Networks => lists::networks(app, frame, area),
        Page::Compose => lists::compose(app, frame, area),
        Page::Secrets => lists::secrets(app, frame, area),
        Page::Tools => lists::tools(app, frame, area),
        Page::Registries => lists::registries(app, frame, area),
        Page::Connections => lists::connections(app, frame, area),
        Page::Tasks => lists::tasks(app, frame, area),
        Page::Extensions => lists::extensions(app, frame, area),
        Page::Kubernetes => kube::render(app, frame, area),
        Page::Machines => lists::machines(app, frame, area),
        Page::Quadlets => lists::quadlets(app, frame, area),
        // Always text.
        Page::Dashboard | Page::Docker | Page::Troubleshooting | Page::Settings => {}
    }
}

/// A page that is text, broken to fit and scrolled.
fn text_page(page: Page, lines: &Lines, scroll: &Scroll, frame: &mut Frame<'_>, area: Rect) {
    let block = theme::panel()
        .title(format!(" {} ", page.title()))
        .padding(ratatui::widgets::Padding::horizontal(1));
    let inner = block.inner(area);
    let rows = lines.wrapped(usize::from(inner.width));
    let height = usize::from(inner.height);
    let first = scroll.first_row(rows.len(), height);
    let shown: Vec<Line<'_>> = rows
        .iter()
        .skip(first)
        .take(height)
        .map(|line| {
            let style = match line.look {
                Look::Plain => return paint::labelled(&line.text),
                Look::Heading => theme::heading(),
                Look::Good => Style::new().fg(theme::green()).add_modifier(Modifier::BOLD),
                Look::Bad => Style::new().fg(theme::red()).add_modifier(Modifier::BOLD),
                Look::Dim => theme::quiet(),
                Look::Command => Style::new().fg(theme::amber()),
            };
            Line::styled(line.text.as_str(), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(shown).block(block), area);
}

/// A quiet note at the right of the status line while a newer release is known about.
fn update_badge(status: &UpdateStatus) -> Option<Line<'static>> {
    let text = match status {
        UpdateStatus::Idle | UpdateStatus::Checking => return None,
        UpdateStatus::Available(available) if available.refusal.is_none() => {
            format!(
                " skie-tui {} is out · U installs it ",
                available.info.version
            )
        }
        UpdateStatus::Available(available) => {
            format!(" skie-tui {} is out ", available.info.version)
        }
        UpdateStatus::Installing(available) => {
            format!(" updating to {}… ", available.info.version)
        }
        UpdateStatus::Installed(version) => format!(" {version} installed · restart to use it "),
    };
    Some(Line::styled(text, Style::new().fg(theme::amber())).right_aligned())
}

/// The notice if there is one, else what is going on, else the connection state; and on the right
/// whether there is a newer release.
fn render_status(app: &App, frame: &mut Frame<'_>, area: Rect) {
    frame.render_widget(status_line(app, area.width), area);
    if let Some(badge) = update_badge(app.update_status()) {
        let width = u16::try_from(badge.width()).unwrap_or(u16::MAX);
        // It never covers a notice.
        if app.notice().is_none() && area.width > width.saturating_add(40) {
            let [_, right] =
                Layout::horizontal([Constraint::Min(0), Constraint::Length(width)]).areas(area);
            frame.render_widget(badge, right);
        }
    }
}

/// A notice, broken to fit the screen.
fn notice_rows(text: &str, width: u16) -> Vec<crate::info::Line> {
    let mut lines = Lines::default();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    lines.push(Look::Plain, text);
    lines.wrapped(usize::from(width).saturating_sub(2))
}

/// How many rows the status line takes: more than one only for a long failure, of which the Tasks
/// page has the rest.
fn status_height(app: &App, area: Rect) -> u16 {
    const MOST: u16 = 5;
    app.notice()
        .filter(|notice| notice.is_error)
        .map_or(1, |notice| {
            u16::try_from(notice_rows(&notice.text, area.width).len())
                .unwrap_or(MOST)
                .min(MOST)
                .min(area.height / 3)
                .max(1)
        })
}

fn status_line(app: &App, width: u16) -> Paragraph<'static> {
    if let Some(notice) = app.notice() {
        let color = if notice.is_error {
            theme::red()
        } else {
            theme::green()
        };
        let lines: Vec<Line<'static>> = notice_rows(&notice.text, width)
            .into_iter()
            .map(|row| Line::raw(format!(" {}", row.text)))
            .collect();
        return Paragraph::new(lines).style(Style::new().fg(color));
    }
    let running = app.progress();
    if let Some(latest) = running.last() {
        let more = match running.len() {
            1 => String::new(),
            number => format!("  (+{} more, see Tasks)", number.saturating_sub(1)),
        };
        return Paragraph::new(Span::styled(
            format!(" ⧗ {latest}{more}"),
            Style::new().fg(theme::amber()),
        ));
    }
    Paragraph::new(engine_line(app))
}

/// Which engine is in use, or why there is none.
fn engine_line(app: &App) -> Line<'static> {
    let dot = |sign: &'static str, color| Span::styled(sign, Style::new().fg(color));
    match app.connection() {
        Connection::Running => {
            let info = &app.snapshot().info;
            let mut spans = vec![
                dot(" ● ", theme::green()),
                Span::raw(format!("Podman {}", info.version.version)),
                Span::styled(format!(" on {}", info.host.hostname), theme::quiet()),
            ];
            if let Some(engine) = &app.snapshot().remote {
                spans.push(Span::styled(
                    format!("  ssh {}", engine.name),
                    Style::new().fg(theme::info()),
                ));
                if engine.read_only {
                    spans.push(Span::styled("  read-only", Style::new().fg(theme::amber())));
                }
            }
            Line::from(spans)
        }
        other => {
            let color = match other {
                Connection::Connecting | Connection::MachineStarting(_) => theme::amber(),
                Connection::MachineStopped(_) | Connection::NoMachine => theme::gray(),
                _ => theme::red(),
            };
            Line::from(vec![dot(" ○ ", color), Span::raw(other.describe())])
        }
    }
}

/// The key hints with their keys in the accent: `s start  x stop` or `y: yes   other: no`.
fn hint_line(hints: &str) -> Line<'static> {
    let parts = || {
        hints
            .split("  ")
            .map(str::trim)
            .filter(|part| !part.is_empty())
    };
    let named = parts().any(|part| {
        part.split_once(": ")
            .is_some_and(|(key, _)| !key.is_empty())
    });
    let (between, after) = if named { (": ", "   ") } else { (" ", "  ") };
    let mut spans = vec![Span::raw(" ")];
    for part in parts() {
        let pair = if named {
            part.split_once(": ")
        } else {
            part.split_once(NAMES).or_else(|| part.split_once(' '))
        };
        if let Some((key, what)) = pair {
            spans.push(Span::styled(key.to_owned(), theme::heading()));
            spans.push(Span::styled(
                format!("{between}{what}{after}"),
                theme::quiet(),
            ));
        } else {
            spans.push(Span::styled(format!("{part}{after}"), theme::quiet()));
        }
    }
    Line::from(spans)
}

/// The key hints for the current screen.
fn help(app: &App, width: usize) -> String {
    if app.question().is_some() {
        return " y: yes   any other key: no ".to_owned();
    }
    if let Some(open) = app.form() {
        return form::help(open);
    }
    if let Some(open) = app.picker() {
        return picker::help(open).to_owned();
    }
    if app.help().is_some() {
        return help::HELP.to_owned();
    }
    if let Some(open) = app.detail() {
        if open.search().1 {
            return " type to find   Enter: next match   Esc: stop ".to_owned();
        }
        let tail = if matches!(open.resource(), Resource::Kube | Resource::Task) {
            "m actions  q back "
        } else {
            "v l u h y i tabs  m actions  q back "
        };
        return hints(DETAIL, tail, width);
    }
    let fixed = match app.mode() {
        Mode::Filtering => " type to filter   Enter: keep   Esc: clear ",
        Mode::Prompting(_) => " type an image to pull   Enter: pull   Esc: cancel ",
        Mode::ConfirmRemove { .. } | Mode::ConfirmRemoveMarked(_) => {
            " y: remove   any other key: cancel "
        }
        Mode::ConfirmPrune => " y: remove them   any other key: cancel ",
        Mode::Browsing => {
            let keys = keys_now(app.page(), app.kube().session().is_some());
            let tail = if is_list(app.page()) {
                "m actions  : go to  / filter  ? keys  q quit "
            } else {
                "m actions  : go to  ? keys  q quit "
            };
            return hints(keys, tail, width);
        }
    };
    fixed.to_owned()
}

/// A small box centered over `area`, drawn in `color`; used for confirmations and prompts.
fn popup(frame: &mut Frame<'_>, area: Rect, text: String, color: Color) {
    const WIDTH: u16 = 64;
    let width = WIDTH.min(area.width);
    let long = text.chars().count();
    let rows = long
        .div_ceil(usize::from(width.saturating_sub(4).max(1)))
        .max(1);
    let height = u16::try_from(rows.saturating_add(2)).unwrap_or(u16::MAX);
    let [row] = Layout::vertical([Constraint::Length(height.min(area.height))])
        .flex(Flex::Center)
        .areas(area);
    let [popup] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(row);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(theme::outlined(color)),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_kube::KubeContext;
    use skie_kube::resources::{Namespace as KubeNamespace, Pod as KubePod};
    use skie_podman::models::{
        Container, Image, Network, Pod, PodContainer, PortMapping, Subnet, Volume,
    };

    use super::render;
    use crate::app::App;
    use crate::engine::{Connection, Msg, Resource, Snapshot};
    use crate::kube_worker::{KubeItems, KubeQuery};
    use crate::page::Page;

    fn screen(app: &App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test backend");
        terminal.draw(|frame| render(app, frame)).expect("draw");
        let buffer = terminal.backend().buffer();
        buffer
            .content()
            .chunks(usize::from(width.max(1)))
            .map(|row| {
                row.iter()
                    .map(ratatui::buffer::Cell::symbol)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn app() -> App {
        let (commands, _inbox) = mpsc::channel();
        App::new(commands)
    }

    fn connected(containers: Vec<Container>) -> App {
        with_snapshot(Snapshot {
            containers,
            ..Snapshot::default()
        })
    }

    fn with_snapshot(snapshot: Snapshot) -> App {
        let mut app = app();
        app.handle_msg(Msg::State {
            connection: Connection::Running,
            snapshot: Some(Box::new(snapshot)),
        });
        app
    }

    fn container(name: &str, state: &str) -> Container {
        Container {
            id: format!("id-{name}"),
            names: vec![name.to_owned()],
            image: "docker.io/library/nginx:latest".to_owned(),
            state: state.to_owned(),
            status: "healthy".to_owned(),
            started_at: crate::watch::now_unix() - 180,
            ports: vec![PortMapping {
                host_port: 8080,
                container_port: 80,
                range: 1,
                protocol: "tcp".to_owned(),
                ..PortMapping::default()
            }],
            ..Container::default()
        }
    }

    #[test]
    fn a_narrow_screen_has_a_tab_bar_that_keeps_the_page_in_view() {
        let mut app = app();
        for _ in Page::ALL {
            for width in [40, 80, 109] {
                let text = screen(&app, width, 30);
                let bar = text.lines().next().unwrap_or_default();
                assert!(bar.contains(app.page().title()), "{width}: {bar}");
            }
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        let text = screen(&app, 80, 10);
        let bar = text.lines().next().unwrap_or_default();
        assert!(bar.contains("1 Containers") && bar.contains('›'), "{bar}");
    }

    #[test]
    fn a_wide_screen_lists_every_page_with_its_number() {
        let app = connected(vec![container("web", "running"), container("db", "exited")]);
        let text = screen(&app, 130, 30);
        for page in Page::ALL {
            assert!(text.contains(page.title()), "{page:?}: {text}");
        }
        let row = text
            .lines()
            .find(|line| line.contains(" 1 Containers"))
            .unwrap_or_default();
        assert!(row.contains("2 │"), "how many there are: {row}");
    }

    fn typed(app: &mut App, text: &str) {
        for letter in text.chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE));
        }
    }

    #[test]
    fn the_menu_shows_each_action_with_its_key() {
        let mut app = connected(vec![container("web", "running")]);
        typed(&mut app, "m");
        let text = screen(&app, 100, 30);
        for expected in [
            "Containers",
            "Enter follow the logs",
            "K     kill",
            "Esc: close",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
    }

    #[test]
    fn the_palette_narrows_down_while_typing() {
        let mut app = connected(vec![container("web", "running")]);
        typed(&mut app, ":troub");
        let text = screen(&app, 100, 30);
        assert!(text.contains("› troub█"), "{text}");
        assert!(text.contains("▶ Troubleshooting"), "{text}");
        typed(&mut app, "zzz");
        assert!(screen(&app, 100, 30).contains("Nothing matches"));
    }

    #[test]
    fn a_question_shows_over_everything_with_its_keys() {
        let mut app = connected(vec![container("web", "running")]);
        typed(&mut app, "K");
        let text = screen(&app, 90, 20);
        assert!(text.contains("Kill web?"), "{text}");
        assert!(text.contains("y: yes"), "{text}");
    }

    #[test]
    fn marks_and_the_sorting_show_in_the_title() {
        let mut app = connected(vec![container("web", "running"), container("db", "exited")]);
        typed(&mut app, " S");
        let text = screen(&app, 90, 20);
        assert!(
            text.contains("Containers (2) 1 marked by image ↑"),
            "{text}"
        );
        assert_eq!(text.matches('✓').count(), 1, "{text}");
    }

    #[test]
    fn a_long_error_is_shown_to_its_end() {
        let mut app = connected(vec![container("web", "running")]);
        typed(&mut app, "i");
        app.handle_msg(Msg::Inspect {
            resource: Resource::Container,
            id: "id-web".to_owned(),
            result: Err(format!("{}the reason", "word ".repeat(20))),
        });
        assert!(screen(&app, 60, 12).contains("the reason"));
    }

    #[test]
    fn what_is_searched_for_is_marked_in_the_text() {
        let mut app = connected(vec![container("web", "running")]);
        typed(&mut app, "i");
        app.handle_msg(Msg::Inspect {
            resource: Resource::Container,
            id: "id-web".to_owned(),
            result: Ok("one\nTwo two\nthree".to_owned()),
        });
        typed(&mut app, "/two");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let mut terminal = Terminal::new(TestBackend::new(60, 10)).expect("test backend");
        terminal.draw(|frame| render(&app, frame)).expect("draw");
        let marked: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .filter(|cell| cell.bg == crate::theme::amber())
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert_eq!(marked, "Twotwo", "both, whatever the case");
    }

    #[test]
    fn every_page_draws_at_every_size() {
        let mut app = connected(vec![container("web", "running")]);
        for _ in Page::ALL {
            for (width, height) in [(0, 0), (1, 1), (9, 4), (30, 8), (80, 24), (200, 60)] {
                let _ = screen(&app, width, height);
                typed(&mut app, "m");
                let _ = screen(&app, width, height);
                app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            }
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
    }

    #[test]
    fn a_missing_engine_explains_itself_instead_of_showing_a_list() {
        let mut app = app();
        app.handle_msg(Msg::State {
            connection: Connection::NoPodman,
            snapshot: None,
        });
        let text = screen(&app, 100, 10);
        assert!(text.contains("Podman is not installed"), "{text}");
    }

    #[test]
    fn connected_containers_are_listed_with_their_details() {
        let app = connected(vec![container("web", "running"), container("db", "exited")]);
        let text = screen(&app, 120, 12);
        for expected in [
            "web",
            "db",
            "nginx:latest",
            "healthy",
            "exited",
            "8080->80/tcp",
            "3 minutes ago",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
    }

    #[test]
    fn long_container_names_are_not_cut_off() {
        let name = "supabase_realtime_some-long-project-name";
        let app = connected(vec![container(name, "running")]);
        let text = screen(&app, 140, 10);
        assert!(text.contains(name), "{name} missing from {text}");
    }

    #[test]
    fn an_empty_engine_says_there_are_no_containers() {
        let text = screen(&connected(Vec::new()), 100, 10);
        assert!(text.contains("No containers"), "{text}");
    }

    #[test]
    fn the_filter_is_shown_and_applied() {
        let mut app = connected(vec![container("web", "running"), container("db", "exited")]);
        for code in ['/', 'w', 'e'] {
            app.handle_key(KeyEvent::new(KeyCode::Char(code), KeyModifiers::NONE));
        }
        let text = screen(&app, 120, 12);
        assert!(text.contains("/we"), "filter text missing from {text}");
        assert!(text.contains("web"), "match missing from {text}");
        assert!(!text.contains("exited"), "non-match still shown in {text}");
    }

    #[test]
    fn the_remove_prompt_names_the_container() {
        let mut app = connected(vec![container("web", "running")]);
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        let text = screen(&app, 120, 14);
        assert!(text.contains("Remove web?"), "{text}");
    }

    fn kube_context(name: &str, current: bool) -> (KubeContext, bool) {
        (
            KubeContext {
                name: name.to_owned(),
                cluster: format!("{name}-cluster"),
                user: format!("{name}-user"),
                namespace: Some("apps".to_owned()),
                server: Some(format!("https://{name}.example:6443")),
            },
            current,
        )
    }

    #[test]
    fn the_kubernetes_page_works_with_podman_down_and_lists_contexts() {
        let mut app = app();
        app.handle_msg(Msg::State {
            connection: Connection::NoPodman,
            snapshot: None,
        });
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        assert!(
            screen(&app, 110, 10).contains("Reading the kubeconfig"),
            "shown while the config is read"
        );
        let contexts: Vec<KubeContext> = [kube_context("dev", true), kube_context("prod", false)]
            .into_iter()
            .map(|(context, _)| context)
            .collect();
        app.handle_msg(Msg::KubeConfig {
            contexts,
            current: Some("dev".to_owned()),
            warnings: vec!["bad.yaml: not yaml".to_owned()],
            kubectl_installed: false,
        });
        let text = screen(&app, 140, 18);
        for expected in [
            "Kubernetes contexts (2",
            "dev-cluster",
            "prod-user",
            "https://dev.example:6443",
            "! bad.yaml: not yaml",
            "kubectl was not found",
            "*",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
        assert!(
            !text.contains("Podman is not installed"),
            "Podman's state does not matter here: {text}"
        );
    }

    #[test]
    fn a_connected_context_shows_its_pods_under_a_kind_strip() {
        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        app.handle_msg(Msg::KubeConfig {
            contexts: vec![kube_context("dev", true).0],
            current: None,
            warnings: Vec::new(),
            kubectl_installed: true,
        });
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            screen(&app, 140, 10).contains("Loading"),
            "waits for the cluster"
        );
        app.handle_msg(Msg::KubeNamespaces {
            context: "dev".to_owned(),
            result: Ok(vec![KubeNamespace {
                name: "apps".to_owned(),
                status: "Active".to_owned(),
            }]),
        });
        let query = KubeQuery {
            context: "dev".to_owned(),
            namespace: Some("apps".to_owned()),
            kind: skie_kube::ResourceKind::Pod,
        };
        app.handle_msg(Msg::KubeItems {
            query,
            result: Ok(KubeItems::Pods(vec![KubePod {
                name: "web-1".to_owned(),
                namespace: "apps".to_owned(),
                status: "CrashLoopBackOff".to_owned(),
                health: skie_kube::resources::Health::Bad,
                ready: "0/1".to_owned(),
                restarts: 7,
                node: "n1".to_owned(),
                created: String::new(),
                containers: Vec::new(),
            }])),
        });
        let text = screen(&app, 140, 12);
        for expected in [
            "dev · apps · [Pods] Deployments Jobs Cron jobs Services",
            "web-1",
            "CrashLoopBackOff",
            "0/1",
            "7",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
    }

    #[test]
    fn an_unreachable_cluster_says_why_and_how_to_leave() {
        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        app.handle_msg(Msg::KubeConfig {
            contexts: vec![kube_context("dev", true).0],
            current: None,
            warnings: Vec::new(),
            kubectl_installed: true,
        });
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_msg(Msg::KubeNamespaces {
            context: "dev".to_owned(),
            result: Err("connection refused".to_owned()),
        });
        let text = screen(&app, 120, 10);
        assert!(text.contains("connection refused"), "{text}");
        assert!(text.contains("b: back to the contexts"), "{text}");
    }

    #[test]
    fn kubernetes_text_views_open_in_the_viewer_with_their_own_tab_label() {
        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        app.handle_msg(Msg::KubeConfig {
            contexts: vec![kube_context("dev", true).0],
            current: None,
            warnings: Vec::new(),
            kubectl_installed: true,
        });
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_msg(Msg::KubeNamespaces {
            context: "dev".to_owned(),
            result: Ok(vec![KubeNamespace {
                name: "apps".to_owned(),
                status: "Active".to_owned(),
            }]),
        });
        let query = KubeQuery {
            context: "dev".to_owned(),
            namespace: Some("apps".to_owned()),
            kind: skie_kube::ResourceKind::Pod,
        };
        app.handle_msg(Msg::KubeItems {
            query,
            result: Ok(KubeItems::Pods(vec![KubePod {
                name: "web-1".to_owned(),
                namespace: "apps".to_owned(),
                status: "Running".to_owned(),
                health: skie_kube::resources::Health::Ok,
                ready: "1/1".to_owned(),
                restarts: 0,
                node: "n1".to_owned(),
                created: String::new(),
                containers: Vec::new(),
            }])),
        });
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
        app.handle_msg(Msg::Inspect {
            resource: Resource::Kube,
            id: "yaml:dev/apps/web-1".to_owned(),
            result: Ok("kind: Pod\nmetadata:\n  name: web-1".to_owned()),
        });
        let text = screen(&app, 120, 12);
        assert!(text.contains("[YAML]"), "{text}");
        assert!(text.contains("kind: Pod"), "{text}");
        assert!(!text.contains("[Inspect]"), "{text}");
    }

    #[test]
    fn small_kinds_are_listed_with_their_facts() {
        use crate::kube_worker::{KubeItems, KubeQuery};
        use skie_kube::ResourceKind;

        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        app.handle_msg(Msg::KubeConfig {
            contexts: vec![kube_context("dev", true).0],
            current: None,
            warnings: Vec::new(),
            kubectl_installed: true,
        });
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for _ in 0..2 {
            app.handle_key(KeyEvent::new(KeyCode::Char(']'), KeyModifiers::NONE));
        }
        let jobs = r#"{"items":[{"metadata":{"name":"migrate","namespace":"apps"},"spec":{},
            "status":{"conditions":[{"type":"Failed","status":"True"}]}}]}"#;
        let namespace = app.kube().session().expect("open").namespace();
        app.handle_msg(Msg::KubeItems {
            query: KubeQuery {
                context: "dev".to_owned(),
                namespace: namespace.map(str::to_owned),
                kind: ResourceKind::Job,
            },
            result: skie_kube::objects::parse(ResourceKind::Job, jobs)
                .map(KubeItems::Objects)
                .map_err(|error| error.to_string()),
        });
        let text = screen(&app, 100, 12);
        for expected in [
            "‹ Deployments [Jobs] Cron jobs › 3/11",
            "migrate",
            "Failed",
            "DONE",
            "0/1",
        ] {
            assert!(text.contains(expected), "{expected}: {text}");
        }
        let wide = screen(&app, 200, 12);
        assert!(wide.contains("Pods Deployments [Jobs]"), "{wide}");
        assert!(wide.contains("Volume claims Nodes Namespaces"), "{wide}");

        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(screen(&app, 100, 12).contains("[Logs]"), "its logs open");
    }

    #[test]
    fn the_detail_view_shows_streamed_logs_with_escape_codes_removed() {
        let mut app = connected(vec![container("web", "running")]);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let session = app.detail().expect("open").session();
        app.handle_msg(Msg::LogChunk {
            session,
            text: "\u{1b}[32mserver ready\u{1b}[0m\nlistening on :80\n".to_owned(),
        });
        let text = screen(&app, 100, 12);
        assert!(text.contains("server ready"), "{text}");
        assert!(text.contains("listening on :80"), "{text}");
        assert!(
            !text.contains('\u{1b}'),
            "escape codes must never reach the terminal: {text:?}"
        );
        assert!(text.contains("[Logs]"), "active tab marked: {text}");
        assert!(text.contains("following"), "follow state shown: {text}");
    }

    #[test]
    fn the_detail_view_shows_inspect_output_and_failures() {
        let mut app = connected(vec![container("web", "running")]);
        app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
        assert!(screen(&app, 100, 12).contains("Loading"), "waiting state");
        app.handle_msg(Msg::Inspect {
            resource: Resource::Container,
            id: "id-web".to_owned(),
            result: Ok("{\n  \"Name\": \"web\"\n}".to_owned()),
        });
        let text = screen(&app, 100, 12);
        assert!(text.contains("\"Name\": \"web\""), "{text}");
        assert!(text.contains("[Inspect]"), "{text}");

        app.handle_msg(Msg::Inspect {
            resource: Resource::Container,
            id: "id-web".to_owned(),
            result: Err("no such container".to_owned()),
        });
        assert!(
            screen(&app, 100, 12).contains("no such container"),
            "failure shown"
        );
    }

    #[test]
    fn a_long_failure_gets_the_rows_it_needs() {
        let mut app = connected(vec![container("web", "running")]);
        let error = format!("{} the end", "something went wrong".repeat(8));
        app.handle_msg(Msg::Done(Err(error)));
        let text = screen(&app, 80, 20);
        assert!(text.contains("the end"), "{text}");
        assert!(text.contains("q quit"), "the keys stay: {text}");
        app.handle_msg(Msg::Done(Err("x ".repeat(4000))));
        assert!(screen(&app, 80, 20).contains("web"), "the page stays");
    }

    #[test]
    fn a_failed_log_stream_says_why() {
        let mut app = connected(vec![container("web", "running")]);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let session = app.detail().expect("open").session();
        app.handle_msg(Msg::LogEnded {
            session,
            error: Some("connection reset".to_owned()),
        });
        let text = screen(&app, 100, 12);
        assert!(text.contains("· failed"), "{text}");
        assert!(text.contains("│connection reset"), "{text}");
    }

    #[test]
    fn the_detail_view_survives_a_dropped_engine_and_tiny_terminals() {
        let mut app = connected(vec![container("web", "running")]);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        app.handle_msg(Msg::State {
            connection: Connection::Unreachable("gone".to_owned()),
            snapshot: None,
        });
        assert!(screen(&app, 100, 12).contains("web"), "view stays");
        for (width, height) in [(0, 0), (1, 1), (5, 3), (20, 5)] {
            let _ = screen(&app, width, height);
        }
    }

    fn image(id: &str, tag: &str) -> Image {
        Image {
            id: format!("sha256:{id}"),
            repo_tags: vec![tag.to_owned()],
            size: 1_500_000,
            created: 1,
            containers: 2,
            ..Image::default()
        }
    }

    fn on_images(images: Vec<Image>) -> App {
        let mut app = with_snapshot(Snapshot {
            images,
            ..Snapshot::default()
        });
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        app
    }

    #[test]
    fn images_are_listed_with_tag_size_age_and_usage() {
        let app = on_images(vec![
            image("aaa111222333444", "docker.io/library/alpine:3.20"),
            image("bbb111222333444", "docker.io/library/nginx:latest"),
        ]);
        let text = screen(&app, 120, 12);
        for expected in [
            "Images (2)",
            "docker.io/library/alpine",
            "3.20",
            "latest",
            "aaa111222333",
            "1.5 MB",
            "years ago",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
    }

    #[test]
    fn an_empty_image_list_suggests_pulling() {
        let text = screen(&on_images(Vec::new()), 100, 10);
        assert!(text.contains("No images yet"), "{text}");
        assert!(text.contains("Press p to pull"), "{text}");
    }

    #[test]
    fn the_pull_prompt_shows_what_is_typed() {
        let mut app = on_images(vec![image("aaa111222333444", "alpine:3.20")]);
        for typed in "predis".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(typed), KeyModifiers::NONE));
        }
        let text = screen(&app, 120, 12);
        assert!(text.contains("Pull image: redis"), "{text}");
    }

    #[test]
    fn the_image_remove_prompt_names_the_image() {
        let mut app = on_images(vec![image("aaa111222333444", "alpine:3.20")]);
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        let text = screen(&app, 120, 12);
        assert!(text.contains("Remove alpine:3.20? (y/N)"), "{text}");
    }

    fn pod(name: &str, status: &str) -> Pod {
        Pod {
            id: format!("pod-id-{name}-0123456789"),
            name: name.to_owned(),
            status: status.to_owned(),
            created: "2026-11-27T00:13:48+01:00".to_owned(),
            containers: vec![PodContainer::default(), PodContainer::default()],
            ..Pod::default()
        }
    }

    fn on_page(snapshot: Snapshot, digit: char) -> App {
        let mut app = with_snapshot(snapshot);
        app.handle_key(KeyEvent::new(KeyCode::Char(digit), KeyModifiers::NONE));
        app
    }

    #[test]
    fn pods_are_listed_with_status_and_container_count() {
        let app = on_page(
            Snapshot {
                pods: vec![pod("api", "Running"), pod("worker", "Exited")],
                ..Snapshot::default()
            },
            '2',
        );
        let text = screen(&app, 120, 12);
        for expected in [
            "Pods (2)",
            "api",
            "worker",
            "Running",
            "Exited",
            "pod-id-api-0",
            "ago",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
    }

    #[test]
    fn removing_a_pod_warns_that_its_containers_go_too() {
        let mut app = on_page(
            Snapshot {
                pods: vec![pod("api", "Running")],
                ..Snapshot::default()
            },
            '2',
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE));
        let text = screen(&app, 120, 12);
        assert!(
            text.contains("Remove pod api and its containers?"),
            "{text}"
        );
    }

    #[test]
    fn volumes_are_listed_with_driver_and_mountpoint() {
        let volume = Volume {
            name: "pgdata".to_owned(),
            driver: "local".to_owned(),
            mountpoint: "/var/lib/containers/pgdata/_data".to_owned(),
            created_at: "2026-11-27T00:13:48+01:00".to_owned(),
            ..Volume::default()
        };
        let app = on_page(
            Snapshot {
                volumes: vec![volume],
                ..Snapshot::default()
            },
            '4',
        );
        let text = screen(&app, 120, 12);
        for expected in [
            "Volumes (1)",
            "pgdata",
            "local",
            "/var/lib/containers/pgdata/_data",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
    }

    #[test]
    fn networks_are_listed_with_subnets_and_options() {
        let network = Network {
            name: "app-net".to_owned(),
            driver: "bridge".to_owned(),
            subnets: vec![Subnet {
                subnet: "10.89.0.0/24".to_owned(),
                gateway: "10.89.0.1".to_owned(),
            }],
            dns_enabled: true,
            ..Network::default()
        };
        let app = on_page(
            Snapshot {
                networks: vec![network],
                ..Snapshot::default()
            },
            '5',
        );
        let text = screen(&app, 120, 12);
        for expected in ["Networks (1)", "app-net", "bridge", "10.89.0.0/24", "dns"] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
    }

    #[test]
    fn empty_lists_say_so_and_a_filter_with_no_match_says_that() {
        for (digit, expected) in [
            ('2', "No pods yet."),
            ('4', "No volumes yet."),
            ('5', "No networks yet."),
        ] {
            let text = screen(&on_page(Snapshot::default(), digit), 100, 10);
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
        let mut app = on_page(
            Snapshot {
                pods: vec![pod("api", "Running")],
                ..Snapshot::default()
            },
            '2',
        );
        for typed in "/zzz".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(typed), KeyModifiers::NONE));
        }
        let text = screen(&app, 100, 10);
        assert!(text.contains("No pods match the filter."), "{text}");
    }

    #[test]
    fn pods_volumes_and_networks_open_an_inspect_view() {
        let snapshot = Snapshot {
            pods: vec![pod("api", "Running")],
            volumes: vec![Volume {
                name: "pgdata".to_owned(),
                ..Volume::default()
            }],
            networks: vec![Network {
                name: "app-net".to_owned(),
                ..Network::default()
            }],
            ..Snapshot::default()
        };
        for (digit, resource, id) in [
            ('2', Resource::Pod, "pod-id-api-0123456789"),
            ('4', Resource::Volume, "pgdata"),
            ('5', Resource::Network, "app-net"),
        ] {
            let mut app = on_page(snapshot.clone(), digit);
            app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
            app.handle_msg(Msg::Inspect {
                resource,
                id: id.to_owned(),
                result: Ok("{\n  \"Marker\": 1\n}".to_owned()),
            });
            let text = screen(&app, 100, 12);
            assert!(text.contains("\"Marker\": 1"), "{resource:?}: {text}");
            assert!(
                text.contains(resource.noun()),
                "{resource:?} named in the title: {text}"
            );
            assert!(
                !text.contains("[Logs]"),
                "{resource:?} has no logs tab: {text}"
            );
        }
    }

    #[test]
    fn pruning_asks_in_plain_words_about_data_loss() {
        let mut app = on_page(
            Snapshot {
                volumes: vec![Volume {
                    name: "pgdata".to_owned(),
                    ..Volume::default()
                }],
                ..Snapshot::default()
            },
            '4',
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::NONE));
        let text = screen(&app, 120, 12);
        assert!(
            text.contains("Delete ALL unused volumes and their data?"),
            "{text}"
        );
        assert!(
            text.contains("y: remove"),
            "help follows the prompt: {text}"
        );
    }

    #[test]
    fn the_run_form_shows_fields_values_hints_and_the_error() {
        let mut app = connected(Vec::new());
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        for typed in "nginx".chars() {
            app.handle_key(KeyEvent::new(KeyCode::Char(typed), KeyModifiers::NONE));
        }
        let text = screen(&app, 110, 20);
        for expected in [
            "Run a container",
            "Image",
            "nginx",
            "Name",
            "Ports",
            "host:container",
            "Remove when it exits",
            "[ ]",
            "Image is required",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
        assert!(
            text.contains("Enter: run"),
            "key hints name the action: {text}"
        );
    }

    #[test]
    fn a_long_form_scrolls_to_keep_the_focused_field_visible() {
        let mut app = connected(Vec::new());
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        for _ in 0..10 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        let text = screen(&app, 100, 9);
        assert!(
            text.contains("Remove when it exits"),
            "last field visible: {text}"
        );
        assert!(
            !text.contains("Image  "),
            "first field scrolled away: {text}"
        );
    }

    #[test]
    fn the_help_overlay_lists_the_current_pages_keys() {
        let mut app = on_page(Snapshot::default(), '4');
        app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        let text = screen(&app, 100, 44);
        for expected in [
            "Keys · Volumes",
            "delete ALL unused volumes",
            "filter",
            "Everywhere",
            "any other key: close help",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
        assert!(
            !text.contains("start / stop / restart"),
            "container keys are not shown: {text}"
        );
    }

    #[test]
    fn a_known_update_is_a_quiet_note_in_the_corner() {
        use crate::update::{Available, UpdateInfo, UpdateReport};
        let (commands, _inbox) = mpsc::channel();
        let (updates, _requests) = mpsc::channel();
        let mut app = App::new(commands).with_updates(updates);
        assert!(!screen(&app, 120, 10).contains("is out"));
        let found = |refusal: Option<&str>| UpdateReport::Checked {
            explicit: false,
            result: Ok(Some(Available {
                info: UpdateInfo {
                    version: "0.2.0".to_owned(),
                    url: "u".to_owned(),
                    assets: Vec::new(),
                },
                refusal: refusal.map(str::to_owned),
            })),
        };
        app.handle_update(found(None));
        let text = screen(&app, 120, 10);
        assert!(
            text.contains("skie-tui 0.2.0 is out · U installs it"),
            "{text}"
        );
        app.handle_update(found(Some("managed by dpkg")));
        let text = screen(&app, 120, 10);
        assert!(text.contains("skie-tui 0.2.0 is out"), "{text}");
        assert!(!text.contains("U installs it"), "{text}");
    }

    #[test]
    fn machines_are_listed_with_their_state_and_resources_even_with_podman_down() {
        let mut app = app();
        app.handle_msg(Msg::State {
            connection: Connection::MachineStopped("dev".to_owned()),
            snapshot: None,
        });
        app.handle_key(KeyEvent::new(KeyCode::Char('7'), KeyModifiers::NONE));
        assert!(
            screen(&app, 110, 10).contains("Listing the Podman machines"),
            "while waiting"
        );
        app.handle_msg(Msg::Machines(Ok(vec![
            skie_podman::machine::Machine {
                name: "dev".to_owned(),
                default: true,
                running: false,
                vm_type: "wsl".to_owned(),
                cpus: 6,
                memory: 2_000_000_000,
                disk_size: 100_000_000_000,
                ..skie_podman::machine::Machine::default()
            },
            skie_podman::machine::Machine {
                name: "ci".to_owned(),
                running: true,
                ..skie_podman::machine::Machine::default()
            },
        ])));
        let text = screen(&app, 120, 12);
        for expected in [
            "Machines (2)",
            "dev",
            "wsl",
            "Stopped",
            "Running",
            "2.0 GB",
            "100.0 GB",
            "*",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
        assert!(
            text.contains("Machines page") || text.contains("s start"),
            "{text}"
        );
    }

    #[test]
    fn quadlets_are_listed_with_kind_state_and_unit_even_with_podman_down() {
        use crate::quadlet_worker::QuadletList;

        let mut app = app();
        app.handle_msg(Msg::State {
            connection: Connection::MachineStopped("dev".to_owned()),
            snapshot: None,
        });
        app.handle_key(KeyEvent::new(KeyCode::Char('8'), KeyModifiers::NONE));
        assert!(
            screen(&app, 110, 10).contains("Listing the quadlets"),
            "while waiting"
        );
        let item = |name: &str, status: &str| skie_quadlet::Quadlet {
            name: name.to_owned(),
            unit_name: String::new(),
            path: String::new(),
            status: status.to_owned(),
            app: String::new(),
        };
        app.handle_msg(Msg::Quadlets(Ok(QuadletList {
            quadlets: vec![
                item("web.container", "active/running"),
                item("data.volume", "inactive/dead"),
            ],
            place: "machine dev".to_owned(),
        })));
        let text = screen(&app, 120, 12);
        for expected in [
            "Quadlets on machine dev (2)",
            "web.container",
            "active/running",
            "web.service",
            "data.volume",
            "data-volume.service",
            "Volume",
        ] {
            assert!(text.contains(expected), "{expected} missing from {text}");
        }
        assert!(
            text.contains("s start") && text.contains("x stop"),
            "{text}"
        );
    }

    #[test]
    fn the_cluster_card_shows_each_state_and_what_to_press() {
        use crate::cluster_worker::ClusterReport;
        use skie_kube::cluster::State;

        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        app.handle_msg(Msg::KubeConfig {
            contexts: vec![kube_context("skie", false).0],
            current: None,
            warnings: Vec::new(),
            kubectl_installed: true,
        });
        let show = |app: &App| screen(app, 140, 18);
        let text = show(&app);
        assert!(
            text.contains("Local Kubernetes cluster") && text.contains("Checking"),
            "{text}"
        );
        for (state, expected) in [
            (State::Missing, "e: create a single-node k3s cluster"),
            (State::Stopped, "e: start   D: delete"),
            (State::Running, "Enter on the skie context to open it"),
        ] {
            let text = show(&app_with_cluster(state.clone()));
            assert!(text.contains(expected), "{state:?}: {text}");
        }
        let mut app = app_with_cluster(State::Running);
        let text = show(&app);
        assert!(
            text.contains("Running")
                && text.contains("context skie")
                && text.contains("127.0.0.1:6443"),
            "{text}"
        );
        app.handle_msg(Msg::Cluster(ClusterReport::Progress(
            "Creating the cluster…".to_owned(),
        )));
        assert!(
            show(&app).contains("Creating the cluster…"),
            "progress shows"
        );
        app.handle_msg(Msg::Cluster(ClusterReport::Finished(
            Err("boom".to_owned()),
        )));
        assert!(show(&app).contains("! boom"), "failures stay visible");
    }

    fn app_with_cluster(state: skie_kube::cluster::State) -> App {
        use crate::cluster_worker::ClusterReport;

        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('6'), KeyModifiers::NONE));
        app.handle_msg(Msg::KubeConfig {
            contexts: vec![kube_context("skie", false).0],
            current: None,
            warnings: Vec::new(),
            kubectl_installed: true,
        });
        app.handle_msg(Msg::Cluster(ClusterReport::State(Ok(state))));
        app
    }

    #[test]
    fn the_cluster_questions_are_asked_on_the_card() {
        use crate::cluster_worker::{ClusterOutcome, ClusterReport};
        use skie_kube::cluster::State;

        let mut app = app_with_cluster(State::Running);
        app.handle_key(KeyEvent::new(KeyCode::Char('D'), KeyModifiers::NONE));
        let text = screen(&app, 140, 18);
        assert!(
            text.contains("Delete the cluster") && text.contains("y: delete"),
            "{text}"
        );
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        app.handle_msg(Msg::Cluster(ClusterReport::Finished(Ok(
            ClusterOutcome::NeedsRestart,
        ))));
        let text = screen(&app, 160, 18);
        assert!(
            text.contains("machine restart") && text.contains("y: continue"),
            "{text}"
        );
    }

    #[test]
    fn quadlets_without_a_machine_explain_where_to_go() {
        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('8'), KeyModifiers::NONE));
        app.handle_msg(Msg::Quadlets(Err(
            "Quadlets live inside the Podman machine: start one on the Machines page (7)"
                .to_owned(),
        )));
        let text = screen(&app, 120, 10);
        assert!(text.contains("Machines page (7)"), "{text}");
        assert!(text.contains("R: try again"), "{text}");
    }

    #[test]
    fn a_machine_listing_failure_is_shown_with_the_way_forward() {
        let mut app = app();
        app.handle_key(KeyEvent::new(KeyCode::Char('7'), KeyModifiers::NONE));
        app.handle_msg(Msg::Machines(Err("podman exploded".to_owned())));
        let text = screen(&app, 120, 10);
        assert!(text.contains("podman exploded"), "{text}");
    }

    #[test]
    fn a_stopped_machine_says_which_key_starts_it() {
        let mut app = app();
        app.handle_msg(Msg::State {
            connection: Connection::MachineStopped("dev".to_owned()),
            snapshot: None,
        });
        let text = screen(&app, 120, 10);
        assert!(text.contains("Press s to start it"), "{text}");
    }

    #[test]
    fn tiny_terminals_do_not_panic() {
        let app = connected(vec![container("web", "running")]);
        for (width, height) in [(0, 0), (1, 1), (5, 2), (20, 3), (30, 6)] {
            let _ = screen(&app, width, height);
        }
        let mut with_help = connected(Vec::new());
        with_help.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
        for (width, height) in [(0, 0), (1, 1), (5, 3), (20, 5), (30, 8)] {
            let _ = screen(&with_help, width, height);
        }
        let mut with_form = connected(Vec::new());
        with_form.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        for (width, height) in [(0, 0), (1, 1), (5, 3), (20, 5), (30, 8)] {
            let _ = screen(&with_form, width, height);
        }
    }
}
