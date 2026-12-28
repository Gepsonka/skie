//! The Troubleshooting page ([`Route::Troubleshooting`]): what stands between Skie and Podman, what
//! to do about it, and a report to attach to an issue.
//!
//! The setup page answers "is everything here?"; this one answers "it is here, so why does it not
//! work?". It opens from the pages that cannot reach Podman, Settings, the Help menu and the
//! command palette.

use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use gpui::{ClickEvent, Context, Div, FontWeight, Rgba, Stateful, Task, div, prelude::*, rems};
use gpui_component::{Icon, IconName};
use skie_podman::{
    diagnostics::{self, Diagnosis, Endpoint, EndpointState},
    machine::Machine,
};

use crate::{
    app::{Page, Route, Skie},
    engine::{Change, Connection, Engine},
    fmt,
    logview::strip_ansi,
    menu, settings, theme,
    ui::{self, Kind, button, card, code_block, page},
};

/// What the page shows between renders.
#[derive(Default)]
pub struct TroubleState {
    /// The last finished check; `None` until the first one finishes.
    pub found: Option<Found>,
    pub checking: bool,
    /// "Restart machine" was clicked and awaits confirmation.
    confirm_restart: bool,
    scroll: gpui::ScrollHandle,
    task: Option<Task<()>>,
}

pub struct Found {
    pub diagnosis: Diagnosis,
    basis: Basis,
    pub report: String,
    /// Skie's own crash reports, newest first.
    crashes: Vec<PathBuf>,
}

/// What Skie knew when a check began. The check is out of date once this has changed.
#[derive(Clone, PartialEq, Eq)]
struct Basis {
    connection: Connection,
    /// A machine was being started, stopped or changed.
    machine_busy: bool,
}

impl Basis {
    fn of(engine: &Engine) -> Self {
        Self {
            connection: engine.connection.clone(),
            machine_busy: engine.busy.iter().any(|key| key.starts_with("machine:")),
        }
    }
}

/// Something the page offers to do about what it found.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Fix {
    Setup,
    Settings,
    Machines,
    Connections,
    Start(String),
    Restart(String),
    Reconnect,
}

impl Fix {
    const fn label(&self) -> &'static str {
        match self {
            Self::Setup => "Open setup",
            Self::Settings => "Open Settings",
            Self::Machines => "Open Podman Machines",
            Self::Connections => "Open Connections",
            Self::Start(_) => "Start machine",
            Self::Restart(_) => "Restart machine…",
            Self::Reconnect => "Reconnect",
        }
    }

    const fn id(&self) -> &'static str {
        match self {
            Self::Setup => "trouble-setup",
            Self::Settings => "trouble-settings",
            Self::Machines => "trouble-machines",
            Self::Connections => "trouble-connections",
            Self::Start(_) => "trouble-start",
            Self::Restart(_) => "trouble-restart",
            Self::Reconnect => "trouble-reconnect",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Advice {
    fine: bool,
    title: String,
    text: String,
    fixes: Vec<Fix>,
}

fn problem(title: impl Into<String>, text: impl Into<String>, fixes: Vec<Fix>) -> Advice {
    Advice {
        fine: false,
        title: title.into(),
        text: text.into(),
        fixes,
    }
}

/// The first thing that is wrong on the way to the engine; later ones only follow from it.
/// `custom_socket`: the engine address comes from the settings.
fn advise(connection: &Connection, d: &Diagnosis, custom_socket: bool) -> Advice {
    let restart = || {
        d.machine()
            .filter(|m| m.running && !custom_socket)
            .map(|m| Fix::Restart(m.name.clone()))
    };
    if d.answers() {
        if let Connection::Unreachable(e) = connection {
            return problem(
                "Podman answers, but not properly",
                format!("It replied to a first contact, then something went wrong: {e}"),
                std::iter::once(Fix::Reconnect).chain(restart()).collect(),
            );
        }
        return Advice {
            fine: true,
            title: "Podman is working".to_owned(),
            text: "Skie can reach it. If something else is wrong, the report below helps to find out what.".to_owned(),
            fixes: restart().into_iter().collect(),
        };
    }
    if custom_socket {
        return problem(
            "The engine socket from Settings does not work",
            "Skie only tries that one while it is set. Correct it, or clear it to let Skie find Podman by itself.",
            vec![Fix::Settings, Fix::Reconnect],
        );
    }
    if d.podman.is_none() {
        return problem(
            "Podman was not found",
            "If it is installed in an unusual place, enter its path in Settings.",
            vec![Fix::Setup, Fix::Settings],
        );
    }
    if let Some(Err(e)) = &d.version {
        return problem(
            "The podman program does not run",
            e.clone(),
            vec![Fix::Setup, Fix::Settings],
        );
    }
    match &d.machines {
        Some(Err(e)) => problem(
            "Podman cannot list its machines",
            e.clone(),
            vec![Fix::Reconnect],
        ),
        Some(Ok(machines)) => d.machine().map_or_else(
            || {
                problem(
                    "There is no Podman machine yet",
                    "On this system, containers run in a small virtual machine that Podman manages.",
                    vec![Fix::Setup],
                )
            },
            |m| advise_machine(m, machines),
        ),
        // Podman runs directly on this system.
        None if d
            .endpoints
            .iter()
            .any(|e| e.state == EndpointState::Denied) =>
        {
            problem(
                "Skie may not open Podman's socket",
                "It belongs to another user, probably root. Use your own user's Podman service instead.",
                vec![Fix::Setup, Fix::Reconnect],
            )
        }
        None => problem(
            "The Podman service is not answering",
            "Skie talks to Podman through a socket that a system service provides. Setup can turn it on.",
            vec![Fix::Setup, Fix::Reconnect],
        ),
    }
}

/// The same for an SSH engine, which the checks of this computer say nothing about.
fn advise_remote(connection: &Connection, name: &str) -> Advice {
    let fixes = vec![Fix::Connections, Fix::Reconnect];
    match connection {
        Connection::Running => Advice {
            fine: true,
            title: "Podman is working".to_owned(),
            text: format!(
                "Skie uses the SSH engine {name}. The checks below are about this computer."
            ),
            fixes: Vec::new(),
        },
        Connection::Ssh(why) => problem(
            format!("Skie is not connected to {name}"),
            why.to_string(),
            fixes,
        ),
        _ => problem(
            format!("Connecting to {name}"),
            "Logging in to the server can take a moment.",
            fixes,
        ),
    }
}

fn advise_machine(m: &Machine, machines: &[Machine]) -> Advice {
    let name = &m.name;
    if m.starting {
        return problem(
            format!("Machine {name} is starting"),
            "This can take a minute. If it does not get any further, restart it.",
            vec![Fix::Restart(name.clone())],
        );
    }
    if !m.running {
        let Some(other) = machines.iter().find(|other| other.running) else {
            return problem(
                format!("Machine {name} is stopped"),
                "Containers run inside it, so nothing works until it is started.",
                vec![Fix::Start(name.clone())],
            );
        };
        return problem(
            format!("The default machine, {name}, is stopped"),
            format!(
                "{} is running, but Skie uses the default one. Start {name}, or make {} the default.",
                other.name, other.name
            ),
            vec![Fix::Start(name.clone()), Fix::Machines],
        );
    }
    problem(
        format!("Machine {name} is running, but Podman in it does not answer"),
        "This can happen after the computer was asleep. Restarting the machine usually helps.",
        vec![Fix::Restart(name.clone()), Fix::Reconnect],
    )
}

fn endpoint_text(state: &EndpointState) -> String {
    match state {
        EndpointState::Answers(took) => format!("Answers ({} ms)", took.as_millis()),
        EndpointState::Missing => "Not there".to_owned(),
        EndpointState::NotListening => "There, but nothing listens on it".to_owned(),
        EndpointState::Denied => "No permission to open it".to_owned(),
        EndpointState::Silent => "Accepts connections, but does not reply".to_owned(),
        EndpointState::Failed(e) => e.clone(),
    }
}

fn machine_text(m: &Machine) -> String {
    let state = match (m.running, m.starting) {
        (_, true) => "starting",
        (true, false) => "running",
        (false, false) => "stopped",
    };
    format!(
        "{state}, {}, {}, {} memory, {} disk{}{}",
        m.vm_type,
        fmt::count(m.cpus as usize, "CPU"),
        fmt::bytes(m.memory),
        fmt::bytes(m.disk_size),
        if m.rootful { ", rootful" } else { "" },
        if m.default { ", default" } else { "" },
    )
}

fn change_text(change: &Change) -> (String, String) {
    let at = change
        .at
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let text = match &change.to {
        Connection::Unreachable(e) => format!("{}: {e}", change.to.summary()),
        other => other.summary(),
    };
    (fmt::ago(at), text)
}

/// Plain text for an issue. It leaves out what containers, images and the like are called, and the
/// home folder, which usually contains the user's name.
fn report(d: &Diagnosis, engine: &Engine, crashes: usize, home: Option<&Path>) -> String {
    let mut out = String::new();
    let mut line = |text: String| {
        let _ = writeln!(out, "{text}");
    };
    line(format!(
        "Skie {} on {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    line(format!("Connection: {}", engine.connection.summary()));
    let podman = match (&d.podman, &d.version) {
        (Some(path), Some(Ok(version))) => format!("{version} at {}", path.display()),
        (Some(path), Some(Err(e))) => format!("{}: {e}", path.display()),
        (Some(path), None) => path.display().to_string(),
        (None, _) => "not found".to_owned(),
    };
    line(format!("Podman program: {podman}"));
    let info = &engine.snapshot.info;
    if engine.is_running() {
        line(format!("Podman engine: {}", info.version.version));
    }
    match &d.machines {
        None => {}
        Some(Err(e)) => line(format!("Machines: {e}")),
        Some(Ok(machines)) if machines.is_empty() => line("Machines: none".to_owned()),
        Some(Ok(machines)) => {
            for m in machines {
                line(format!("Machine {}: {}", m.name, machine_text(m)));
            }
        }
    }
    for Endpoint { path, state } in &d.endpoints {
        line(format!(
            "Socket {}: {}",
            path.display(),
            endpoint_text(state)
        ));
    }
    line(format!("Crash reports from Skie: {crashes}"));
    line("\nConnection changes:".to_owned());
    for (ago, text) in engine.history.iter().map(change_text) {
        line(format!("  {ago}: {text}"));
    }
    for log in &d.logs {
        line(format!("\nEnd of {}:", log.path.display()));
        for text in &log.lines {
            line(format!("  {}", clean(text)));
        }
    }
    match home.map(Path::to_string_lossy) {
        Some(home) if home.len() > 1 => out.replace(home.as_ref(), "~"),
        _ => out,
    }
}

/// A console line without colours and other control characters.
fn clean(line: &str) -> String {
    strip_ansi(line)
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

impl Skie {
    /// Checks everything on the background executor and shows it when done.
    pub(crate) fn start_diagnosis(&mut self, cx: &mut Context<'_, Self>) {
        self.trouble.checking = true;
        let socket = settings::get(cx).socket_override();
        let basis = Basis::of(self.engine.read(cx));
        self.trouble.task = Some(cx.spawn(async move |this, cx| {
            let (diagnosis, crashes) = cx
                .background_executor()
                .spawn(async move {
                    (
                        diagnostics::diagnose(socket),
                        skie_release::crash::recent_reports(),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                let engine = this.engine.read(cx);
                let home = skie_podman::home_dir();
                let report = report(&diagnosis, engine, crashes.len(), home.as_deref());
                this.trouble.found = Some(Found {
                    diagnosis,
                    basis,
                    report,
                    crashes,
                });
                this.trouble.checking = false;
                this.trouble_engine_changed(cx);
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Checks again when the last check is out of date.
    pub(crate) fn trouble_engine_changed(&mut self, cx: &mut Context<'_, Self>) {
        if self.route != Route::Troubleshooting || self.trouble.checking {
            return;
        }
        let now = Basis::of(self.engine.read(cx));
        if self.trouble.found.as_ref().is_some_and(|f| f.basis != now) {
            self.start_diagnosis(cx);
        }
    }

    fn fix_trouble(&mut self, fix: Fix, window: &mut gpui::Window, cx: &mut Context<'_, Self>) {
        match fix {
            Fix::Setup => self.go(Route::Setup, window, cx),
            Fix::Settings => self.go(Route::Page(Page::Settings), window, cx),
            Fix::Machines => self.go(Route::Page(Page::Machines), window, cx),
            Fix::Connections => self.go(Route::Page(Page::Connections), window, cx),
            Fix::Start(name) => self
                .engine
                .update(cx, |e, cx| e.set_machine_running(name, true, cx)),
            Fix::Restart(_) => self.trouble.confirm_restart = true,
            Fix::Reconnect => {
                self.engine.update(cx, Engine::reconnect);
                self.start_diagnosis(cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn trouble_page(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let checking = self.trouble.checking;
        let recheck = button(
            "trouble-recheck",
            if checking {
                "Checking…"
            } else {
                "Check again"
            },
            Kind::Subtle,
            checking,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.engine.update(cx, Engine::refresh);
            this.start_diagnosis(cx);
        }));

        let mut body = div()
            .id("trouble-scroll")
            .flex()
            .flex_col()
            .gap_3()
            .size_full()
            .overflow_y_scroll();
        body = match &self.trouble.found {
            None => body.child(card().child(dim("Looking for the way to Podman…"))),
            Some(found) => body
                .child(self.advice_card(found, engine, cx))
                .children(self.notice_bar(cx))
                .child(steps_card(&found.diagnosis))
                .child(history_card(engine))
                .child(self.report_card(found, cx))
                .children(crash_card(&found.crashes, cx)),
        };
        page(
            "Troubleshooting",
            Some("What stands between Skie and Podman, and what to do about it.".to_owned()),
            recheck,
            body,
        )
    }

    fn advice_card(&self, found: &Found, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let custom = settings::get(cx).socket_override().is_some();
        let advice = engine.remote().map_or_else(
            || advise(&engine.connection, &found.diagnosis, custom),
            |remote| advise_remote(&engine.connection, &remote.name),
        );
        let (icon, color) = if advice.fine {
            (IconName::CircleCheck, theme::green())
        } else {
            (IconName::TriangleAlert, theme::amber())
        };
        let restarting = advice.fixes.iter().find_map(|fix| match fix {
            Fix::Restart(name) if self.trouble.confirm_restart => Some(name.clone()),
            _ => None,
        });
        let fixes = div().flex().flex_none().gap_2();
        let fixes = match &restarting {
            Some(name) => fixes.children(Self::restart_answers(name.clone(), cx)),
            None => fixes.children(advice.fixes.into_iter().enumerate().map(|(ix, fix)| {
                let kind = if ix == 0 && !advice.fine {
                    Kind::Primary
                } else {
                    Kind::Subtle
                };
                let busy = match &fix {
                    Fix::Start(name) | Fix::Restart(name) => {
                        engine.is_busy(&format!("machine:{name}"))
                    }
                    _ => false,
                };
                button(fix.id(), fix.label(), kind, busy).when(!busy, |b| {
                    b.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.fix_trouble(fix.clone(), window, cx);
                    }))
                })
            })),
        };
        let text = match restarting {
            Some(name) => format!(
                "Restarting {name} stops every container in it. Only those with a restart policy may come back by themselves."
            ),
            None => advice.text,
        };
        let selector = if advice.fine {
            "trouble-fine"
        } else {
            "trouble-problem"
        };
        card()
            .debug_selector(|| selector.to_owned())
            .flex_row()
            .items_start()
            .gap_3()
            .border_color(color)
            .child(
                div()
                    .flex_none()
                    .pt_0p5()
                    .child(Icon::new(icon).text_color(color)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(advice.title))
                    .child(dim(text)),
            )
            .child(fixes)
    }

    fn restart_answers(name: String, cx: &Context<'_, Self>) -> [Stateful<Div>; 2] {
        [
            button(
                "trouble-restart-confirm",
                "Restart now",
                Kind::Danger,
                false,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.trouble.confirm_restart = false;
                this.engine
                    .update(cx, |e, cx| e.restart_machine(name.clone(), cx));
                cx.notify();
            })),
            button("trouble-restart-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    this.trouble.confirm_restart = false;
                    cx.notify();
                },
            )),
        ]
    }

    fn report_card(&self, found: &Found, cx: &Context<'_, Self>) -> Div {
        let (copied, saved) = (found.report.clone(), found.report.clone());
        card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Report"),
                    )
                    .child(
                        button("trouble-copy", "Copy", Kind::Subtle, false).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.copy_text(copied.clone(), cx);
                            },
                        )),
                    )
                    .child(
                        button("trouble-save", "Save…", Kind::Subtle, false).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.save_text("skie-report.txt", saved.clone(), cx);
                            },
                        )),
                    )
                    .child(
                        button("trouble-issue", "Report an issue", Kind::Subtle, false).on_click(
                            |_: &ClickEvent, window, cx| {
                                window.dispatch_action(Box::new(menu::ReportIssue), cx);
                            },
                        ),
                    ),
            )
            .child(dim(
                "Skie sends this nowhere. It does not list your containers or images, but read it before you share it: it names your machines, and includes the end of the machine's own logs where there are any.",
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .h(rems(18.))
                    .child(code_block("trouble-report", &found.report, &self.trouble.scroll)),
            )
    }
}

fn dim(text: impl Into<String>) -> Div {
    div()
        .text_xs()
        .text_color(theme::text_dim())
        .child(text.into())
}

fn heading(title: &str) -> Div {
    div()
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.to_owned())
}

/// One step of the way to the engine: how it went, what it is, and what came of it.
fn step(good: Option<bool>, name: String, text: String) -> Div {
    let color: Rgba = match good {
        Some(true) => theme::green(),
        Some(false) => theme::red(),
        None => theme::gray(),
    };
    div()
        .flex()
        .items_start()
        .gap_3()
        .text_sm()
        .child(
            div()
                .flex_none()
                .pt_1p5()
                .child(ui::status_dot(color, false)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(name)
                .child(dim(text)),
        )
}

fn steps_card(d: &Diagnosis) -> Div {
    let program = match (&d.podman, &d.version) {
        (Some(path), Some(Ok(version))) => {
            (Some(true), format!("{version}, at {}", path.display()))
        }
        (Some(_), Some(Err(e))) => (Some(false), e.clone()),
        (Some(path), None) => (None, path.display().to_string()),
        // Not needed with a socket from the settings.
        (None, _) => (d.answers().then_some(true), "Not found".to_owned()),
    };
    let machines = match &d.machines {
        None => Vec::new(),
        Some(Err(e)) => vec![step(Some(false), "Machines".to_owned(), e.clone())],
        Some(Ok(machines)) => machines
            .iter()
            .map(|m| {
                step(
                    m.running.then_some(true),
                    format!("Machine {}", m.name),
                    machine_text(m),
                )
            })
            .collect(),
    };
    // With one that works, the others are merely unused. The ones where Linux has its service are
    // never there on systems with machines.
    let works = d.answers();
    let sockets = d.endpoints.iter().map(|e| {
        let unused = works || (e.state == EndpointState::Missing && d.machines.is_some());
        step(
            if e.answers() {
                Some(true)
            } else {
                (!unused).then_some(false)
            },
            format!("Socket {}", e.path.display()),
            endpoint_text(&e.state),
        )
    });
    card()
        .child(heading("The way to Podman"))
        .child(step(program.0, "The podman program".to_owned(), program.1))
        .children(machines)
        .children(sockets)
}

fn history_card(engine: &Engine) -> Div {
    card()
        .child(heading("Connection changes since Skie started"))
        .children(
            engine
                .history
                .iter()
                .rev()
                .take(8)
                .map(change_text)
                .map(|(ago, text)| {
                    div()
                        .flex()
                        .gap_3()
                        .text_sm()
                        .child(div().flex_none().w(rems(5.)).child(dim(ago)))
                        .child(div().flex_1().min_w_0().child(text))
                }),
        )
}

fn crash_card(crashes: &[PathBuf], cx: &Context<'_, Skie>) -> Option<Div> {
    let newest = crashes.first()?.clone();
    Some(
        card()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(heading("Skie has crashed before"))
                    .child(dim(format!(
                        "There {} {} from Skie on this computer. The newest one is worth attaching to an issue.",
                        if crashes.len() == 1 { "is" } else { "are" },
                        fmt::count(crashes.len(), "crash report")
                    ))),
            )
            .child(
                button("trouble-crashes", "Show file", Kind::Subtle, false).on_click(cx.listener(
                    move |_, _: &ClickEvent, _, cx| cx.reveal_path(&newest),
                )),
            ),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use skie_podman::diagnostics::LogTail;

    use super::*;

    fn machine(name: &str, default: bool, running: bool) -> Machine {
        Machine {
            name: name.into(),
            default,
            running,
            ..Machine::default()
        }
    }

    fn found(machines: Option<Vec<Machine>>, state: EndpointState) -> Diagnosis {
        Diagnosis {
            podman: Some("/bin/podman".into()),
            version: Some(Ok("5.0.0".into())),
            machines: machines.map(Ok),
            endpoints: vec![Endpoint {
                path: "/run/podman.sock".into(),
                state,
            }],
            logs: Vec::new(),
        }
    }

    fn fixes(d: &Diagnosis) -> Vec<Fix> {
        advise(&Connection::Unreachable("x".into()), d, false).fixes
    }

    #[test]
    fn a_working_engine_is_fine_and_can_still_be_restarted() {
        let answers = EndpointState::Answers(Duration::from_millis(2));
        let d = found(Some(vec![machine("m", true, true)]), answers.clone());
        let advice = advise(&Connection::Running, &d, false);
        assert!(advice.fine);
        assert_eq!(advice.fixes, [Fix::Restart("m".into())]);
        // The machine has nothing to do with a socket from the settings.
        assert_eq!(advise(&Connection::Running, &d, true).fixes, []);
        assert_eq!(
            advise(&Connection::Running, &found(None, answers), false).fixes,
            []
        );
    }

    #[test]
    fn the_first_thing_that_is_wrong_is_named() {
        let gone = EndpointState::NotListening;
        let running = found(Some(vec![machine("m", true, true)]), gone.clone());
        assert_eq!(fixes(&running), [Fix::Restart("m".into()), Fix::Reconnect]);
        let stopped = found(Some(vec![machine("m", true, false)]), gone.clone());
        assert_eq!(fixes(&stopped), [Fix::Start("m".into())]);
        let other = vec![machine("m", true, false), machine("n", false, true)];
        assert_eq!(
            fixes(&found(Some(other), gone.clone())),
            [Fix::Start("m".into()), Fix::Machines]
        );
        assert_eq!(fixes(&found(Some(vec![]), gone.clone())), [Fix::Setup]);

        let mut broken = found(None, gone);
        broken.machines = Some(Err("list failed".into()));
        let advice = advise(&Connection::Connecting, &broken, false);
        assert_eq!(advice.text, "list failed");
        broken.version = Some(Err("not executable".into()));
        let advice = advise(&Connection::Connecting, &broken, false);
        assert_eq!(advice.text, "not executable");
        broken.podman = None;
        assert_eq!(fixes(&broken), [Fix::Setup, Fix::Settings]);
        let custom = advise(&Connection::Connecting, &broken, true);
        assert_eq!(custom.fixes, [Fix::Settings, Fix::Reconnect]);
    }

    #[test]
    fn an_engine_that_fails_after_the_ping_is_not_fine() {
        let answers = EndpointState::Answers(Duration::ZERO);
        let d = found(Some(vec![machine("m", true, true)]), answers);
        let advice = advise(&Connection::Unreachable("HTTP 500".into()), &d, false);
        assert!(!advice.fine && advice.text.contains("HTTP 500"));
        assert_eq!(advice.fixes, [Fix::Reconnect, Fix::Restart("m".into())]);
    }

    #[test]
    fn linux_without_a_service() {
        assert_eq!(
            fixes(&found(None, EndpointState::Missing)),
            [Fix::Setup, Fix::Reconnect]
        );
        let denied = advise(
            &Connection::Connecting,
            &found(None, EndpointState::Denied),
            false,
        );
        assert!(denied.title.contains("may not open"));
    }

    #[gpui::test]
    fn the_report_hides_the_home_folder(cx: &mut gpui::TestAppContext) {
        let fake = crate::test_support::FakePodman::healthy();
        let engine = crate::test_support::connected_engine(cx, &fake);
        let mut d = found(
            Some(vec![machine("m", true, true)]),
            EndpointState::Answers(Duration::from_millis(2)),
        );
        d.podman = Some("/home/jo/bin/podman".into());
        d.logs = vec![LogTail {
            path: "/tmp/m.log".into(),
            lines: vec!["\x1b[32mOK\x1b[0m mounted /home/jo\r".into()],
        }];
        let text = cx.read_entity(&engine, |e, _| {
            report(&d, e, 2, Some(Path::new("/home/jo")))
        });
        for part in [
            "Podman program: 5.0.0 at ~/bin/podman",
            "Podman engine: 5.0.0",
            "Machine m: running",
            "Socket /run/podman.sock: Answers (2 ms)",
            "Crash reports from Skie: 2",
            "just now: Podman is running",
            "End of /tmp/m.log:\n  OK mounted ~\n",
        ] {
            assert!(text.contains(part), "{part:?} is missing from:\n{text}");
        }
        assert!(!text.contains("nginx") && !text.contains("/home/jo"));
    }
}
