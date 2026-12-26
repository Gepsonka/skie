//! The Kubernetes page: the kubeconfig's contexts, then the objects of the chosen one.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Paragraph, Wrap};
use skie_kube::objects::Object;
use skie_kube::resources::{Deployment, Health, Namespace, Node, Pod, Service, age};
use skie_kube::{KubeContext, ResourceKind};

use super::images::now_unix;
use super::table::{self, Spec};
use crate::app::App;
use crate::kube::{Config, KINDS, Loadable, Session};
use crate::kube_worker::KubeItems;
use crate::list::ListState;
use crate::local_cluster::{Confirm, LocalCluster};
use skie_kube::cluster::State;

pub(super) fn render(app: &App, frame: &mut Frame<'_>, area: Rect) {
    let state = app.kube();
    match state.config() {
        Config::NotLoaded | Config::Loading => {
            message(frame, area, "Reading the kubeconfig…", Color::Reset);
        }
        Config::Loaded {
            contexts,
            current,
            warnings,
            kubectl_installed,
        } => {
            if let Some(session) = state.session() {
                render_session(session, frame, area);
                return;
            }
            let notes = notes(warnings, *kubectl_installed);
            let note_rows = u16::try_from(notes.len()).unwrap_or(0);
            let local = state.local();
            let card = local_card(local, contexts);
            let card_rows = u16::try_from(card.len()).unwrap_or(0).saturating_add(2);
            let [banner, cluster, body] = Layout::vertical([
                Constraint::Length(note_rows),
                Constraint::Length(card_rows),
                Constraint::Min(0),
            ])
            .areas(area);
            frame.render_widget(
                Paragraph::new(card)
                    .wrap(Wrap { trim: true })
                    .block(Block::bordered().title(" Local Kubernetes cluster ")),
                cluster,
            );
            if !notes.is_empty() {
                frame.render_widget(
                    Paragraph::new(notes)
                        .style(Style::new().fg(Color::Yellow))
                        .wrap(Wrap { trim: true }),
                    banner,
                );
            }
            render_contexts(state.contexts(), contexts, current.as_deref(), frame, body);
        }
    }
}

/// What the cluster card says: its state, then the keys, the running step or the question.
fn local_card(local: &LocalCluster, contexts: &[KubeContext]) -> Vec<Line<'static>> {
    let (dot, status, color) = match (local.step(), local.state()) {
        (Some(step), _) => ("●", step.to_owned(), Color::Yellow),
        (None, Some(Ok(State::Running))) => ("●", "Running".to_owned(), Color::Green),
        (None, Some(Ok(State::Starting))) => ("●", "Starting…".to_owned(), Color::Yellow),
        (None, Some(Ok(State::Stopped))) => ("○", "Stopped".to_owned(), Color::DarkGray),
        (None, Some(Ok(State::Missing))) => ("○", "Not enabled".to_owned(), Color::DarkGray),
        (None, Some(Err(error))) => ("!", error.clone(), Color::Red),
        (None, None) => ("○", "Checking…".to_owned(), Color::DarkGray),
    };
    let mut head = vec![Span::styled(
        format!(" {dot} {status}"),
        Style::new().fg(color),
    )];
    if contexts
        .iter()
        .any(|found| found.name == skie_kube::cluster::CONTEXT)
        && local.is_running()
    {
        head.push(Span::styled(
            format!(
                "   context {} · 127.0.0.1:6443",
                skie_kube::cluster::CONTEXT
            ),
            Style::new().fg(Color::Cyan),
        ));
    }
    let hint = match (local.confirm(), local.step(), local.state()) {
        (Some(Confirm::Restart), ..) => Line::styled(
            " The Podman machine's cgroup settings must change and the machine restart; running containers stop.  y: continue   any other key: cancel",
            Style::new().fg(Color::Yellow),
        ),
        (Some(Confirm::Delete), ..) => Line::styled(
            " Delete the cluster, everything in it, its data and the skie context?  y: delete   any other key: cancel",
            Style::new().fg(Color::Yellow),
        ),
        (None, Some(_), _) => Line::styled(
            " Working… this can take minutes the first time.",
            Style::new().add_modifier(Modifier::DIM),
        ),
        (None, None, Some(Ok(State::Missing))) => {
            dim(" e: create a single-node k3s cluster in the Podman machine (127.0.0.1:6443)")
        }
        (None, None, Some(Ok(State::Stopped))) => dim(" e: start   D: delete"),
        (None, None, Some(Ok(State::Starting))) => dim(" x: stop   D: delete"),
        (None, None, Some(Ok(State::Running))) => dim(
            " Enter on the skie context to open it   x: stop   D: delete   L on an image: load it",
        ),
        (None, None, Some(Err(_)) | None) => dim(" R: check again"),
    };
    let mut lines = vec![Line::from(head), hint];
    if let Some(error) = local.error() {
        lines.push(Line::styled(
            format!(" ! {error}"),
            Style::new().fg(Color::Red),
        ));
    }
    lines
}

fn dim(text: &str) -> Line<'static> {
    Line::styled(text.to_owned(), Style::new().add_modifier(Modifier::DIM))
}

/// Warnings worth showing above the context list.
fn notes(warnings: &[String], kubectl_installed: bool) -> Vec<Line<'static>> {
    let mut notes: Vec<Line<'static>> = warnings
        .iter()
        .map(|warning| Line::raw(format!(" ! {warning}")))
        .collect();
    if !kubectl_installed {
        notes.push(Line::raw(
            " ! kubectl was not found on PATH: install it to browse clusters.",
        ));
    }
    notes
}

fn render_contexts(
    list: &ListState,
    contexts: &[KubeContext],
    current: Option<&str>,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let spec = Spec {
        title: "Kubernetes contexts",
        noun: "contexts",
        empty: "No contexts found in $KUBECONFIG or ~/.kube/config.",
        header: &["", "NAME", "CLUSTER", "USER", "NAMESPACE", "SERVER"],
        widths: &[
            Constraint::Length(2),
            Constraint::Fill(2),
            Constraint::Fill(2),
            Constraint::Fill(2),
            Constraint::Length(14),
            Constraint::Fill(3),
        ],
        cells: &|context: &KubeContext| {
            vec![
                Cell::from(if Some(context.name.as_str()) == current {
                    "*"
                } else {
                    ""
                }),
                Cell::from(context.name.clone()),
                Cell::from(context.cluster.clone()),
                Cell::from(context.user.clone()),
                Cell::from(context.namespace.clone().unwrap_or_default()),
                Cell::from(context.server.clone().unwrap_or_default()),
            ]
        },
        confirm: &|name| format!("Remove {name}? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, list, contexts);
}

fn render_session(session: &Session, frame: &mut Frame<'_>, area: Rect) {
    let title = title(session, area.width);
    match session.items() {
        Loadable::Loading => {
            frame.render_widget(
                Paragraph::new("Loading…")
                    .alignment(Alignment::Center)
                    .block(Block::bordered().title(format!(" {title} "))),
                area,
            );
        }
        Loadable::Failed(error) => {
            frame.render_widget(
                Paragraph::new(format!("{error}\n\nb: back to the contexts   R: try again"))
                    .style(Style::new().fg(Color::Red))
                    .wrap(Wrap { trim: true })
                    .block(Block::bordered().title(format!(" {title} "))),
                area,
            );
        }
        Loadable::Ready(items) => render_items(session, items, &title, frame, area),
    }
}

/// `dev · apps · [Pods] Deployments Jobs …`, or only the neighbours of the current kind where that
/// is too long to fit: `dev · apps · ‹ Pods [Deployments] Jobs › 2/11`.
fn title(session: &Session, width: u16) -> String {
    /// Room for the borders, the filter and the count the table adds.
    const MARGIN: usize = 24;

    let label = |kind: &ResourceKind| {
        if *kind == session.kind() {
            format!("[{}]", kind.plural())
        } else {
            kind.plural().to_owned()
        }
    };
    let place = format!(
        "{} · {}",
        session.context(),
        session.namespace().unwrap_or("all namespaces")
    );
    let all: Vec<String> = KINDS.iter().map(label).collect();
    let full = format!("{place} · {}", all.join(" "));
    if full.chars().count().saturating_add(MARGIN) <= usize::from(width) {
        return full;
    }
    let current = KINDS.iter().position(|kind| *kind == session.kind());
    let current = current.unwrap_or(0);
    let nearby: Vec<String> = all
        .into_iter()
        .skip(current.saturating_sub(1))
        .take(if current == 0 { 2 } else { 3 })
        .collect();
    format!(
        "{place} · ‹ {} › {}/{}",
        nearby.join(" "),
        current.saturating_add(1),
        KINDS.len()
    )
}

const fn health_style(health: Health) -> Style {
    match health {
        Health::Ok => Style::new().fg(Color::Green),
        Health::Warn => Style::new().fg(Color::Yellow),
        Health::Bad => Style::new().fg(Color::Red),
        Health::Unknown => Style::new().fg(Color::DarkGray),
    }
}

fn render_items(
    session: &Session,
    items: &KubeItems,
    title: &str,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let now = now_unix();
    let list = session.list();
    match items {
        KubeItems::Pods(rows) => pods(rows, list, title, now, frame, area),
        KubeItems::Deployments(rows) => deployments(rows, list, title, now, frame, area),
        KubeItems::Services(rows) => services(rows, list, title, now, frame, area),
        KubeItems::Objects(rows) => objects(rows, session.kind(), list, title, now, frame, area),
        KubeItems::Nodes(rows) => nodes(rows, list, title, now, frame, area),
        KubeItems::Namespaces(rows) => namespaces(rows, list, title, frame, area),
    }
}

fn message(frame: &mut Frame<'_>, area: Rect, text: &str, color: Color) {
    frame.render_widget(
        Paragraph::new(text.to_owned())
            .style(Style::new().fg(color))
            .alignment(Alignment::Center)
            .block(Block::bordered().title(" Kubernetes ")),
        area,
    );
}

fn pods(rows: &[Pod], list: &ListState, title: &str, now: i64, frame: &mut Frame<'_>, area: Rect) {
    let spec = Spec {
        title,
        noun: "pods",
        empty: "No pods here.",
        header: &[
            "NAMESPACE",
            "NAME",
            "READY",
            "STATUS",
            "RESTARTS",
            "NODE",
            "AGE",
        ],
        widths: &[
            Constraint::Length(16),
            Constraint::Fill(3),
            Constraint::Length(7),
            Constraint::Length(18),
            Constraint::Length(9),
            Constraint::Fill(1),
            Constraint::Length(8),
        ],
        cells: &|pod: &Pod| {
            vec![
                Cell::from(pod.namespace.clone()),
                Cell::from(pod.name.clone()),
                Cell::from(pod.ready.clone()),
                Cell::from(pod.status.clone()).style(health_style(pod.health)),
                Cell::from(pod.restarts.to_string()),
                Cell::from(pod.node.clone()),
                Cell::from(age(&pod.created, now)),
            ]
        },
        confirm: &|name| format!("Delete pod {name} from the cluster? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, list, rows);
}

fn deployments(
    rows: &[Deployment],
    list: &ListState,
    title: &str,
    now: i64,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let spec = Spec {
        title,
        noun: "deployments",
        empty: "No deployments here.",
        header: &[
            "NAMESPACE",
            "NAME",
            "READY",
            "UP-TO-DATE",
            "AVAILABLE",
            "AGE",
        ],
        widths: &[
            Constraint::Length(16),
            Constraint::Fill(3),
            Constraint::Length(8),
            Constraint::Length(11),
            Constraint::Length(10),
            Constraint::Length(8),
        ],
        cells: &|deployment: &Deployment| {
            vec![
                Cell::from(deployment.namespace.clone()),
                Cell::from(deployment.name.clone()),
                Cell::from(format!("{}/{}", deployment.ready, deployment.desired))
                    .style(health_style(deployment.health)),
                Cell::from(deployment.updated.to_string()),
                Cell::from(deployment.available.to_string()),
                Cell::from(age(&deployment.created, now)),
            ]
        },
        confirm: &|name| format!("Delete deployment {name} from the cluster? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, list, rows);
}

fn services(
    rows: &[Service],
    list: &ListState,
    title: &str,
    now: i64,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let spec = Spec {
        title,
        noun: "services",
        empty: "No services here.",
        header: &[
            "NAMESPACE",
            "NAME",
            "TYPE",
            "CLUSTER-IP",
            "EXTERNAL",
            "PORTS",
            "AGE",
        ],
        widths: &[
            Constraint::Length(16),
            Constraint::Fill(2),
            Constraint::Length(12),
            Constraint::Length(16),
            Constraint::Fill(1),
            Constraint::Fill(2),
            Constraint::Length(8),
        ],
        cells: &|service: &Service| {
            vec![
                Cell::from(service.namespace.clone()),
                Cell::from(service.name.clone()),
                Cell::from(service.kind.clone()),
                Cell::from(service.cluster_ip.clone()),
                Cell::from(service.external.clone()),
                Cell::from(service.ports.clone()),
                Cell::from(age(&service.created, now)),
            ]
        },
        confirm: &|name| format!("Delete service {name} from the cluster? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, list, rows);
}

/// Any of the kinds that are a name, perhaps a state, and a few facts.
fn objects(
    rows: &[Object],
    kind: ResourceKind,
    list: &ListState,
    title: &str,
    now: i64,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let noun = kind.plural().to_lowercase();
    let facts: Vec<String> = kind.columns().iter().map(|c| c.to_uppercase()).collect();
    let mut header = vec!["NAMESPACE", "NAME"];
    let mut widths = vec![Constraint::Length(16), Constraint::Fill(2)];
    if kind.has_status() {
        header.push("STATUS");
        widths.push(Constraint::Length(12));
    }
    for fact in &facts {
        header.push(fact);
        widths.push(match fact.as_str() {
            "KEYS" | "HOSTS" => Constraint::Fill(2),
            "DONE" | "ACCESS" | "CAPACITY" => Constraint::Length(9),
            _ => Constraint::Fill(1),
        });
    }
    header.push("AGE");
    widths.push(Constraint::Length(8));
    let spec = Spec {
        title,
        noun: &noun,
        empty: &format!("No {noun} here."),
        header: &header,
        widths: &widths,
        cells: &|object: &Object| {
            let mut cells = vec![
                Cell::from(object.namespace.clone()),
                Cell::from(object.name.clone()),
            ];
            if kind.has_status() {
                cells.push(match &object.status {
                    Some((label, health)) => Cell::from(label.clone()).style(health_style(*health)),
                    None => Cell::from(""),
                });
            }
            cells.extend(object.facts.iter().map(|fact| Cell::from(fact.text(now))));
            cells.push(Cell::from(age(&object.created, now)));
            cells
        },
        confirm: &|name| {
            let kind = kind.label().to_lowercase();
            format!("Delete {kind} {name} from the cluster? (y/N)")
        },
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, list, rows);
}

fn nodes(
    rows: &[Node],
    list: &ListState,
    title: &str,
    now: i64,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let spec = Spec {
        title,
        noun: "nodes",
        empty: "No nodes.",
        header: &["NAME", "STATUS", "ROLES", "VERSION", "AGE"],
        widths: &[
            Constraint::Fill(2),
            Constraint::Length(10),
            Constraint::Fill(1),
            Constraint::Length(14),
            Constraint::Length(8),
        ],
        cells: &|node: &Node| {
            vec![
                Cell::from(node.name.clone()),
                Cell::from(if node.ready { "Ready" } else { "NotReady" })
                    .style(health_style(node.health)),
                Cell::from(node.roles.clone()),
                Cell::from(node.version.clone()),
                Cell::from(age(&node.created, now)),
            ]
        },
        confirm: &|name| format!("Delete node {name}? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, list, rows);
}

fn namespaces(
    rows: &[Namespace],
    list: &ListState,
    title: &str,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let spec = Spec {
        title,
        noun: "namespaces",
        empty: "No namespaces.",
        header: &["NAME", "STATUS"],
        widths: &[Constraint::Fill(2), Constraint::Fill(1)],
        cells: &|namespace: &Namespace| {
            vec![
                Cell::from(namespace.name.clone()),
                Cell::from(namespace.status.clone()),
            ]
        },
        confirm: &|name| format!("Delete namespace {name} and everything in it? (y/N)"),
        prune: "",
        prompt: "",
    };
    table::render_list(frame, area, &spec, list, rows);
}
