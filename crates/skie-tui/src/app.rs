//! Application state and event handling: what the app knows and how it runs. Key presses are
//! handled in `keys`, reports from the threads in `messages`.

mod keys;
mod messages;
mod updates;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, OnceLock};

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste, Event};
use ratatui::crossterm::execute;
use skie_podman::DiskUsage;
use skie_podman::compose::ComposeProject;
use skie_podman::diagnostics::Diagnosis;
use skie_podman::docker_compat::Compat;
use skie_podman::stats::Totals;

use crate::connections::RemoteConnections;
use crate::console;
use crate::containers::ContainersView;
use crate::detail::Detail;
use crate::editor;
use crate::engine::{Command, Connection, Snapshot};
use crate::event::{AppEvent, ReaderPause};
use crate::extensions::Extensions;
use crate::form::Form;
use crate::forms::FormKind;
use crate::images::ImagesView;
use crate::info::{self, Lines, Overview, Scroll};
use crate::kube::KubeState;
use crate::kube_worker::KubeCommand;
use crate::list::{ListState, Mode};
use crate::local::{Console, EditFor};
use crate::machines::MachinesState;
use crate::ops::Op;
use crate::page::Page;
use crate::picker::Picker;
use crate::quadlet_worker::QuadletCommand;
use crate::quadlets::QuadletsState;
use crate::registries::Registries;
use crate::settings::Settings;
use crate::tasks::{TaskState, Tasks};
use crate::tools::Tools;
use crate::trouble::{self, Situation};
use crate::ui;
use crate::update::{Available, UpdateRequest};
use crate::watch::{Watch, now_unix};

/// Connection changes kept for the troubleshooting report.
const MAX_HISTORY: usize = 20;

/// A one-line message about something that just happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// What to show.
    pub text: String,
    /// Whether it reports a failure.
    pub is_error: bool,
}

impl From<Result<String, String>> for Notice {
    fn from(outcome: Result<String, String>) -> Self {
        let is_error = outcome.is_err();
        let (Ok(text) | Err(text)) = outcome;
        Self { text, is_error }
    }
}

/// Where the update check and self-update stand.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    /// Nothing known: no check has run, or the last one found nothing.
    #[default]
    Idle,
    /// Asking GitHub for the latest release.
    Checking,
    /// A newer release exists.
    Available(Available),
    /// Downloading, verifying and installing it.
    Installing(Available),
    /// This version was installed; it runs from the next start.
    Installed(String),
}

/// A form being filled in, and what it will create.
#[derive(Debug)]
struct ActiveForm {
    kind: FormKind,
    form: Form,
}

/// A question over everything else, answered with `y` or anything else for no.
#[derive(Debug)]
struct Question {
    text: String,
    /// What to do on `y`.
    then: Then,
    /// The form that asked; it comes back on no.
    form: Option<ActiveForm>,
}

/// What a confirmed [`Question`] does.
#[derive(Debug)]
enum Then {
    Run(Vec<Command>),
    Quit,
}

/// Something that needs the whole terminal, once the current event is handled.
#[derive(Debug)]
enum Pending {
    /// Edit a text, then use it.
    Edit {
        /// The file name the editor shows.
        name: String,
        text: String,
        purpose: EditFor,
    },
    /// Talk to something in a container.
    Terminal {
        what: Console,
        id: String,
        name: String,
    },
    /// Open a shell in a Kubernetes pod.
    PodShell { args: Vec<String>, name: String },
}

/// The settings, and where they are kept. Without a place they cannot be changed.
#[derive(Debug, Default)]
struct Preferences {
    settings: Settings,
    /// What is known about the computer's own proxy, once it answered.
    system_proxy: Arc<OnceLock<String>>,
    check_updates: bool,
    path: Option<PathBuf>,
    updates_path: Option<PathBuf>,
}

/// The whole state of the running application.
#[derive(Debug)]
pub struct App {
    page: Page,
    should_quit: bool,
    connection: Connection,
    /// Every change of `connection`, with the time.
    history: Vec<(i64, String)>,
    snapshot: Snapshot,
    /// The Compose projects among the snapshot's containers.
    projects: Vec<ComposeProject>,
    containers: ContainersView,
    images: ImagesView,
    pods: ListState,
    volumes: ListState,
    networks: ListState,
    compose: ListState,
    connections: RemoteConnections,
    secrets: ListState,
    tools: Tools,
    kube: KubeState,
    machines: MachinesState,
    quadlets: QuadletsState,
    registries: Registries,
    extensions: Extensions,
    tasks: Tasks,
    /// What all containers use together, while the dashboard shows.
    usage: Option<Totals>,
    disk: Option<Result<DiskUsage, String>>,
    docker: Option<(Compat, Option<PathBuf>)>,
    diagnosis: Option<Diagnosis>,
    preferences: Preferences,
    /// How far the page is scrolled, on pages that are text.
    scroll: Scroll,
    notice: Option<Notice>,
    /// The open detail view, which covers the page while it exists.
    detail: Option<Detail>,
    /// The open form, which covers everything else while it exists.
    form: Option<ActiveForm>,
    /// The open menu, palette or choice.
    picker: Option<Picker>,
    question: Option<Question>,
    /// Whether the key reference is showing, and how far it is scrolled.
    help: Option<Scroll>,
    /// What the engine keeps reporting on, as last asked.
    watching: Option<Watch>,
    /// Source of log stream numbers; each opened detail view gets a new one.
    next_session: u64,
    commands: Sender<Command>,
    /// What to do with the terminal once the current event is handled.
    pending: Option<Pending>,
    /// Stops the terminal reader while another program owns the terminal.
    reader: Option<ReaderPause>,
    /// Where the update check and self-update stand.
    update: UpdateStatus,
    /// The update thread, if this app may check for updates at all.
    updates: Option<Sender<UpdateRequest>>,
}

impl App {
    /// A fresh application on the first page, sending engine requests to `commands`.
    #[must_use]
    pub fn new(commands: Sender<Command>) -> Self {
        Self {
            page: Page::default(),
            should_quit: false,
            connection: Connection::default(),
            history: Vec::new(),
            snapshot: Snapshot::default(),
            projects: Vec::new(),
            containers: ContainersView::default(),
            images: ImagesView::default(),
            pods: ListState::default(),
            volumes: ListState::default(),
            networks: ListState::default(),
            compose: ListState::default(),
            connections: RemoteConnections::default(),
            secrets: ListState::default(),
            tools: Tools::default(),
            kube: KubeState::default(),
            machines: MachinesState::default(),
            quadlets: QuadletsState::default(),
            registries: Registries::default(),
            extensions: Extensions::default(),
            tasks: Tasks::default(),
            usage: None,
            disk: None,
            docker: None,
            diagnosis: None,
            preferences: Preferences::default(),
            scroll: Scroll::default(),
            notice: None,
            detail: None,
            form: None,
            picker: None,
            question: None,
            help: None,
            watching: None,
            next_session: 1,
            commands,
            pending: None,
            reader: None,
            update: UpdateStatus::Idle,
            updates: None,
        }
    }

    /// The same application, sending update checks and installs to `updates` (the thread from
    /// [`crate::update::spawn_worker`]). Without it, `U` only explains that updates are off.
    #[must_use]
    pub fn with_updates(mut self, updates: Sender<UpdateRequest>) -> Self {
        self.updates = Some(updates);
        self
    }

    /// The same application, able to hand the terminal to another program: `reader` is paused
    /// for the duration so that program gets every key.
    #[must_use]
    pub fn with_reader(mut self, reader: ReaderPause) -> Self {
        self.reader = Some(reader);
        self
    }

    /// The same application with these settings, kept at `path`; `updates_path` is where this
    /// app keeps whether it looks for updates. It starts on the page they name.
    #[must_use]
    pub fn with_settings(
        mut self,
        settings: Settings,
        path: Option<PathBuf>,
        check_updates: bool,
        updates_path: PathBuf,
    ) -> Self {
        let startup = settings.startup();
        self.preferences = Preferences {
            settings,
            system_proxy: Arc::default(),
            check_updates,
            path,
            updates_path: Some(updates_path),
        };
        self.look_up_proxy();
        if let Some(page) = startup {
            self.show_page(page);
            self.follow_screen();
        }
        self
    }

    /// Use these saved SSH engines and connect to the startup default, if one exists.
    #[must_use]
    pub fn with_connections(mut self, connections: RemoteConnections) -> Self {
        self.connections = connections;
        let initial = self.connections.initial_command();
        let _ = self.commands.send(initial);
        self
    }

    /// Where the update check and self-update stand.
    pub const fn update_status(&self) -> &UpdateStatus {
        &self.update
    }

    /// The key reference's scroll position, while it is showing.
    pub const fn help(&self) -> Option<&Scroll> {
        self.help.as_ref()
    }

    /// The open form, if any.
    pub fn form(&self) -> Option<&Form> {
        self.form.as_ref().map(|active| &active.form)
    }

    /// The open menu, palette or choice, if any.
    pub const fn picker(&self) -> Option<&Picker> {
        self.picker.as_ref()
    }

    /// The question waiting for `y`, if any.
    pub fn question(&self) -> Option<&str> {
        self.question.as_ref().map(|open| open.text.as_str())
    }

    /// The open detail view, if any.
    pub const fn detail(&self) -> Option<&Detail> {
        self.detail.as_ref()
    }

    /// The page currently shown.
    pub const fn page(&self) -> Page {
        self.page
    }

    /// Whether the main loop should stop.
    pub const fn should_quit(&self) -> bool {
        self.should_quit
    }

    /// Where the engine connection stands.
    pub const fn connection(&self) -> &Connection {
        &self.connection
    }

    /// The latest engine snapshot (empty while disconnected).
    pub const fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// The Compose projects among the containers.
    pub fn projects(&self) -> &[ComposeProject] {
        &self.projects
    }

    /// The Containers page state.
    pub const fn containers(&self) -> &ContainersView {
        &self.containers
    }

    /// The Images page state.
    pub const fn images(&self) -> &ImagesView {
        &self.images
    }

    /// The Pods page state.
    pub const fn pods(&self) -> &ListState {
        &self.pods
    }

    /// The Volumes page state.
    pub const fn volumes(&self) -> &ListState {
        &self.volumes
    }

    /// The Networks page state.
    pub const fn networks(&self) -> &ListState {
        &self.networks
    }

    /// The Compose page state.
    pub const fn compose(&self) -> &ListState {
        &self.compose
    }

    /// Saved SSH engines and the current selection.
    #[must_use]
    pub const fn connections(&self) -> &RemoteConnections {
        &self.connections
    }

    /// The Secrets page state.
    pub const fn secrets(&self) -> &ListState {
        &self.secrets
    }

    /// The Tools page state.
    pub const fn tools(&self) -> &Tools {
        &self.tools
    }

    /// The Extensions page state, and what extensions said.
    pub const fn extensions(&self) -> &Extensions {
        &self.extensions
    }

    /// The Registries page state.
    pub const fn registries(&self) -> &Registries {
        &self.registries
    }

    /// The operations of this session.
    pub const fn tasks(&self) -> &Tasks {
        &self.tasks
    }

    /// The Machines page state.
    pub const fn machines(&self) -> &MachinesState {
        &self.machines
    }

    /// The Quadlets page state.
    pub const fn quadlets(&self) -> &QuadletsState {
        &self.quadlets
    }

    /// The Kubernetes page state.
    pub const fn kube(&self) -> &KubeState {
        &self.kube
    }

    /// The latest notice, until the next key press.
    pub const fn notice(&self) -> Option<&Notice> {
        self.notice.as_ref()
    }

    /// What takes up space, once it has been added up.
    pub const fn disk(&self) -> Option<&Result<DiskUsage, String>> {
        self.disk.as_ref()
    }

    /// How far a text page is scrolled.
    pub const fn scroll(&self) -> &Scroll {
        &self.scroll
    }

    /// The operations going on, each with how far it is.
    #[must_use]
    pub fn progress(&self) -> Vec<String> {
        self.tasks
            .running()
            .map(|task| match &task.state {
                TaskState::Running(status) if !status.is_empty() => {
                    format!("{}: {status}", task.title)
                }
                _ => format!("{}…", task.title),
            })
            .collect()
    }

    /// What the list the current page shows asks of the keyboard; text pages have none.
    #[must_use]
    pub fn mode(&self) -> &Mode {
        self.mode_of(self.page)
    }

    fn mode_of(&self, page: Page) -> &Mode {
        let list = match page {
            Page::Containers => self.containers.list(),
            Page::Images => self.images.list(),
            Page::Pods => &self.pods,
            Page::Volumes => &self.volumes,
            Page::Networks => &self.networks,
            Page::Compose => &self.compose,
            Page::Connections => self.connections.list(),
            Page::Secrets => &self.secrets,
            Page::Tools => self.tools.list(),
            Page::Extensions => self.extensions.list(),
            Page::Kubernetes => self
                .kube
                .session()
                .map_or_else(|| self.kube.contexts(), |open| open.list()),
            Page::Machines => self.machines.list(),
            Page::Quadlets => self.quadlets.list(),
            Page::Registries => self.registries.list(),
            Page::Tasks => self.tasks.list(),
            Page::Dashboard | Page::Docker | Page::Troubleshooting | Page::Settings => {
                return &Mode::Browsing;
            }
        };
        list.mode()
    }

    fn situation<'a>(&'a self, home: Option<&'a Path>) -> Situation<'a> {
        Situation {
            connection: &self.connection,
            engine: &self.snapshot.info.version.version,
            history: &self.history,
            custom_socket: self.preferences.settings.socket().is_some(),
            home,
            now: now_unix(),
        }
    }

    /// The report for an issue, once everything has been tried.
    fn report(&self) -> Option<String> {
        let home = skie_podman::home_dir();
        self.diagnosis
            .as_ref()
            .map(|found| trouble::report(found, &self.situation(home.as_deref())))
    }

    /// The text of the current page, if it is a text page.
    #[must_use]
    pub fn lines(&self) -> Option<Lines> {
        Some(match self.page {
            Page::Dashboard => info::dashboard(&Overview {
                connection: &self.connection,
                snapshot: &self.snapshot,
                projects: &self.projects,
                usage: self.usage.as_ref(),
                disk: self.disk.as_ref(),
                running: &self.progress(),
                extensions: &self.extensions,
            }),
            Page::Docker => self.docker.as_ref().map_or_else(
                || {
                    let mut lines = Lines::default();
                    lines.push(info::Look::Dim, "Looking for Docker sockets…");
                    lines
                },
                |(compat, socket)| info::docker(compat, socket.as_deref()),
            ),
            Page::Troubleshooting => {
                let home = skie_podman::home_dir();
                trouble::page(self.diagnosis.as_ref(), &self.situation(home.as_deref()))
            }
            Page::Settings => info::settings(
                &self.preferences.settings,
                self.preferences.system_proxy.get().map(String::as_str),
                self.preferences.check_updates,
                self.preferences.path.as_deref(),
            ),
            page if page.needs_engine() && self.connection != Connection::Running => {
                info::offline(&self.connection)
            }
            _ => return None,
        })
    }

    /// Draw and handle events until the user quits.
    ///
    /// # Errors
    ///
    /// When drawing to the terminal fails.
    pub fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        events: &Receiver<AppEvent>,
    ) -> std::io::Result<()> {
        paste_as_one(true);
        while !self.should_quit {
            terminal.draw(|frame| ui::render(self, frame))?;
            // A resize needs no handling of its own: the next loop iteration redraws.
            let event = events.recv();
            match event {
                Ok(AppEvent::Terminal(Ok(Event::Key(key)))) => self.handle_key(key),
                Ok(AppEvent::Terminal(Ok(Event::Paste(text)))) => self.paste(&text),
                Ok(AppEvent::Terminal(Ok(_))) => {}
                Ok(AppEvent::Terminal(Err(error))) => return Err(error),
                Ok(AppEvent::Engine(msg)) => self.handle_msg(msg),
                Ok(AppEvent::Update(report)) => self.handle_update(report),
                // Every sender is gone: nothing can ever arrive again.
                Err(_) => break,
            }
            if let Some(pending) = self.pending.take() {
                self.hand_over(terminal, pending);
            }
        }
        paste_as_one(false);
        Ok(())
    }

    /// Give the terminal to another program until it ends, then carry on.
    fn hand_over(&mut self, terminal: &mut DefaultTerminal, pending: Pending) {
        if let Some(reader) = &self.reader {
            reader.pause();
        }
        paste_as_one(false);
        ratatui::restore();
        let lent = console::lend();
        let notice = match pending {
            Pending::Edit {
                name,
                text,
                purpose,
            } => self.edit(&name, &text, purpose),
            Pending::PodShell { args, name } => console::pod(&args, &name).err().map(Err),
            Pending::Terminal { what, id, name } => {
                console::run(self.snapshot.socket.as_deref(), what, &id, &name)
                    .err()
                    .map(Err)
            }
        };
        drop(lent);
        *terminal = ratatui::init();
        paste_as_one(true);
        if let Some(reader) = &self.reader {
            reader.resume();
        }
        if let Some(outcome) = notice {
            self.notice = Some(outcome.into());
        }
    }

    /// Open a text in the user's editor, then use the result.
    fn edit(&mut self, name: &str, text: &str, purpose: EditFor) -> Option<Result<String, String>> {
        let editor = editor::resolve(
            std::env::var_os("VISUAL").as_deref(),
            std::env::var_os("EDITOR").as_deref(),
        );
        match editor::edit(&editor, name, text) {
            Ok(Some(content)) => {
                self.use_edited(purpose, content);
                None
            }
            Ok(None) => Some(Ok(format!("No changes to {name}"))),
            Err(error) => Some(Err(error)),
        }
    }

    /// The editor was closed with a changed text.
    fn use_edited(&mut self, purpose: EditFor, content: String) {
        match purpose {
            EditFor::Quadlet { name } => {
                self.send(Command::Quadlet(QuadletCommand::Save { name, content }));
            }
            EditFor::PlayKube { start } => self.send(Command::Op(Op::PlayKube {
                yaml: content,
                start,
            })),
            EditFor::Object {
                refresh, object, ..
            } => {
                self.kube.forget_unsaved();
                self.send(Command::Kube(KubeCommand::Replace {
                    refresh,
                    object,
                    yaml: content,
                }));
            }
            EditFor::Apply { target, dry_run } => {
                self.submit(Command::Kube(KubeCommand::Apply {
                    target,
                    yaml: content,
                    dry_run,
                }));
            }
        }
    }
}

/// Have the terminal send pasted text in one piece, or stop that. Terminals that cannot do it
/// ignore this; pasting then arrives as key presses.
fn paste_as_one(on: bool) {
    let mut out = std::io::stdout();
    if on {
        drop(execute!(out, EnableBracketedPaste));
    } else {
        drop(execute!(out, DisableBracketedPaste));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use skie_extensions::HostEvent;
    use skie_podman::SshProblem;
    use skie_podman::models::Container;

    use super::{App, Pending};
    use crate::detail::Tab;
    use crate::engine::{
        Command, Connection, ContainerAction, Msg, RemoteAnswer, Resource, Snapshot,
    };
    use crate::ext_worker::ExtCommand;
    use crate::form::Form;
    use crate::load::{Load, Loaded};
    use crate::ops::{Op, Progress};
    use crate::page::Page;
    use crate::tasks::TaskEvent;
    use crate::watch::Watch;

    fn app() -> (App, Receiver<Command>) {
        let (commands, inbox) = mpsc::channel();
        (App::new(commands), inbox)
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn running_with(containers: Vec<Container>) -> Msg {
        Msg::State {
            connection: Connection::Running,
            snapshot: Some(Box::new(Snapshot {
                containers,
                ..Snapshot::default()
            })),
        }
    }

    fn web() -> Container {
        Container {
            id: "abc".to_owned(),
            names: vec!["web".to_owned()],
            state: "running".to_owned(),
            ..Container::default()
        }
    }

    #[test]
    fn starts_on_the_first_page_connecting() {
        let (app, _inbox) = app();
        assert_eq!(app.page(), Page::Containers, "first page");
        assert!(!app.should_quit(), "must not start quit");
        assert_eq!(
            *app.connection(),
            Connection::Connecting,
            "not connected yet"
        );
    }

    #[test]
    fn tab_and_arrows_cycle_pages() {
        let (mut app, _inbox) = app();
        app.handle_key(press(KeyCode::Tab));
        assert_eq!(app.page(), Page::Pods, "tab goes right");
        app.handle_key(press(KeyCode::Char('l')));
        assert_eq!(app.page(), Page::Images, "l goes right");
        app.handle_key(press(KeyCode::Left));
        assert_eq!(app.page(), Page::Pods, "left goes left");
        app.handle_key(press(KeyCode::BackTab));
        assert_eq!(app.page(), Page::Containers, "backtab goes left");
        app.handle_key(press(KeyCode::Char('h')));
        assert_eq!(app.page(), Page::Dashboard, "h goes left");
        app.handle_key(press(KeyCode::Char('h')));
        assert_eq!(app.page(), Page::Settings, "and wraps to the last page");
    }

    #[test]
    fn digits_jump_to_a_page() {
        let (mut app, _inbox) = app();
        app.handle_key(press(KeyCode::Char('4')));
        assert_eq!(app.page(), Page::Volumes, "4 is the fourth tab");
        app.handle_key(press(KeyCode::Char('9')));
        assert_eq!(app.page(), Page::Compose, "9");
        app.handle_key(press(KeyCode::Char('0')));
        assert_eq!(app.page(), Page::Dashboard, "0 comes first");
    }

    #[test]
    fn quit_keys_stop_the_loop() {
        for key in [
            press(KeyCode::Char('q')),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            let (mut app, _inbox) = app();
            app.handle_key(key);
            assert!(app.should_quit(), "{key:?} must quit");
        }
    }

    #[test]
    fn one_esc_too_many_only_says_how_to_quit() {
        let (mut app, _inbox) = app();
        app.handle_key(press(KeyCode::Esc));
        assert!(!app.should_quit());
        assert!(app.notice().is_some_and(|note| note.text.contains('q')));
    }

    #[test]
    fn ctrl_c_quits_even_while_typing_a_filter() {
        let (mut app, _inbox) = app();
        app.handle_key(press(KeyCode::Char('/')));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit(), "ctrl-c must always quit");
    }

    #[test]
    fn typing_a_filter_does_not_navigate_or_quit() {
        let (mut app, _inbox) = app();
        app.handle_key(press(KeyCode::Char('/')));
        for typed in ['q', 'l', '2'] {
            app.handle_key(press(KeyCode::Char(typed)));
        }
        assert!(!app.should_quit(), "q is text while filtering");
        assert_eq!(
            app.page(),
            Page::Containers,
            "l and 2 are text while filtering"
        );
        assert_eq!(
            app.containers().filter(),
            "ql2",
            "everything typed lands in the filter"
        );
    }

    #[test]
    fn key_releases_are_ignored() {
        let (mut app, _inbox) = app();
        let release = KeyEvent::new_with_kind_and_state(
            KeyCode::Tab,
            KeyModifiers::NONE,
            KeyEventKind::Release,
            KeyEventState::NONE,
        );
        app.handle_key(release);
        assert_eq!(app.page(), Page::Containers, "a release must not navigate");
    }

    #[test]
    fn engine_state_replaces_the_snapshot_and_disconnect_clears_it() {
        let (mut app, _inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        assert_eq!(*app.connection(), Connection::Running, "connected");
        assert_eq!(app.snapshot().containers.len(), 1, "one container");

        app.handle_msg(Msg::State {
            connection: Connection::Unreachable("gone".to_owned()),
            snapshot: None,
        });
        assert!(
            app.snapshot().containers.is_empty(),
            "stale rows must not linger"
        );
    }

    #[test]
    fn container_keys_send_commands_to_the_engine() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Char('x')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Container {
                action: ContainerAction::Stop,
                id: "abc".to_owned(),
                name: "web".to_owned(),
            }),
            "x stops the selected container"
        );
        app.handle_key(press(KeyCode::Char('R')));
        assert_eq!(inbox.try_recv(), Ok(Command::Refresh), "R refreshes");
    }

    #[test]
    fn results_become_notices_that_the_next_key_dismisses() {
        let (mut app, _inbox) = app();
        app.handle_msg(Msg::Done(Err("boom".to_owned())));
        let notice = app.notice().expect("a notice");
        assert!(notice.is_error, "failures are errors");
        assert_eq!(notice.text, "boom", "text kept");
        app.handle_key(press(KeyCode::Char('j')));
        assert!(app.notice().is_none(), "any key dismisses it");
    }

    #[test]
    fn enter_opens_the_detail_view_and_starts_logs_and_inspect() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Enter));
        let detail = app.detail().expect("detail open");
        assert_eq!(detail.name(), "web", "opened on the selected container");
        let session = detail.session();
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::FollowLogs {
                session,
                id: "abc".to_owned()
            }),
            "logs requested first"
        );
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Inspect {
                resource: Resource::Container,
                id: "abc".to_owned()
            }),
            "then inspect"
        );
    }

    #[test]
    fn keys_go_to_the_detail_view_while_it_is_open() {
        let (mut app, _inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Enter));
        for typed in ['l', '3', 'x', 'd'] {
            app.handle_key(press(KeyCode::Char(typed)));
        }
        assert_eq!(
            app.page(),
            Page::Containers,
            "page keys do nothing in the detail view"
        );
        assert!(
            !app.should_quit(),
            "q is the only way out, and it only closes"
        );
        assert!(app.detail().is_some(), "still open");
    }

    #[test]
    fn closing_the_detail_view_stops_the_log_stream() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Char('i')));
        app.handle_key(press(KeyCode::Esc));
        assert!(app.detail().is_none(), "closed");
        assert!(
            !app.should_quit(),
            "esc closes the view instead of quitting"
        );
        let sent: Vec<Command> = inbox.try_iter().collect();
        assert_eq!(
            sent.last(),
            Some(&Command::StopLogs),
            "the stream is closed: {sent:?}"
        );
    }

    #[test]
    fn ctrl_c_still_quits_from_the_detail_view() {
        let (mut app, _inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Enter));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit(), "ctrl-c always quits");
    }

    #[test]
    fn engine_output_reaches_only_the_matching_session() {
        let (mut app, _inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Enter));
        let session = app.detail().expect("open").session();

        app.handle_msg(Msg::LogChunk {
            session: session.saturating_add(1),
            text: "stale\n".to_owned(),
        });
        app.handle_msg(Msg::LogChunk {
            session,
            text: "fresh\n".to_owned(),
        });
        assert_eq!(
            app.detail().expect("open").visible_logs(10),
            ["fresh"],
            "output from another session is ignored"
        );

        app.handle_msg(Msg::Inspect {
            resource: Resource::Container,
            id: "other".to_owned(),
            result: Ok("{}".to_owned()),
        });
        app.handle_key(press(KeyCode::Char('i')));
        assert_eq!(
            *app.detail().expect("open").text(),
            crate::detail::Inspect::Loading,
            "inspect of another container is ignored"
        );
        app.handle_msg(Msg::Inspect {
            resource: Resource::Container,
            id: "abc".to_owned(),
            result: Ok("{}".to_owned()),
        });
        assert_eq!(
            *app.detail().expect("open").text(),
            crate::detail::Inspect::Ready(vec!["{}".to_owned()]),
            "inspect of this container is stored"
        );
    }

    #[test]
    fn reopening_uses_a_new_session_so_old_output_cannot_leak_in() {
        let (mut app, _inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Enter));
        let first = app.detail().expect("open").session();
        app.handle_key(press(KeyCode::Esc));
        app.handle_key(press(KeyCode::Enter));
        let second = app.detail().expect("open").session();
        assert_ne!(first, second, "each open gets its own session");
        app.handle_msg(Msg::LogChunk {
            session: first,
            text: "late\n".to_owned(),
        });
        assert!(
            app.detail().expect("open").visible_logs(10).is_empty(),
            "a late chunk from the closed stream is dropped"
        );
    }

    #[test]
    fn image_keys_send_pull_and_remove_commands() {
        let (mut app, inbox) = app();
        app.handle_msg(Msg::State {
            connection: Connection::Running,
            snapshot: Some(Box::new(Snapshot {
                images: vec![skie_podman::models::Image {
                    id: "sha256:abc".to_owned(),
                    repo_tags: vec!["alpine:3".to_owned()],
                    ..skie_podman::models::Image::default()
                }],
                ..Snapshot::default()
            })),
        });
        app.handle_key(press(KeyCode::Char('3')));
        assert_eq!(app.page(), Page::Images, "3 is the Images tab");

        app.handle_key(press(KeyCode::Char('d')));
        app.handle_key(press(KeyCode::Char('y')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::RemoveImage {
                id: "sha256:abc".to_owned(),
                name: "alpine:3".to_owned()
            }),
            "d then y removes"
        );

        app.handle_key(press(KeyCode::Char('p')));
        for typed in "redis".chars() {
            app.handle_key(press(KeyCode::Char(typed)));
        }
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Op(Op::Pull {
                reference: "redis".to_owned()
            })),
            "p, text, enter pulls"
        );
    }

    #[test]
    fn typing_a_pull_reference_does_not_switch_pages_or_quit() {
        let (mut app, _inbox) = app();
        app.handle_key(press(KeyCode::Char('3')));
        app.handle_key(press(KeyCode::Char('p')));
        for typed in "q1h".chars() {
            app.handle_key(press(KeyCode::Char(typed)));
        }
        assert_eq!(
            app.page(),
            Page::Images,
            "digits and h are text in a prompt"
        );
        assert!(!app.should_quit(), "q is text in a prompt");
    }

    fn app_with(snapshot: Snapshot) -> (App, Receiver<Command>) {
        let (mut app, inbox) = app();
        app.handle_msg(Msg::State {
            connection: Connection::Running,
            snapshot: Some(Box::new(snapshot)),
        });
        (app, inbox)
    }

    #[test]
    fn pod_keys_start_stop_and_remove_the_selected_pod() {
        let (mut app, inbox) = app_with(Snapshot {
            pods: vec![skie_podman::models::Pod {
                id: "pod1".to_owned(),
                name: "api".to_owned(),
                status: "Exited".to_owned(),
                ..skie_podman::models::Pod::default()
            }],
            ..Snapshot::default()
        });
        app.handle_key(press(KeyCode::Char('2')));
        assert_eq!(app.page(), Page::Pods, "2 is the Pods tab");
        app.handle_key(press(KeyCode::Char('s')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Pod {
                action: crate::engine::PodAction::Start,
                id: "pod1".to_owned(),
                name: "api".to_owned()
            }),
            "s starts an exited pod"
        );
        app.handle_key(press(KeyCode::Char('d')));
        app.handle_key(press(KeyCode::Char('y')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Pod {
                action: crate::engine::PodAction::Remove,
                id: "pod1".to_owned(),
                name: "api".to_owned()
            }),
            "d then y removes"
        );
    }

    #[test]
    fn volume_and_network_removal_go_by_name() {
        let (mut app, inbox) = app_with(Snapshot {
            volumes: vec![skie_podman::models::Volume {
                name: "pgdata".to_owned(),
                ..skie_podman::models::Volume::default()
            }],
            networks: vec![skie_podman::models::Network {
                name: "app-net".to_owned(),
                id: "generated-id".to_owned(),
                ..skie_podman::models::Network::default()
            }],
            ..Snapshot::default()
        });
        app.handle_key(press(KeyCode::Char('4')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Load(Load::Disk)),
            "the sizes are added up when the page is shown"
        );
        app.handle_key(press(KeyCode::Char('d')));
        app.handle_key(press(KeyCode::Char('y')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::RemoveVolume {
                name: "pgdata".to_owned()
            }),
            "volume"
        );
        app.handle_key(press(KeyCode::Char('5')));
        app.handle_key(press(KeyCode::Char('d')));
        app.handle_key(press(KeyCode::Char('y')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::RemoveNetwork {
                name: "app-net".to_owned()
            }),
            "network"
        );
    }

    #[test]
    fn each_page_keeps_its_own_filter_and_selection() {
        let (mut app, _inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('2')));
        app.handle_key(press(KeyCode::Char('/')));
        app.handle_key(press(KeyCode::Char('x')));
        assert_eq!(app.pods().filter(), "x", "typed into the pods filter");
        assert_eq!(app.volumes().filter(), "", "volumes are untouched");
        assert_eq!(app.containers().filter(), "", "containers are untouched");
    }

    #[test]
    fn n_opens_a_form_that_swallows_every_key_until_closed() {
        let (mut app, inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('2')));
        app.handle_key(press(KeyCode::Char('n')));
        assert_eq!(
            app.form().map(Form::title),
            Some("Create a pod"),
            "pod form open"
        );
        for typed in "q4h".chars() {
            app.handle_key(press(KeyCode::Char(typed)));
        }
        assert_eq!(app.page(), Page::Pods, "page keys are text in a form");
        assert!(!app.should_quit(), "q is text in a form");
        app.handle_key(press(KeyCode::Esc));
        assert!(app.form().is_none(), "esc closes it");
        assert!(!app.should_quit(), "and does not quit");
        assert!(inbox.try_recv().is_err(), "nothing was sent");
    }

    #[test]
    fn submitting_a_valid_form_sends_its_command_and_closes_it() {
        let (mut app, inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('4')));
        inbox.try_iter().for_each(drop);
        app.handle_key(press(KeyCode::Char('n')));
        for typed in "pgdata".chars() {
            app.handle_key(press(KeyCode::Char(typed)));
        }
        app.handle_key(press(KeyCode::Enter));
        assert!(app.form().is_none(), "closed after a successful submit");
        let Ok(Command::CreateVolume(spec)) = inbox.try_recv() else {
            panic!("expected a create-volume command");
        };
        assert_eq!(spec.name, "pgdata", "typed name");
    }

    #[test]
    fn submitting_an_invalid_form_stays_open_with_the_reason() {
        let (mut app, inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('5')));
        app.handle_key(press(KeyCode::Char('n')));
        app.handle_key(press(KeyCode::Enter));
        let form = app.form().expect("still open");
        assert_eq!(
            form.error(),
            Some("Name is required"),
            "the reason is shown"
        );
        assert!(inbox.try_recv().is_err(), "nothing was sent");
        for typed in "app".chars() {
            app.handle_key(press(KeyCode::Char(typed)));
        }
        app.handle_key(press(KeyCode::Enter));
        assert!(app.form().is_none(), "fixed and resubmitted");
        assert!(
            matches!(inbox.try_recv(), Ok(Command::CreateNetwork(_))),
            "network created"
        );
    }

    #[test]
    fn r_on_an_image_opens_the_run_form_prefilled() {
        let (mut app, _inbox) = app_with(Snapshot {
            images: vec![skie_podman::models::Image {
                id: "sha256:abc".to_owned(),
                repo_tags: vec!["docker.io/library/alpine:3.20".to_owned()],
                ..skie_podman::models::Image::default()
            }],
            ..Snapshot::default()
        });
        app.handle_key(press(KeyCode::Char('3')));
        app.handle_key(press(KeyCode::Char('r')));
        let form = app.form().expect("form open");
        assert_eq!(form.title(), "Run a container", "run form");
        assert_eq!(
            form.text("image"),
            "docker.io/library/alpine:3.20",
            "image prefilled"
        );
    }

    #[test]
    fn ctrl_c_quits_from_inside_a_form() {
        let (mut app, _inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('n')));
        assert!(app.form().is_some(), "form open on the containers page");
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit(), "ctrl-c always quits");
    }

    #[test]
    fn question_mark_opens_help_and_any_key_closes_it_without_acting() {
        let (mut app, inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('?')));
        assert!(app.help().is_some(), "opened");
        app.handle_key(press(KeyCode::Char('q')));
        assert!(app.help().is_none(), "closed by any key");
        assert!(!app.should_quit(), "the closing key is not also acted on");
        app.handle_key(press(KeyCode::Char('?')));
        app.handle_key(press(KeyCode::Char('2')));
        assert_eq!(
            app.page(),
            Page::Containers,
            "a digit closes help instead of switching page"
        );
        assert!(inbox.try_recv().is_err(), "nothing was sent");
    }

    #[test]
    fn question_mark_is_text_while_filtering_or_in_a_form() {
        let (mut app, _inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('/')));
        app.handle_key(press(KeyCode::Char('?')));
        assert!(app.help().is_none(), "not while filtering");
        assert_eq!(app.containers().filter(), "?", "typed into the filter");
        app.handle_key(press(KeyCode::Esc));

        app.handle_key(press(KeyCode::Char('n')));
        app.handle_key(press(KeyCode::Char('?')));
        assert!(app.help().is_none(), "not in a form");
        assert_eq!(
            app.form().map(|form| form.text("image")),
            Some("?"),
            "typed into the form"
        );
    }

    #[test]
    fn ctrl_c_quits_even_with_help_open() {
        let (mut app, _inbox) = app_with(Snapshot::default());
        app.handle_key(press(KeyCode::Char('?')));
        app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(app.should_quit(), "ctrl-c always quits");
    }

    #[test]
    fn showing_the_machines_page_lists_machines_and_its_answers_are_kept() {
        let (mut app, inbox) = app();
        app.handle_key(press(KeyCode::Char('7')));
        assert_eq!(app.page(), Page::Machines, "7 is the Machines tab");
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Machine(crate::engine::MachineCommand::List)),
            "listing is requested when the page is shown"
        );
        assert!(app.machines().machines().is_none(), "nothing yet");
        app.handle_msg(Msg::Machines(Ok(vec![skie_podman::machine::Machine {
            name: "dev".to_owned(),
            ..skie_podman::machine::Machine::default()
        }])));
        assert!(
            matches!(app.machines().machines(), Some(Ok(found)) if found.len() == 1),
            "kept"
        );
        app.handle_key(press(KeyCode::Char('s')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Machine(crate::engine::MachineCommand::Start {
                name: "dev".to_owned()
            })),
            "s starts the stopped machine"
        );
    }

    fn quadlet(name: &str, status: &str) -> skie_quadlet::Quadlet {
        skie_quadlet::Quadlet {
            name: name.to_owned(),
            unit_name: String::new(),
            path: String::new(),
            status: status.to_owned(),
            app: String::new(),
        }
    }

    #[test]
    fn the_quadlets_page_lists_when_shown_and_works_while_the_engine_is_down() {
        use crate::quadlet_worker::{QuadletCommand, QuadletList};

        let (mut app, inbox) = app();
        app.handle_msg(Msg::State {
            connection: Connection::MachineStopped("dev".to_owned()),
            snapshot: None,
        });
        app.handle_key(press(KeyCode::Char('8')));
        assert_eq!(app.page(), Page::Quadlets, "8 is the Quadlets tab");
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Quadlet(QuadletCommand::List)),
            "listing is requested when the page is shown"
        );
        app.handle_msg(Msg::Quadlets(Ok(QuadletList {
            quadlets: vec![quadlet("web.container", "inactive/dead")],
            place: "this computer".to_owned(),
        })));
        app.handle_key(press(KeyCode::Char('s')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Quadlet(QuadletCommand::Unit {
                action: skie_quadlet::manager::UnitAction::Start,
                name: "web.container".to_owned(),
                unit: "web.service".to_owned(),
            })),
            "s starts the unit with no engine connection"
        );
        app.handle_key(press(KeyCode::Char('n')));
        assert_eq!(
            app.form().map(Form::title),
            Some("Create a quadlet"),
            "n opens the create form"
        );
    }

    #[test]
    fn a_read_quadlet_waits_for_the_editor_and_a_failed_read_is_an_error_notice() {
        let (mut app, _inbox) = app();
        app.handle_msg(Msg::QuadletSource {
            name: "web.container".to_owned(),
            result: Ok("[Container]\n".to_owned()),
        });
        assert!(
            matches!(&app.pending, Some(Pending::Edit { name, .. }) if name == "web.container"),
            "the file is queued for the editor, which needs the terminal"
        );
        app.handle_msg(Msg::QuadletSource {
            name: "db.container".to_owned(),
            result: Err("No such file".to_owned()),
        });
        assert!(
            app.notice().is_some_and(|notice| notice.is_error
                && notice.text.contains("db.container")
                && notice.text.contains("No such file")),
            "{:?}",
            app.notice()
        );
    }

    #[test]
    fn the_definition_viewer_receives_the_text_for_its_own_key_only() {
        use crate::quadlet_worker::{QuadletCommand, QuadletList};

        let (mut app, inbox) = app();
        app.handle_key(press(KeyCode::Char('8')));
        drop(inbox.try_recv());
        app.handle_msg(Msg::Quadlets(Ok(QuadletList {
            quadlets: vec![quadlet("web.container", "")],
            place: "this computer".to_owned(),
        })));
        app.handle_key(press(KeyCode::Enter));
        let Ok(Command::Quadlet(QuadletCommand::Text { key, .. })) = inbox.try_recv() else {
            panic!("Enter asks for the definition");
        };
        assert!(app.detail().is_some(), "the viewer is open");
        app.handle_msg(Msg::Inspect {
            resource: Resource::Kube,
            id: "quadlet-Status:web.container".to_owned(),
            result: Ok("wrong view".to_owned()),
        });
        app.handle_msg(Msg::Inspect {
            resource: Resource::Kube,
            id: key,
            result: Ok("[Container]\nImage=nginx".to_owned()),
        });
        let lines = app.detail().map(|open| open.visible_text(10));
        assert_eq!(
            lines,
            Some(vec!["[Container]", "Image=nginx"]),
            "only the matching answer is shown"
        );
    }

    fn kubeconfig_loaded(app: &mut App) {
        app.handle_msg(Msg::KubeConfig {
            contexts: Vec::new(),
            current: None,
            warnings: Vec::new(),
            kubectl_installed: true,
        });
    }

    #[test]
    fn the_kubernetes_page_reads_the_cluster_state_once_and_e_enables_it() {
        use crate::cluster_worker::{ClusterCommand, ClusterReport};
        use skie_kube::cluster::State;

        let (mut app, inbox) = app();
        app.handle_key(press(KeyCode::Char('6')));
        let sent: Vec<Command> = inbox.try_iter().collect();
        assert!(
            sent.contains(&Command::Cluster(ClusterCommand::Refresh)),
            "the state is read: {sent:?}"
        );
        kubeconfig_loaded(&mut app);
        app.handle_msg(Msg::Cluster(ClusterReport::State(Ok(State::Missing))));
        app.handle_key(press(KeyCode::Char('e')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Cluster(ClusterCommand::Enable {
                restart_approved: false
            })),
            "e enables"
        );
        assert_eq!(
            app.kube().local().step(),
            Some("Starting Kubernetes…"),
            "and the card shows it is working"
        );
        // Leaving and coming back must not read the state again.
        app.handle_key(press(KeyCode::Char('1')));
        app.handle_key(press(KeyCode::Char('6')));
        assert!(
            inbox
                .try_iter()
                .all(|command| command != Command::Cluster(ClusterCommand::Refresh)),
            "already known"
        );
    }

    #[test]
    fn cluster_keys_do_not_fire_while_typing_a_filter() {
        use crate::cluster_worker::ClusterReport;
        use skie_kube::cluster::State;

        let (mut app, inbox) = app();
        app.handle_key(press(KeyCode::Char('6')));
        kubeconfig_loaded(&mut app);
        app.handle_msg(Msg::Cluster(ClusterReport::State(Ok(State::Missing))));
        inbox.try_iter().for_each(drop);
        app.handle_key(press(KeyCode::Char('/')));
        app.handle_key(press(KeyCode::Char('e')));
        assert!(inbox.try_recv().is_err(), "the e went into the filter");
    }

    #[test]
    fn finishing_an_enable_shows_news_and_reloads_the_contexts() {
        use crate::cluster_worker::{ClusterOutcome, ClusterReport};
        use crate::kube_worker::KubeCommand;

        let (mut app, inbox) = app();
        app.handle_msg(Msg::Cluster(ClusterReport::Finished(Ok(
            ClusterOutcome::Enabled,
        ))));
        assert!(app.notice().is_some_and(|notice| !notice.is_error));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Kube(KubeCommand::LoadConfig)),
            "the new skie context must appear in the list"
        );
        app.handle_msg(Msg::Cluster(ClusterReport::Finished(Err(
            "pull failed".to_owned()
        ))));
        assert!(
            app.notice()
                .is_some_and(|notice| notice.is_error && notice.text == "pull failed")
        );
    }

    #[test]
    fn loading_an_image_needs_a_running_cluster_and_marks_it_busy() {
        use crate::cluster_worker::{ClusterCommand, ClusterReport};
        use skie_kube::cluster::State;

        let (mut app, inbox) = app();
        app.handle_msg(Msg::State {
            connection: Connection::Running,
            snapshot: Some(Box::new(Snapshot {
                images: vec![skie_podman::models::Image {
                    id: "sha256:aaa".to_owned(),
                    repo_tags: vec!["localhost/web:latest".to_owned()],
                    ..skie_podman::models::Image::default()
                }],
                ..Snapshot::default()
            })),
        });
        app.handle_key(press(KeyCode::Char('3')));
        app.handle_key(press(KeyCode::Char('L')));
        assert!(inbox.try_recv().is_err(), "nothing is sent");
        assert!(
            app.notice()
                .is_some_and(|notice| notice.is_error && notice.text.contains("not running")),
            "{:?}",
            app.notice()
        );
        app.handle_msg(Msg::Cluster(ClusterReport::State(Ok(State::Running))));
        app.handle_key(press(KeyCode::Char('L')));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Cluster(ClusterCommand::LoadImage {
                reference: "localhost/web:latest".to_owned()
            })),
            "L loads the selected image by name"
        );
        assert!(app.kube().local().step().is_some(), "busy while it runs");
    }

    #[test]
    fn the_machines_page_works_while_the_engine_is_down() {
        let (mut app, _inbox) = app();
        app.handle_msg(Msg::State {
            connection: Connection::MachineStopped("dev".to_owned()),
            snapshot: None,
        });
        app.handle_key(press(KeyCode::Char('7')));
        app.handle_key(press(KeyCode::Char('n')));
        assert_eq!(
            app.form().map(Form::title),
            Some("Create a Podman machine"),
            "creating a machine needs no engine"
        );
    }

    #[test]
    fn a_stopped_engine_is_reported_instead_of_panicking() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        drop(inbox);
        app.handle_key(press(KeyCode::Char('x')));
        assert!(
            app.notice().is_some_and(|note| note.is_error),
            "the failure is surfaced"
        );
    }

    fn release(version: &str, refusal: Option<&str>) -> crate::update::Available {
        crate::update::Available {
            info: crate::update::UpdateInfo {
                version: version.to_owned(),
                url: format!("https://example.test/{version}"),
                assets: Vec::new(),
            },
            refusal: refusal.map(str::to_owned),
        }
    }

    fn updatable_app() -> (App, Receiver<crate::update::UpdateRequest>) {
        let (commands, _engine) = mpsc::channel();
        let (updates, requests) = mpsc::channel();
        (App::new(commands).with_updates(updates), requests)
    }

    fn shift(character: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(character), KeyModifiers::SHIFT)
    }

    #[test]
    fn u_checks_then_installs_after_a_second_press() {
        use crate::app::UpdateStatus;
        use crate::update::{UpdateReport, UpdateRequest};

        let (mut app, requests) = updatable_app();
        app.handle_key(shift('U'));
        assert_eq!(
            requests.try_recv(),
            Ok(UpdateRequest::Check { explicit: true })
        );
        assert_eq!(app.update_status(), &UpdateStatus::Checking);

        app.handle_update(UpdateReport::Checked {
            explicit: true,
            result: Ok(Some(release("0.2.0", None))),
        });
        assert!(
            app.notice()
                .is_some_and(|note| note.text.contains("press U")),
            "{:?}",
            app.notice()
        );
        assert!(requests.try_recv().is_err(), "nothing installs unasked");

        app.handle_key(shift('U'));
        let Ok(UpdateRequest::Install(info)) = requests.try_recv() else {
            panic!("the second U installs");
        };
        assert_eq!(info.version, "0.2.0");
        assert!(matches!(app.update_status(), UpdateStatus::Installing(_)));

        app.handle_update(UpdateReport::Installed(Ok("0.2.0".to_owned())));
        assert_eq!(
            app.update_status(),
            &UpdateStatus::Installed("0.2.0".to_owned())
        );
        assert!(app.notice().is_some_and(|note| !note.is_error));
    }

    #[test]
    fn a_failed_install_keeps_the_release_on_offer() {
        use crate::app::UpdateStatus;
        use crate::update::UpdateReport;

        let (mut app, _requests) = updatable_app();
        app.handle_update(UpdateReport::Checked {
            explicit: false,
            result: Ok(Some(release("0.2.0", None))),
        });
        assert_eq!(app.notice(), None, "the startup check stays quiet");
        app.handle_key(shift('U'));
        app.handle_update(UpdateReport::Installed(Err(
            "update rejected: bad signature".to_owned(),
        )));
        assert!(app.notice().is_some_and(|note| note.is_error));
        assert!(matches!(app.update_status(), UpdateStatus::Available(_)));
    }

    #[test]
    fn a_copy_that_cannot_replace_itself_says_why_and_installs_nothing() {
        use crate::update::UpdateReport;

        let (mut app, requests) = updatable_app();
        app.handle_update(UpdateReport::Checked {
            explicit: false,
            result: Ok(Some(release("0.2.0", Some("it was installed by dpkg")))),
        });
        app.handle_key(shift('U'));
        assert!(requests.try_recv().is_err(), "no install request");
        let notice = app.notice().unwrap();
        assert!(notice.is_error);
        assert!(notice.text.contains("dpkg"), "{}", notice.text);
        assert!(notice.text.contains("https://example.test/0.2.0"));
    }

    #[test]
    fn quiet_check_failures_are_not_shown_but_asked_ones_are() {
        use crate::app::UpdateStatus;
        use crate::update::UpdateReport;

        let (mut app, _requests) = updatable_app();
        app.check_for_updates_quietly();
        assert_eq!(app.update_status(), &UpdateStatus::Checking);
        app.handle_update(UpdateReport::Checked {
            explicit: false,
            result: Err("offline".to_owned()),
        });
        assert_eq!(app.notice(), None);
        assert_eq!(app.update_status(), &UpdateStatus::Idle);
        app.handle_update(UpdateReport::Checked {
            explicit: true,
            result: Err("offline".to_owned()),
        });
        assert!(app.notice().is_some_and(|note| note.is_error));
        app.handle_update(UpdateReport::Checked {
            explicit: true,
            result: Ok(None),
        });
        assert!(
            app.notice()
                .is_some_and(|note| note.text.contains("latest release"))
        );
    }

    #[test]
    fn without_an_update_thread_u_only_explains() {
        let (mut app, _inbox) = app();
        app.handle_key(shift('U'));
        assert!(app.notice().is_some_and(|note| note.is_error));
        app.check_for_updates_quietly();
        assert_eq!(app.update_status(), &crate::app::UpdateStatus::Idle);
    }

    fn type_in(app: &mut App, text: &str) {
        for typed in text.chars() {
            app.handle_key(press(KeyCode::Char(typed)));
        }
    }

    #[test]
    fn the_menu_lists_the_page_s_actions_and_presses_the_chosen_one() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        type_in(&mut app, "m");
        let menu = app.picker().expect("open");
        assert!(menu.visible().len() > 15, "every action is there");
        type_in(&mut app, "x");
        assert!(app.picker().is_none(), "closed");
        assert!(
            matches!(
                inbox.try_recv(),
                Ok(Command::Container {
                    action: ContainerAction::Stop,
                    ..
                })
            ),
            "its own key chooses"
        );
        type_in(&mut app, "mjj");
        app.handle_key(press(KeyCode::Enter));
        assert!(
            app.notice().is_some_and(|note| note.is_error),
            "the third is start, and it says why not: {:?}",
            app.notice()
        );
        type_in(&mut app, "mq");
        assert!(!app.should_quit(), "q only closes the menu");
    }

    #[test]
    fn extensions_add_to_menus_the_palette_the_dashboard_and_registries() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_msg(Msg::Extensions(vec![crate::extensions::sample()]));
        let greet = |command: Command| match command {
            Command::Extension(ExtCommand::Run { command, args, .. }) => Some((command, args)),
            _ => None,
        };

        // The container's menu, on the page and in its own view, passes the container on.
        for open in ["", "v"] {
            type_in(&mut app, open);
            type_in(&mut app, "m");
            app.handle_key(press(KeyCode::Up));
            app.handle_key(press(KeyCode::Enter));
            let ran = inbox.try_iter().find_map(greet);
            let (command, args) = ran.expect("the last entry is the extension's");
            assert_eq!(command, "demo.greet");
            assert_eq!(
                args.first().and_then(|about| about.get("Id")),
                Some(&serde_json::json!("abc"))
            );
        }

        app.handle_key(press(KeyCode::Esc));
        type_in(&mut app, ":demo: gr");
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(
            inbox.try_iter().find_map(greet),
            Some(("demo.greet".to_owned(), Vec::new()))
        );

        type_in(&mut app, ":dash");
        app.handle_key(press(KeyCode::Enter));
        let lines = app.lines().expect("text").wrapped(200);
        assert!(
            lines
                .iter()
                .any(|line| line.text.starts_with("Demo Engine: stopped"))
        );
        type_in(&mut app, "x");
        assert_eq!(app.picker().map(|picker| picker.visible().len()), Some(4));
        app.handle_key(press(KeyCode::Esc));

        type_in(&mut app, ":regis");
        app.handle_key(press(KeyCode::Enter));
        type_in(&mut app, "s");
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(
            app.form().map(|form| form.text("registry").to_owned()),
            Some("registry.acme.example".to_owned())
        );
    }

    #[test]
    fn an_extension_s_words_are_not_lost_when_its_command_ends() {
        let (mut app, _inbox) = app();
        app.handle_msg(Msg::Extensions(vec![crate::extensions::sample()]));
        type_in(&mut app, ":extension");
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(app.page(), Page::Extensions);
        app.handle_key(press(KeyCode::Enter));
        assert!(app.detail().is_some());

        app.handle_msg(Msg::ExtensionEvent(HostEvent::Message {
            extension: "acme.demo".to_owned(),
            level: skie_extensions::Level::Info,
            text: "It is done".to_owned(),
        }));
        app.handle_msg(Msg::Task {
            number: 1,
            event: TaskEvent::Started {
                title: "Running Demo: Greet".to_owned(),
                target: None,
                brief: true,
            },
        });
        app.handle_msg(Msg::Task {
            number: 1,
            event: TaskEvent::Finished(Ok(String::new())),
        });
        assert_eq!(
            app.notice().map(|note| note.text.as_str()),
            Some("acme.demo: It is done")
        );
        assert!(
            app.detail()
                .is_some_and(|view| view.whole_text().contains("It is done")),
            "the open details follow"
        );

        app.handle_msg(Msg::ExtensionEvent(HostEvent::OpenExternal {
            uri: "file:///etc/passwd".to_owned(),
        }));
        assert!(
            app.notice().is_some_and(|note| note.is_error),
            "only web addresses are opened"
        );
    }

    #[test]
    fn the_menu_of_a_detail_view_reaches_the_page_s_actions() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        type_in(&mut app, "v");
        inbox.try_iter().for_each(drop);
        type_in(&mut app, "mx");
        assert!(matches!(inbox.try_recv(), Ok(Command::Container { .. })));
        assert!(app.detail().is_some(), "the view stays open");

        type_in(&mut app, "md");
        assert!(app.detail().is_none(), "the page asks, so it is shown");
        inbox.try_iter().for_each(drop);
        type_in(&mut app, "y");
        assert!(matches!(
            inbox.try_recv(),
            Ok(Command::Container {
                action: ContainerAction::Remove,
                ..
            })
        ));

        type_in(&mut app, "v");
        app.handle_msg(running_with(vec![Container {
            id: "other".to_owned(),
            ..web()
        }]));
        inbox.try_iter().for_each(drop);
        type_in(&mut app, "mx");
        assert!(inbox.try_recv().is_err(), "not the wrong container");
        assert!(app.notice().is_some_and(|note| note.is_error));
    }

    #[test]
    fn the_palette_goes_to_pages_and_things_by_name() {
        let (mut app, _inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        type_in(&mut app, ":regis");
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(app.page(), Page::Registries);
        app.handle_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        app.paste("web");
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(app.detail().map(crate::detail::Detail::name), Some("web"));
        app.handle_key(press(KeyCode::Esc));
        assert_eq!(app.page(), Page::Registries, "back where it was opened");
    }

    #[test]
    fn a_page_s_question_is_not_taken_for_the_palette_or_the_menu() {
        let (mut app, _inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        type_in(&mut app, "dm");
        assert!(app.picker().is_none(), "any key but y cancels");
        type_in(&mut app, "/m:");
        assert_eq!(app.containers().filter(), "m:");
    }

    #[test]
    fn a_confirmed_question_acts_and_any_other_key_does_not() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        type_in(&mut app, "K");
        assert!(app.question().is_some_and(|text| text.contains("Kill web")));
        type_in(&mut app, "n");
        assert!(app.question().is_none() && inbox.try_recv().is_err());
        type_in(&mut app, "Ky");
        assert!(matches!(inbox.try_recv(), Ok(Command::Op(_))));
    }

    #[test]
    fn a_refused_overwrite_goes_back_to_the_form() {
        let folder = tempfile::tempdir().expect("a folder");
        let existing = folder.path().join("web.tar");
        std::fs::write(&existing, "old").expect("write");
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        type_in(&mut app, "E");
        app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        app.paste(&existing.display().to_string());
        app.handle_key(press(KeyCode::Enter));
        assert!(app.question().is_some_and(|text| text.contains("exists")));
        type_in(&mut app, "n");
        assert!(app.form().is_some(), "with everything typed");
        app.handle_key(press(KeyCode::Enter));
        type_in(&mut app, "y");
        assert!(matches!(inbox.try_recv(), Ok(Command::Op(_))));
    }

    #[test]
    fn a_task_is_followed_from_start_to_end() {
        let (mut app, _inbox) = app();
        let news = |event| Msg::Task { number: 1, event };
        app.handle_msg(news(TaskEvent::Started {
            title: "Pulling alpine".to_owned(),
            target: None,
            brief: false,
        }));
        app.handle_msg(news(TaskEvent::Progress(Progress::Status(
            "50%".to_owned(),
        ))));
        assert_eq!(app.progress(), ["Pulling alpine: 50%"]);
        type_in(&mut app, "q");
        assert!(!app.should_quit(), "it asks: the pull would end");
        assert!(app.question().is_some_and(|text| text.contains("1 task")));
        type_in(&mut app, "n:tasks");
        app.handle_key(press(KeyCode::Enter));
        app.handle_key(press(KeyCode::Enter));
        app.handle_msg(news(TaskEvent::Progress(Progress::Output(
            "layer done\n".to_owned(),
        ))));
        assert_eq!(
            app.detail().map(|open| open.visible_logs(5)),
            Some(vec!["layer done"]),
            "its output is live"
        );
        app.handle_msg(news(TaskEvent::Finished(Ok("Pulled alpine".to_owned()))));
        assert!(
            app.notice()
                .is_some_and(|note| note.text == "Pulled alpine")
        );
        app.handle_key(press(KeyCode::Esc));
        type_in(&mut app, "q");
        assert!(app.should_quit(), "nothing is left to ask about");
    }

    #[test]
    fn a_failure_is_not_hidden_by_the_successes_around_it() {
        let (mut app, _inbox) = app();
        for (number, outcome) in [(1, Err("no".to_owned())), (2, Ok("Stopped web".to_owned()))] {
            for event in [
                TaskEvent::Started {
                    title: "Stopping".to_owned(),
                    target: None,
                    brief: true,
                },
                TaskEvent::Finished(outcome),
            ] {
                app.handle_msg(Msg::Task { number, event });
            }
        }
        assert!(app.notice().is_some_and(|note| note.text == "no"));
    }

    #[test]
    fn a_machine_that_is_starting_is_not_told_to_stop() {
        use crate::engine::MachineCommand;

        let (mut app, inbox) = app();
        app.handle_key(press(KeyCode::Char('7')));
        app.handle_msg(Msg::Machines(Ok(vec![skie_podman::machine::Machine {
            name: "dev".to_owned(),
            running: true,
            ..skie_podman::machine::Machine::default()
        }])));
        inbox.try_iter().for_each(drop);
        let op = Op::Machine(MachineCommand::Start {
            name: "dev".to_owned(),
        });
        app.handle_msg(Msg::Task {
            number: 1,
            event: TaskEvent::Started {
                title: op.title(),
                target: op.target(),
                brief: false,
            },
        });
        type_in(&mut app, "x");
        assert!(inbox.try_recv().is_err(), "not both at once");
        assert!(
            app.notice()
                .is_some_and(|note| note.is_error && note.text.contains("Starting machine dev")),
            "{:?}",
            app.notice()
        );
        app.handle_msg(Msg::Task {
            number: 1,
            event: TaskEvent::Finished(Ok("Started".to_owned())),
        });
        type_in(&mut app, "x");
        assert!(matches!(inbox.try_recv(), Ok(Command::Machine(_))));
    }

    #[test]
    fn only_what_is_on_the_screen_is_watched() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        type_in(&mut app, "v");
        let watches = |inbox: &Receiver<Command>| -> Vec<Option<Watch>> {
            inbox
                .try_iter()
                .filter_map(|command| match command {
                    Command::Watch(watch) => Some(watch),
                    _ => None,
                })
                .collect()
        };
        assert!(
            matches!(
                watches(&inbox).as_slice(),
                [Some(Watch::Tab {
                    tab: Tab::Summary,
                    ..
                })]
            ),
            "the summary"
        );
        type_in(&mut app, "l");
        assert_eq!(watches(&inbox), [None], "logs have a stream of their own");
        type_in(&mut app, "q0");
        assert_eq!(watches(&inbox), [Some(Watch::Usage)], "the dashboard");
        app.handle_msg(running_with(vec![web()]));
        assert!(watches(&inbox).is_empty(), "a refresh changes nothing");
        app.handle_msg(Msg::State {
            connection: Connection::Connecting,
            snapshot: None,
        });
        app.handle_msg(running_with(vec![web()]));
        assert_eq!(watches(&inbox), [Some(Watch::Usage)], "after a reconnect");
    }

    #[test]
    fn a_stopped_machine_starts_with_s_from_any_engine_page() {
        let (mut app, inbox) = app();
        app.handle_msg(Msg::State {
            connection: Connection::MachineStopped("dev".to_owned()),
            snapshot: None,
        });
        type_in(&mut app, "s");
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Machine(crate::engine::MachineCommand::Start {
                name: "dev".to_owned()
            }))
        );
    }

    #[test]
    fn found_images_are_offered_unless_the_user_moved_on() {
        let found = || {
            Msg::Loaded(Loaded::Search {
                query: "web".to_owned(),
                result: Ok(vec![skie_podman::registry::SearchResult {
                    name: "docker.io/library/nginx".to_owned(),
                    ..skie_podman::registry::SearchResult::default()
                }]),
            })
        };
        let (mut app, inbox) = app();
        app.handle_msg(running_with(Vec::new()));
        type_in(&mut app, "n");
        app.handle_msg(found());
        assert!(app.picker().is_none(), "a form is being filled in");
        app.handle_key(press(KeyCode::Esc));
        app.handle_msg(found());
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Load(Load::Tags {
                reference: "docker.io/library/nginx".to_owned()
            }))
        );
        assert!(app.notice().is_some(), "the registry takes a moment");
        app.handle_msg(Msg::Loaded(Loaded::Tags {
            repository: "docker.io/library/nginx".to_owned(),
            result: Ok(vec!["latest".to_owned(), "1.27".to_owned()]),
        }));
        assert!(app.notice().is_none());
        type_in(&mut app, "1.2");
        app.handle_key(press(KeyCode::Enter));
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Op(Op::Pull {
                reference: "docker.io/library/nginx:1.27".to_owned()
            }))
        );
        app.handle_msg(Msg::Loaded(Loaded::Tags {
            repository: "docker.io/me/x".to_owned(),
            result: Err("denied".to_owned()),
        }));
        assert!(
            app.notice()
                .is_some_and(|notice| notice.is_error && notice.text.contains("denied"))
        );
    }

    #[test]
    fn limits_are_read_before_they_are_asked_for() {
        let (mut app, inbox) = app();
        app.handle_msg(running_with(vec![web()]));
        app.handle_key(press(KeyCode::Char('1')));
        app.handle_key(press(KeyCode::Char('L')));
        let (id, name) = ("abc".to_owned(), "web".to_owned());
        assert_eq!(
            inbox.try_recv(),
            Ok(Command::Load(Load::Limits {
                id: id.clone(),
                name: name.clone()
            }))
        );
        let loaded = |result| {
            let (id, name) = (id.clone(), name.clone());
            Msg::Loaded(Loaded::Limits { id, name, result })
        };
        app.handle_msg(loaded(Err("gone".to_owned())));
        assert!(app.form().is_none());
        assert!(app.notice().is_some_and(|notice| notice.is_error));
        app.handle_msg(loaded(Ok(skie_podman::Limits::default())));
        assert!(app.form().is_some());
    }

    #[test]
    fn a_refused_kubernetes_edit_shows_why_and_keeps_the_text() {
        use crate::kube_worker::{KubeObject, KubeQuery};

        let (mut app, _inbox) = app();
        let object = KubeObject {
            kind: skie_kube::ResourceKind::Pod,
            namespace: Some("apps".to_owned()),
            name: "web".to_owned(),
        };
        let refresh = KubeQuery {
            context: "dev".to_owned(),
            namespace: None,
            kind: skie_kube::ResourceKind::Pod,
        };
        app.handle_msg(Msg::KubeSource {
            refresh: refresh.clone(),
            object: object.clone(),
            result: Ok("kind: Pod\n".to_owned()),
        });
        let Some(Pending::Edit {
            name,
            text,
            purpose,
        }) = app.pending.take()
        else {
            panic!("expected the editor");
        };
        assert_eq!((name.as_str(), text.as_str()), ("web.yaml", "kind: Pod\n"));
        app.use_edited(purpose, "kind: Pod # mine\n".to_owned());
        app.handle_msg(Msg::KubeRefused {
            refresh,
            object,
            yaml: "kind: Pod # mine\n".to_owned(),
            error: "spec: Forbidden".to_owned(),
        });
        let shown = app.detail().expect("a viewer").text();
        assert_eq!(
            shown,
            &crate::detail::Inspect::Failed("spec: Forbidden".to_owned())
        );
        assert!(app.notice().is_some_and(|notice| notice.is_error));
    }

    #[test]
    fn settings_are_saved_where_they_came_from_and_used_at_once() {
        use crate::settings::Settings;

        let folder = tempfile::tempdir().expect("a folder");
        let path = folder.path().join("settings.json");
        let updates = folder.path().join("tui.json");
        let settings = Settings {
            startup_page: "settings".to_owned(),
            ..Settings::default()
        };
        let (app, inbox) = app();
        let mut app = app.with_settings(settings, Some(path.clone()), false, updates.clone());
        assert_eq!(app.page(), Page::Settings, "the page they name");
        app.handle_key(press(KeyCode::Enter));
        app.handle_key(press(KeyCode::Tab));
        app.paste("/tmp/other.sock");
        app.handle_key(press(KeyCode::Tab));
        app.handle_key(press(KeyCode::Right));
        app.handle_key(press(KeyCode::Enter));
        assert!(app.form().is_none(), "{:?}", app.form().map(Form::error));
        let saved = Settings::load(&path);
        assert_eq!(saved.socket_path, "/tmp/other.sock");
        assert_eq!(saved.proxy_mode, "manual", "the choice after System");
        assert!(updates.exists());
        assert_eq!(
            inbox.try_iter().last(),
            Some(Command::UseSocket(Some("/tmp/other.sock".into())))
        );
    }

    fn ssh_state(problem: SshProblem, attempt: u64) -> Msg {
        Msg::State {
            connection: Connection::Ssh {
                name: "box".to_owned(),
                problem,
                attempt,
            },
            snapshot: None,
        }
    }

    #[test]
    fn an_ssh_engine_asks_for_its_password_and_again_when_it_is_wrong() {
        let (commands, inbox) = mpsc::channel();
        let mut app = App::new(commands);
        inbox.try_iter().for_each(drop);
        app.handle_msg(ssh_state(SshProblem::PasswordNeeded, 1));
        type_in(&mut app, "hunter 2");
        app.handle_key(press(KeyCode::Enter));
        let sent = inbox.try_iter().collect::<Vec<_>>();
        assert!(
            sent.iter().any(|command| matches!(
                command,
                Command::AnswerRemote(RemoteAnswer::Secret { secret, remember: false })
                    if secret.0 == "hunter 2"
            )),
            "{sent:?}"
        );
        assert!(
            !format!("{sent:?}").contains("hunter"),
            "it is never printed"
        );
        assert!(app.form().is_none());

        app.handle_msg(ssh_state(SshProblem::PasswordRejected, 2));
        let form = app.form().expect("asks again");
        assert!(form.error().is_some_and(|error| error.contains("password")));
        app.handle_key(press(KeyCode::Esc));
        app.handle_msg(ssh_state(SshProblem::PasswordRejected, 2));
        assert!(app.form().is_none(), "the same news does not ask again");
        app.handle_msg(ssh_state(SshProblem::PasswordRejected, 3));
        assert!(app.form().is_some(), "another try does");
    }

    #[test]
    fn a_new_ssh_server_is_not_trusted_by_just_pressing_enter() {
        let unknown = SshProblem::UnknownHost {
            host: "box.test".to_owned(),
            fingerprint: "SHA256:abc".to_owned(),
        };
        let (commands, inbox) = mpsc::channel();
        let mut app = App::new(commands);
        app.handle_msg(ssh_state(unknown.clone(), 1));
        inbox.try_iter().for_each(drop);
        app.handle_key(press(KeyCode::Enter));
        assert!(
            !inbox
                .try_iter()
                .any(|command| matches!(command, Command::AnswerRemote(_)))
        );

        app.handle_msg(ssh_state(unknown, 2));
        app.handle_key(press(KeyCode::Down));
        app.handle_key(press(KeyCode::Enter));
        assert!(inbox.try_iter().any(|command| matches!(
            command,
            Command::AnswerRemote(RemoteAnswer::Trust { fingerprint }) if fingerprint == "SHA256:abc"
        )));
    }
}
