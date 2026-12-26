//! Rendering: a pure function from [`App`] state to widgets.

mod containers;
mod detail;
mod form;
mod help;
mod images;
mod kube;
mod lists;
mod table;

use std::borrow::Cow;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Tabs, Wrap};

use crate::app::{App, UpdateStatus};
use crate::engine::Connection;
use crate::page::Page;

/// Draw the whole interface into `frame`.
pub fn render(app: &App, frame: &mut Frame<'_>) {
    let [tabs_area, body_area, status_area, help_area] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let titles = Page::ALL.iter().map(|page| Line::from(page.title()));
    let mut block = Block::bordered().title(" skie ");
    if let Some(update) = update_badge(app.update_status()) {
        block = block.title_top(update);
    }
    let tabs = Tabs::new(titles)
        .select(app.page().index())
        .block(block)
        .highlight_style(
            Style::new()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        );
    frame.render_widget(tabs, tabs_area);

    render_body(app, frame, body_area);
    frame.render_widget(status_line(app), status_area);
    frame.render_widget(
        Paragraph::new(help(app)).style(Style::new().add_modifier(Modifier::DIM)),
        help_area,
    );
}

fn render_body(app: &App, frame: &mut Frame<'_>, area: Rect) {
    if app.help_open() {
        help::render(app.page(), frame, area);
        return;
    }
    if let Some(open) = app.form() {
        form::render(open, frame, area);
        return;
    }
    // An open container view stays readable even if the engine drops out underneath it.
    if let Some(open) = app.detail() {
        detail::render(open, frame, area);
        return;
    }
    // Kubernetes and the machines do not go through the Podman API, so they work with the
    // engine down.
    match app.page() {
        Page::Kubernetes => {
            kube::render(app, frame, area);
            return;
        }
        Page::Machines => {
            lists::machines(app, frame, area);
            return;
        }
        Page::Quadlets => {
            lists::quadlets(app, frame, area);
            return;
        }
        _ => {}
    }
    if *app.connection() != Connection::Running {
        let message = Paragraph::new(app.connection().describe())
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .block(Block::new().borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM));
        frame.render_widget(message, area);
        return;
    }
    match app.page() {
        Page::Containers => containers::render(app, frame, area),
        Page::Images => images::render(app, frame, area),
        Page::Pods => lists::pods(app, frame, area),
        Page::Volumes => lists::volumes(app, frame, area),
        Page::Networks => lists::networks(app, frame, area),
        Page::Kubernetes | Page::Machines | Page::Quadlets => {}
    }
}

/// A quiet note in the top-right corner while a newer release is known about.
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
    Some(Line::styled(text, Style::new().fg(Color::Yellow)).right_aligned())
}

/// The notice if there is one, else the connection state.
fn status_line(app: &App) -> Paragraph<'static> {
    if let Some(notice) = app.notice() {
        let color = if notice.is_error {
            Color::Red
        } else {
            Color::Green
        };
        return Paragraph::new(Span::styled(
            format!(" {}", notice.text),
            Style::new().fg(color),
        ));
    }
    let info = &app.snapshot().info;
    let text = if *app.connection() == Connection::Running {
        format!(
            " ● Podman {} on {}",
            info.version.version, info.host.hostname
        )
    } else {
        format!(" ○ {}", app.connection().describe())
    };
    Paragraph::new(text)
}

/// The key hints for the current screen.
fn help(app: &App) -> Cow<'static, str> {
    if app.help_open() {
        return Cow::Borrowed(help::HELP);
    }
    app.form().map_or_else(
        || Cow::Borrowed(page_help(app)),
        |open| Cow::Owned(form::help(open)),
    )
}

fn page_help(app: &App) -> &'static str {
    use crate::list::Mode;
    if let Some(open) = app.detail() {
        return detail::help(open);
    }
    let mode = match app.page() {
        Page::Containers => app.containers().mode(),
        Page::Images => app.images().mode(),
        Page::Pods => app.pods().mode(),
        Page::Volumes => app.volumes().mode(),
        Page::Networks => app.networks().mode(),
        Page::Kubernetes => app
            .kube()
            .session()
            .map_or_else(|| app.kube().contexts().mode(), |open| open.list().mode()),
        Page::Machines => app.machines().list().mode(),
        Page::Quadlets => app.quadlets().list().mode(),
    };
    match mode {
        Mode::Filtering => " type to filter   Enter: keep   Esc: clear ",
        Mode::Prompting(_) => " type an image to pull   Enter: pull   Esc: cancel ",
        Mode::ConfirmRemove { .. } => " y: remove   any other key: cancel ",
        Mode::ConfirmPrune => " y: prune   any other key: cancel ",
        Mode::Browsing if app.page() == Page::Machines => {
            " j/k move  s start  x stop  n new  d remove  R refresh  / filter  Tab page  q quit "
        }
        Mode::Browsing if app.page() == Page::Quadlets => {
            " j/k move  s start  x stop  r restart  Enter definition  u unit  t status  o logs  e edit  n new  d remove  / filter  q quit "
        }
        Mode::Browsing if app.page() == Page::Kubernetes => {
            if app.kube().session().is_some() {
                " [ ] kind  Enter open  i describe  y yaml  a all namespaces  d delete  +/- scale  r restart  b back  / filter "
            } else {
                " j/k move  Enter connect  e enable/start k3s  x stop  D delete  / filter  R reload  q quit "
            }
        }
        Mode::Browsing if matches!(app.page(), Page::Volumes | Page::Networks) => {
            " j/k move  Enter inspect  n new  d remove  P prune unused  / filter  q quit "
        }
        Mode::Browsing if app.page() == Page::Pods => {
            " j/k move  Enter inspect  n new  s start  x stop  d remove  / filter  q quit "
        }
        Mode::Browsing if app.page() == Page::Images => {
            " j/k move  Enter run  p pull  d remove  / filter  R refresh  Tab page  q quit "
        }
        Mode::Browsing => {
            " j/k move  Enter logs  i inspect  n new  s/x/r start/stop/restart  d remove  / filter  q quit "
        }
    }
}

/// A small box centered over `area`, drawn in `color`; used for confirmations and prompts.
fn popup(frame: &mut Frame<'_>, area: Rect, text: String, color: Color) {
    let [row] = Layout::vertical([Constraint::Length(3)])
        .flex(Flex::Center)
        .areas(area);
    let [popup] = Layout::horizontal([Constraint::Length(60)])
        .flex(Flex::Center)
        .areas(row);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .block(Block::bordered().border_style(Style::new().fg(color))),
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
            status: "Up 3 minutes".to_owned(),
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
    fn every_page_title_is_in_the_tab_bar() {
        let text = screen(&app(), 100, 10);
        for page in Page::ALL {
            assert!(
                text.contains(page.title()),
                "{} missing from {text}",
                page.title()
            );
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
            "running",
            "exited",
            "8080->80/tcp",
            "Up 3 minutes",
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
            "Kubernetes contexts (2/2)",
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
    fn a_failed_log_stream_says_why() {
        let mut app = connected(vec![container("web", "running")]);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let session = app.detail().expect("open").session();
        app.handle_msg(Msg::LogEnded {
            session,
            error: Some("connection reset".to_owned()),
        });
        let text = screen(&app, 100, 12);
        assert!(text.contains("log failed: connection reset"), "{text}");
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
            "Images (2/2)",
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
            "Pods (2/2)",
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
            "Volumes (1/1)",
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
        for expected in ["Networks (1/1)", "app-net", "bridge", "10.89.0.0/24", "dns"] {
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
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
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
        assert!(text.contains("y: prune"), "help follows the prompt: {text}");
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
        let text = screen(&app, 100, 30);
        for expected in [
            "Keys · Volumes",
            "delete ALL unused volumes",
            "filter",
            "Everywhere",
            "any key: close help",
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
            "Machines (2/2)",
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
            "Quadlets on machine dev (2/2)",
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
            text.contains("s start") && text.contains("e edit"),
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
    fn the_stopped_machine_message_points_at_the_machines_page() {
        let mut app = app();
        app.handle_msg(Msg::State {
            connection: Connection::MachineStopped("dev".to_owned()),
            snapshot: None,
        });
        let text = screen(&app, 120, 10);
        assert!(text.contains("Machines page (7)"), "{text}");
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
