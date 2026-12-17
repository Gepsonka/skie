//! Application state and event handling.

use std::sync::mpsc::{Receiver, Sender};

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::cluster_worker::ClusterCommand;
use crate::containers::{ContainersView, KeyResult};
use crate::detail::{Detail, DetailKey, Tab};
use crate::editor;
use crate::engine::{Command, Connection, Msg, Resource, Snapshot};
use crate::event::{AppEvent, ReaderPause};
use crate::form::{Form, FormKey};
use crate::forms::{self, FormKind};
use crate::images::ImagesView;
use crate::kube::KubeState;
use crate::list::{ListState, Mode, PageKey};
use crate::machines::MachinesState;
use crate::page::Page;
use crate::quadlet_worker::QuadletCommand;
use crate::quadlets::QuadletsState;
use crate::ui;
use crate::update::{Available, UpdateReport, UpdateRequest};
use crate::{networks, pods, volumes};

/// A one-line message about something that just happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// What to show.
    pub text: String,
    /// Whether it reports a failure.
    pub is_error: bool,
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

/// A quadlet file waiting to be opened in the user's editor.
#[derive(Debug)]
struct PendingEdit {
    name: String,
    text: String,
}

/// The whole state of the running application.
#[derive(Debug)]
pub struct App {
    page: Page,
    should_quit: bool,
    connection: Connection,
    snapshot: Snapshot,
    containers: ContainersView,
    images: ImagesView,
    pods: ListState,
    volumes: ListState,
    networks: ListState,
    kube: KubeState,
    machines: MachinesState,
    quadlets: QuadletsState,
    notice: Option<Notice>,
    /// The open container detail view, which covers the page while it exists.
    detail: Option<Detail>,
    /// The open form, which covers everything else while it exists.
    form: Option<ActiveForm>,
    /// Whether the key reference is showing.
    help_open: bool,
    /// Source of log stream numbers; each opened detail view gets a new one.
    next_session: u64,
    commands: Sender<Command>,
    /// A quadlet to edit once the current event is handled; needs the terminal.
    pending_edit: Option<PendingEdit>,
    /// Stops the terminal reader while an editor owns the terminal.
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
            snapshot: Snapshot::default(),
            containers: ContainersView::default(),
            images: ImagesView::default(),
            pods: ListState::default(),
            volumes: ListState::default(),
            networks: ListState::default(),
            kube: KubeState::default(),
            machines: MachinesState::default(),
            quadlets: QuadletsState::default(),
            notice: None,
            detail: None,
            form: None,
            help_open: false,
            next_session: 1,
            commands,
            pending_edit: None,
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

    /// Ask for the quiet startup check (the user opted in to it).
    pub fn check_for_updates_quietly(&mut self) {
        if self.request_update(UpdateRequest::Check { explicit: false }) {
            self.update = UpdateStatus::Checking;
        }
    }

    /// Where the update check and self-update stand.
    pub const fn update_status(&self) -> &UpdateStatus {
        &self.update
    }

    /// The same application, able to hand the terminal to an editor: `reader` is paused for
    /// the duration so the editor gets every key.
    #[must_use]
    pub fn with_reader(mut self, reader: ReaderPause) -> Self {
        self.reader = Some(reader);
        self
    }

    /// Whether the key reference is showing.
    pub const fn help_open(&self) -> bool {
        self.help_open
    }

    /// The open form, if any.
    pub fn form(&self) -> Option<&Form> {
        self.form.as_ref().map(|active| &active.form)
    }

    /// The open container detail view, if any.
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
        while !self.should_quit {
            terminal.draw(|frame| ui::render(self, frame))?;
            // A resize needs no handling of its own: the next loop iteration redraws.
            let event = events.recv();
            match event {
                Ok(AppEvent::Terminal(Ok(Event::Key(key)))) => self.handle_key(key),
                Ok(AppEvent::Terminal(Ok(_))) => {}
                Ok(AppEvent::Terminal(Err(error))) => return Err(error),
                Ok(AppEvent::Engine(msg)) => self.handle_msg(msg),
                Ok(AppEvent::Update(report)) => self.handle_update(report),
                // Every sender is gone: nothing can ever arrive again.
                Err(_) => break,
            }
            if let Some(pending) = self.pending_edit.take() {
                self.edit(terminal, &pending);
            }
        }
        Ok(())
    }

    /// Open a quadlet in the user's editor with the terminal handed over, then save the result.
    fn edit(&mut self, terminal: &mut DefaultTerminal, pending: &PendingEdit) {
        let editor = editor::resolve(
            std::env::var_os("VISUAL").as_deref(),
            std::env::var_os("EDITOR").as_deref(),
        );
        if let Some(reader) = &self.reader {
            reader.pause();
        }
        ratatui::restore();
        let result = editor::edit(&editor, &pending.name, &pending.text);
        *terminal = ratatui::init();
        if let Some(reader) = &self.reader {
            reader.resume();
        }
        match result {
            Ok(Some(content)) => self.send(Command::Quadlet(QuadletCommand::Save {
                name: pending.name.clone(),
                content,
            })),
            Ok(None) => {
                self.notice = Some(Notice {
                    text: format!("No changes to {}", pending.name),
                    is_error: false,
                });
            }
            Err(error) => {
                self.notice = Some(Notice {
                    text: error,
                    is_error: true,
                });
            }
        }
    }

    /// Fold a report from the engine into the state.
    pub fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::State {
                connection,
                snapshot,
            } => {
                self.connection = connection;
                self.snapshot = snapshot.map(|boxed| *boxed).unwrap_or_default();
            }
            Msg::Done(Ok(text)) => {
                self.notice = Some(Notice {
                    text,
                    is_error: false,
                });
            }
            Msg::Done(Err(text)) => {
                self.notice = Some(Notice {
                    text,
                    is_error: true,
                });
            }
            Msg::Machines(result) => self.machines.apply(result),
            Msg::Cluster(report) => {
                let applied = self.kube.local_mut().apply(report);
                match applied.notice {
                    Some(Ok(text)) => {
                        self.notice = Some(Notice {
                            text,
                            is_error: false,
                        });
                    }
                    Some(Err(text)) => {
                        self.notice = Some(Notice {
                            text,
                            is_error: true,
                        });
                    }
                    None => {}
                }
                if let Some(command) = applied.command {
                    self.send(command);
                }
            }
            Msg::Quadlets(result) => self.quadlets.apply(result),
            Msg::QuadletSource { name, result } => match result {
                Ok(text) => self.pending_edit = Some(PendingEdit { name, text }),
                Err(error) => {
                    self.notice = Some(Notice {
                        text: format!("Could not read {name}: {error}"),
                        is_error: true,
                    });
                }
            },
            Msg::KubeConfig {
                contexts,
                current,
                warnings,
                kubectl_installed,
            } => self
                .kube
                .apply_config(contexts, current, warnings, kubectl_installed),
            Msg::KubeNamespaces { context, result } => {
                if let Some(command) = self.kube.apply_namespaces(&context, result) {
                    self.send(command);
                }
            }
            Msg::KubeItems { query, result } => self.kube.apply_items(&query, result),
            Msg::Inspect {
                resource,
                id,
                result,
            } => {
                if let Some(detail) = self
                    .detail
                    .as_mut()
                    .filter(|open| open.resource() == resource && open.id() == id)
                {
                    detail.set_inspect(result);
                }
            }
            Msg::LogChunk { session, text } => {
                if let Some(detail) = self.detail_for(session) {
                    detail.push_logs(&text);
                }
            }
            Msg::LogEnded { session, error } => {
                if let Some(detail) = self.detail_for(session) {
                    detail.end_logs(error);
                }
            }
        }
    }

    /// Fold a report from the update thread into the state.
    pub fn handle_update(&mut self, report: UpdateReport) {
        match report {
            UpdateReport::Checked { explicit, result } => match result {
                Ok(Some(available)) => {
                    if explicit {
                        self.notice = Some(Notice {
                            text: available_text(&available),
                            is_error: false,
                        });
                    }
                    self.update = UpdateStatus::Available(available);
                }
                Ok(None) => {
                    self.update = UpdateStatus::Idle;
                    if explicit {
                        self.notice = Some(Notice {
                            text: format!(
                                "skie-tui {} is the latest release",
                                crate::update::CURRENT_VERSION
                            ),
                            is_error: false,
                        });
                    }
                }
                // A failed startup check is not worth interrupting anyone for.
                Err(error) => {
                    self.update = UpdateStatus::Idle;
                    if explicit {
                        self.notice = Some(Notice {
                            text: error,
                            is_error: true,
                        });
                    }
                }
            },
            UpdateReport::Installed(Ok(version)) => {
                self.notice = Some(Notice {
                    text: format!(
                        "Installed skie-tui {version}: quit and start it again to use it"
                    ),
                    is_error: false,
                });
                self.update = UpdateStatus::Installed(version);
            }
            UpdateReport::Installed(Err(error)) => {
                self.notice = Some(Notice {
                    text: error,
                    is_error: true,
                });
                if let UpdateStatus::Installing(available) = std::mem::take(&mut self.update) {
                    self.update = UpdateStatus::Available(available);
                }
            }
        }
    }

    /// `U`: check for a newer release, or install the one already found.
    fn update_key(&mut self) {
        let notice = match &self.update {
            _ if self.updates.is_none() => {
                Err("Updates are not available in this session".to_owned())
            }
            UpdateStatus::Idle => {
                if self.request_update(UpdateRequest::Check { explicit: true }) {
                    self.update = UpdateStatus::Checking;
                    Ok("Checking for a newer skie-tui…".to_owned())
                } else {
                    Err("The update thread has stopped".to_owned())
                }
            }
            UpdateStatus::Checking => Ok("Still checking for a newer skie-tui…".to_owned()),
            UpdateStatus::Available(available) if available.refusal.is_none() => {
                let available = available.clone();
                self.install_update(available)
            }
            UpdateStatus::Available(available) => Err(format!(
                "skie-tui {} cannot update itself: {}. Get it from {}",
                available.info.version,
                available.refusal.as_deref().unwrap_or_default(),
                available.info.url
            )),
            UpdateStatus::Installing(available) => Ok(format!(
                "Still installing skie-tui {}…",
                available.info.version
            )),
            UpdateStatus::Installed(version) => Ok(format!(
                "skie-tui {version} is installed: quit and start it again to use it"
            )),
        };
        self.notice = Some(match notice {
            Ok(text) => Notice {
                text,
                is_error: false,
            },
            Err(text) => Notice {
                text,
                is_error: true,
            },
        });
    }

    /// Start installing `available`; the notice to show.
    fn install_update(&mut self, available: Available) -> Result<String, String> {
        let version = available.info.version.clone();
        if self.request_update(UpdateRequest::Install(available.info.clone())) {
            self.update = UpdateStatus::Installing(available);
            Ok(format!("Downloading and verifying skie-tui {version}…"))
        } else {
            Err("The update thread has stopped".to_owned())
        }
    }

    /// Hand `request` to the update thread; `false` if there is none (any more).
    fn request_update(&self, request: UpdateRequest) -> bool {
        self.updates
            .as_ref()
            .is_some_and(|updates| updates.send(request).is_ok())
    }

    /// The open detail view, if it is the one `session` belongs to. Chunks from a stream that
    /// was closed (or replaced by another container's) must not leak into the current view.
    fn detail_for(&mut self, session: u64) -> Option<&mut Detail> {
        self.detail
            .as_mut()
            .filter(|open| open.session() == session)
    }

    /// Open the detail view for a resource: fetch its `inspect` and, for containers, start the
    /// log stream.
    fn open_detail(&mut self, resource: Resource, id: String, name: String, tab: Tab) {
        let session = self.next_session;
        self.next_session = self.next_session.saturating_add(1);
        self.detail = Some(Detail::new(resource, id.clone(), name, tab, session));
        if resource == Resource::Container {
            self.send(Command::FollowLogs {
                session,
                id: id.clone(),
            });
        }
        self.send(Command::Inspect { resource, id });
    }

    /// Open a viewer for text that `command` fetches (Kubernetes YAML, describe or logs).
    fn open_text(&mut self, id: String, name: String, label: &'static str, command: Command) {
        let session = self.next_session;
        self.next_session = self.next_session.saturating_add(1);
        self.detail =
            Some(Detail::new(Resource::Kube, id, name, Tab::Inspect, session).with_label(label));
        self.send(command);
    }

    fn open_form(&mut self, kind: FormKind) {
        let form = forms::new_form(&kind);
        self.form = Some(ActiveForm { kind, form });
    }

    /// Route a key to the open form; on submit, build its command or show what is wrong.
    fn form_key(&mut self, key: KeyEvent) {
        let Some(mut active) = self.form.take() else {
            return;
        };
        match active.form.handle_key(key) {
            FormKey::Cancel => {}
            FormKey::Handled => self.form = Some(active),
            FormKey::Submit => match forms::build(&active.kind, &active.form) {
                Ok(command) => self.send(command),
                Err(error) => {
                    active.form.set_error(error);
                    self.form = Some(active);
                }
            },
        }
    }

    fn close_detail(&mut self) {
        if self.detail.take().is_some() {
            self.send(Command::StopLogs);
        }
    }

    /// React to one key event.
    pub fn handle_key(&mut self, key: KeyEvent) {
        // Windows also reports key releases (and repeats); acting on them would double every key.
        if key.kind != KeyEventKind::Press {
            return;
        }
        self.notice = None;
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            self.should_quit = true;
            return;
        }
        if self.form.is_some() {
            self.form_key(key);
            return;
        }
        if let Some(detail) = self.detail.as_mut() {
            if detail.handle_key(key) == DetailKey::Close {
                self.close_detail();
            }
            return;
        }
        if self.help_open {
            self.help_open = false;
            return;
        }
        if key.code == KeyCode::Char('?')
            && !key.modifiers.contains(KeyModifiers::CONTROL)
            && !self.typing()
        {
            self.help_open = true;
            return;
        }
        if self.page == Page::Containers {
            match self.containers.handle_key(key, &self.snapshot.containers) {
                KeyResult::Handled => return,
                KeyResult::Command(command) => {
                    self.send(command);
                    return;
                }
                KeyResult::Form(kind) => {
                    self.open_form(kind);
                    return;
                }
                KeyResult::Open { id, name, tab } => {
                    self.open_detail(Resource::Container, id, name, tab);
                    return;
                }
                KeyResult::Ignored => {}
            }
        }
        match self.page_key(key) {
            PageKey::Handled => return,
            PageKey::Command(command) => {
                self.send_page_command(command);
                return;
            }
            PageKey::Form(kind) => {
                self.open_form(kind);
                return;
            }
            PageKey::Text {
                id,
                name,
                label,
                command,
            } => {
                self.open_text(id, name, label, command);
                return;
            }
            PageKey::Open { resource, id, name } => {
                self.open_detail(resource, id, name, Tab::Inspect);
                return;
            }
            PageKey::Ignored => {}
        }
        self.handle_global_key(key);
    }

    /// Send what a page asked for. Loading an image into Kubernetes first checks that there is a
    /// cluster to load it into, and marks the cluster busy while it runs.
    fn send_page_command(&mut self, command: Command) {
        if let Command::Cluster(ClusterCommand::LoadImage { reference }) = &command {
            if !self.kube.local().is_running() {
                self.notice = Some(Notice {
                    text: "Kubernetes is not running: enable it on the Kubernetes page (6)"
                        .to_owned(),
                    is_error: true,
                });
                return;
            }
            let step = format!("Loading {reference} into Kubernetes…");
            self.kube.local_mut().begin(&step);
        }
        self.send(command);
    }

    /// Whether the current page is collecting text, in which `?` is a character like any other.
    fn typing(&self) -> bool {
        let mode = match self.page {
            Page::Containers => self.containers.mode(),
            Page::Images => self.images.mode(),
            Page::Pods => self.pods.mode(),
            Page::Volumes => self.volumes.mode(),
            Page::Networks => self.networks.mode(),
            Page::Kubernetes => self
                .kube
                .session()
                .map_or_else(|| self.kube.contexts().mode(), |open| open.list().mode()),
            Page::Machines => self.machines.list().mode(),
            Page::Quadlets => self.quadlets.list().mode(),
        };
        matches!(mode, Mode::Filtering | Mode::Prompting(_))
    }

    /// Offer `key` to the current page's list.
    fn page_key(&mut self, key: KeyEvent) -> PageKey {
        let snapshot = &self.snapshot;
        match self.page {
            Page::Images => self.images.handle_key(key, &snapshot.images),
            Page::Pods => pods::handle_key(&mut self.pods, key, &snapshot.pods),
            Page::Volumes => volumes::handle_key(&mut self.volumes, key, &snapshot.volumes),
            Page::Networks => networks::handle_key(&mut self.networks, key, &snapshot.networks),
            Page::Kubernetes => self.kube.handle_key(key),
            Page::Machines => self.machines.handle_key(key),
            Page::Quadlets => self.quadlets.handle_key(key),
            Page::Containers => PageKey::Ignored,
        }
    }

    /// Switch pages. The Kubernetes page reads the kubeconfig the first time it is shown.
    fn show_page(&mut self, page: Page) {
        self.page = page;
        if page == Page::Kubernetes {
            if let Some(command) = self.kube.on_show() {
                self.send(command);
            }
            if let Some(command) = self.kube.local().on_show() {
                self.send(command);
            }
        }
        if page == Page::Machines {
            self.send(MachinesState::on_show());
        }
        if page == Page::Quadlets {
            self.send(QuadletsState::on_show());
        }
    }

    fn handle_global_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Char('q') | KeyCode::Esc, _) => self.should_quit = true,
            (KeyCode::Char('U'), _) => self.update_key(),
            (KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h'), _) => {
                self.show_page(self.page.previous());
            }
            (KeyCode::Tab | KeyCode::Right | KeyCode::Char('l'), _) => {
                self.show_page(self.page.next());
            }
            (KeyCode::Char(digit), KeyModifiers::NONE) => {
                if let Some(page) = digit.to_digit(10).and_then(Page::from_number) {
                    self.show_page(page);
                }
            }
            _ => {}
        }
    }

    fn send(&mut self, command: Command) {
        if self.commands.send(command).is_err() {
            self.notice = Some(Notice {
                text: "The engine thread has stopped".to_owned(),
                is_error: true,
            });
        }
    }
}

/// What to say when a newer release is found.
fn available_text(available: &Available) -> String {
    let version = &available.info.version;
    available.refusal.as_ref().map_or_else(
        || format!("skie-tui {version} is available: press U to install it"),
        |reason| {
            format!(
                "skie-tui {version} is available ({}), but this copy cannot update itself: {reason}",
                available.info.url
            )
        },
    )
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Receiver};

    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use skie_podman::models::Container;

    use super::App;
    use crate::engine::{Command, Connection, ContainerAction, Msg, Resource, Snapshot};
    use crate::form::Form;
    use crate::page::Page;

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
        assert_eq!(app.page(), Page::Quadlets, "h wraps to the last page");
    }

    #[test]
    fn digits_jump_to_a_page_and_unknown_digits_are_ignored() {
        let (mut app, _inbox) = app();
        app.handle_key(press(KeyCode::Char('4')));
        assert_eq!(app.page(), Page::Volumes, "4 is the fourth tab");
        app.handle_key(press(KeyCode::Char('9')));
        assert_eq!(app.page(), Page::Volumes, "9 has no page");
        app.handle_key(press(KeyCode::Char('0')));
        assert_eq!(app.page(), Page::Volumes, "0 has no page");
    }

    #[test]
    fn quit_keys_stop_the_loop() {
        for key in [
            press(KeyCode::Char('q')),
            press(KeyCode::Esc),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            let (mut app, _inbox) = app();
            app.handle_key(key);
            assert!(app.should_quit(), "{key:?} must quit");
        }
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
        assert_eq!(
            *app.detail().expect("open").inspect(),
            crate::detail::Inspect::Loading,
            "inspect of another container is ignored"
        );
        app.handle_msg(Msg::Inspect {
            resource: Resource::Container,
            id: "abc".to_owned(),
            result: Ok("{}".to_owned()),
        });
        assert_eq!(
            *app.detail().expect("open").inspect(),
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
            Ok(Command::PullImage {
                reference: "redis".to_owned()
            }),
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
    fn enter_on_an_image_opens_the_run_form_prefilled() {
        let (mut app, _inbox) = app_with(Snapshot {
            images: vec![skie_podman::models::Image {
                id: "sha256:abc".to_owned(),
                repo_tags: vec!["docker.io/library/alpine:3.20".to_owned()],
                ..skie_podman::models::Image::default()
            }],
            ..Snapshot::default()
        });
        app.handle_key(press(KeyCode::Char('3')));
        app.handle_key(press(KeyCode::Enter));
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
        assert!(app.help_open(), "opened");
        app.handle_key(press(KeyCode::Char('q')));
        assert!(!app.help_open(), "closed by any key");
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
        assert!(!app.help_open(), "not while filtering");
        assert_eq!(app.containers().filter(), "?", "typed into the filter");
        app.handle_key(press(KeyCode::Esc));

        app.handle_key(press(KeyCode::Char('n')));
        app.handle_key(press(KeyCode::Char('?')));
        assert!(!app.help_open(), "not in a form");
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
            app.pending_edit
                .as_ref()
                .is_some_and(|pending| pending.name == "web.container"),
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
        let lines = app.detail().map(|open| open.visible_inspect(10));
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
}
