//! Key presses: what is on top gets them first (a question, a form, a menu, the help, a detail
//! view), then the page, then the keys that work everywhere.

use std::sync::{Arc, OnceLock};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use skie_extensions::image_checkers;
use skie_podman::Prune;

use super::{ActiveForm, App, Pending, Question, Then};
use crate::cluster_worker::ClusterCommand;
use crate::detail::{Detail, DetailKey, Tab};
use crate::theme;
use skie_podman::SshConnection;

use crate::engine::{Command, Connection, MachineCommand, Resource};
use crate::form::FormKey;
use crate::forms::{self, FormKind};
use crate::help;
use crate::info::{self, Scroll};
use crate::list::{ListState, Mode, PageKey, Row};
use crate::load::Load;
use crate::local::{EditFor, Local, MANIFEST};
use crate::machines::MachinesState;
use crate::ops::Op;
use crate::page::Page;
use crate::picker::{Choice, Item, Picker, PickerKey};
use crate::quadlets::QuadletsState;
use crate::settings::Settings;
use crate::tasks::TaskState;
use crate::watch::Watch;
use crate::{compose, desktop, networks, pods, secrets, update, volumes};

impl App {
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
        self.route(key);
        self.follow_screen();
    }

    fn route(&mut self, key: KeyEvent) {
        if let Some(question) = self.question.take() {
            self.answer(question, key.code);
        } else if self.form.is_some() {
            self.form_key(key);
        } else if self.picker.is_some() {
            self.picker_key(key);
        } else if self.help.is_some() {
            self.help_key(key);
        } else if self.overlay_key(key) {
            // It opened the menu, the palette or the help.
        } else if self.detail.is_some() {
            self.detail_key(key);
        } else if !self.offline_key(key) {
            match self.page_key(self.page, key) {
                PageKey::Ignored => self.global_key(key),
                outcome => self.apply(outcome),
            }
        }
    }

    /// Insert pasted text wherever text is being typed.
    pub fn paste(&mut self, text: &str) {
        if self.question.is_some() {
            return;
        }
        if let Some(active) = &mut self.form {
            active.form.paste(text);
        } else if let Some(picker) = &mut self.picker {
            picker.paste(text);
        } else if let Some(detail) = &mut self.detail {
            detail.paste(text);
        } else if self.help.is_none()
            && let Some(list) = self.list_mut(self.page)
        {
            list.paste(text);
        }
    }

    /// Whether a key would now be text, or the answer to a question of the page's own.
    fn busy(&self) -> bool {
        self.detail.as_ref().map_or_else(
            || {
                *self.mode() != Mode::Browsing
                    || (self.page == Page::Kubernetes && self.kube.local().confirm().is_some())
            },
            |detail| detail.search().1,
        )
    }

    /// The keys that open something over whatever is showing.
    fn overlay_key(&mut self, key: KeyEvent) -> bool {
        if self.busy() {
            return false;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('?') if !control => self.help = Some(Scroll::default()),
            KeyCode::Char('m') if !control => self.open_menu(),
            KeyCode::Char(':') if !control => self.open_palette(),
            KeyCode::Char('k' | 'p') if control => self.open_palette(),
            _ => return false,
        }
        true
    }

    fn help_key(&mut self, key: KeyEvent) {
        if let Some(scroll) = &mut self.help
            && !scroll.handle_key(key)
        {
            self.help = None;
        }
    }

    fn answer(&mut self, question: Question, code: KeyCode) {
        if !matches!(code, KeyCode::Char('y' | 'Y')) {
            self.form = question.form;
            return;
        }
        match question.then {
            Then::Run(commands) => self.send_all(commands),
            Then::Quit => self.should_quit = true,
        }
    }

    // ---- menu and palette ---------------------------------------------------------------------

    /// What the page can do now, as menu items that press the page's own keys.
    fn page_actions(&self, page: Page) -> Vec<Item> {
        help::keys_now(page, self.kube.session().is_some())
            .iter()
            .filter_map(|entry| {
                let code = entry.press?;
                Some(Item {
                    key: Some(code),
                    ..Item::new(entry.what, "", Choice::PagePress(code))
                })
            })
            .collect()
    }

    /// Everything that can be done here: the detail view's keys, then the page's.
    fn open_menu(&mut self) {
        let Some(detail) = &self.detail else {
            let mut items = self.page_actions(self.page);
            if let Some(id) = self.selected_id(self.page) {
                items.extend(self.extension_entries(self.page, &id));
            }
            self.picker = Some(Picker::menu(self.page.title(), items));
            return;
        };
        let mut items: Vec<Item> = help::DETAIL
            .iter()
            .filter_map(|entry| {
                let code = entry.press?;
                Some(Item {
                    key: Some(code),
                    ..Item::new(entry.what, "", Choice::Press(code))
                })
            })
            .collect();
        if let Some(page) = owner(detail.resource()) {
            for mut item in self.page_actions(page) {
                // The view's own meaning of a key wins; the page's stays reachable by arrow.
                if items.iter().any(|taken| taken.key == item.key) {
                    item.key = None;
                }
                items.push(item);
            }
            items.extend(self.extension_entries(page, detail.id()));
        }
        let title = format!("{} {}", detail.resource().noun(), detail.name());
        self.picker = Some(Picker::menu(title, items));
    }

    /// What extensions add to the menu of a container or an image.
    fn extension_entries(&self, page: Page, id: &str) -> Vec<Item> {
        let snapshot = &self.snapshot;
        let (menu, about) = match page {
            Page::Containers => (
                "dashboard/container",
                snapshot
                    .containers
                    .iter()
                    .find(|found| found.id == id)
                    .map(serde_json::to_value),
            ),
            Page::Images => (
                "dashboard/image",
                snapshot
                    .images
                    .iter()
                    .find(|found| found.id == id)
                    .map(serde_json::to_value),
            ),
            _ => return Vec::new(),
        };
        about
            .and_then(Result::ok)
            .map(|about| self.extensions.entries_for(menu, &about))
            .unwrap_or_default()
    }

    /// Everything that can be reached by typing a part of its name.
    fn open_palette(&mut self) {
        let mut items: Vec<Item> = Page::ALL
            .into_iter()
            .map(|page| {
                let digit = page.digit().map(String::from).unwrap_or_default();
                Item::new(page.title(), format!("page {digit}"), Choice::Page(page))
            })
            .collect();
        items.extend(self.page_actions(self.page).into_iter().map(|item| {
            let key = item.key.map(crate::picker::key_name).unwrap_or_default();
            Item {
                key: None,
                note: format!("{} {key}", self.page.title()),
                ..item
            }
        }));
        items.extend(self.extensions.actions());
        let open = |resource: Resource, id: &str, name: String, tab: Tab| {
            Item::new(
                name.clone(),
                resource.noun(),
                Choice::Open {
                    resource,
                    id: id.to_owned(),
                    name,
                    tab,
                },
            )
        };
        let snapshot = &self.snapshot;
        items.extend(snapshot.containers.iter().map(|found| {
            let name = found.name().to_owned();
            open(Resource::Container, &found.id, name, Tab::Logs)
        }));
        items.extend(
            snapshot
                .pods
                .iter()
                .map(|found| open(Resource::Pod, &found.id, found.name.clone(), Tab::Summary)),
        );
        items.extend(
            snapshot
                .images
                .iter()
                .map(|found| open(Resource::Image, &found.id, found.label(), Tab::Summary)),
        );
        items.extend(
            snapshot
                .volumes
                .iter()
                .map(|found| (Resource::Volume, &found.name))
                .chain(
                    snapshot
                        .networks
                        .iter()
                        .map(|found| (Resource::Network, &found.name)),
                )
                .map(|(resource, name)| open(resource, name, name.clone(), Tab::Summary)),
        );
        self.picker = Some(Picker::new("Go to or do", items));
    }

    fn picker_key(&mut self, key: KeyEvent) {
        let Some(mut picker) = self.picker.take() else {
            return;
        };
        match picker.handle_key(key) {
            PickerKey::Handled => self.picker = Some(picker),
            PickerKey::Close => {}
            PickerKey::Chosen(choice) => self.choose(choice),
        }
    }

    fn choose(&mut self, choice: Choice) {
        match choice {
            Choice::Press(code) => self.route(KeyEvent::new(code, KeyModifiers::NONE)),
            Choice::PagePress(code) => self.press_on_page(code),
            Choice::Page(page) => {
                self.close_detail();
                self.show_page(page);
            }
            Choice::Run(command) => {
                // A list asked for from a menu replaces the one showing.
                if let Command::Kube(crate::kube_worker::KubeCommand::List(query)) = &command {
                    self.kube.follow(query);
                }
                self.send(command);
            }
            Choice::Ask { question, command } => {
                self.apply(PageKey::Confirm {
                    question,
                    commands: vec![command],
                });
            }
            Choice::Form(kind) => self.open_form(kind),
            Choice::Nothing => {}
            Choice::More(picker) => self.picker = Some(*picker),
            Choice::Text {
                id,
                name,
                label,
                command,
            } => {
                self.close_detail();
                self.open_text(id, name, label, *command);
            }
            Choice::Open {
                resource,
                id,
                name,
                tab,
            } => {
                if let Some(list) = owner(resource).and_then(|page| self.list_mut(page)) {
                    list.select_id(&id);
                }
                self.close_detail();
                self.open_detail(resource, id, name, tab);
            }
        }
    }

    /// Press a page's key from a menu. From a detail view it is only about what the view shows,
    /// so nothing happens when the page's cursor is on something else by now.
    fn press_on_page(&mut self, code: KeyCode) {
        let key = KeyEvent::new(code, KeyModifiers::NONE);
        let Some(detail) = &self.detail else {
            self.route(key);
            return;
        };
        let Some(page) = owner(detail.resource()) else {
            return;
        };
        if self.selected_id(page).as_deref() != Some(detail.id()) {
            let gone = format!("{} is not in the list any more", detail.name());
            self.notice = Some(Err(gone).into());
            return;
        }
        let outcome = self.page_key(page, key);
        if *self.mode_of(page) != Mode::Browsing {
            // The page asks something: show it.
            self.close_detail();
            if self.page != page {
                self.show_page(page);
            }
        }
        self.apply(outcome);
    }

    /// The id of the row a page's cursor is on.
    fn selected_id(&self, page: Page) -> Option<String> {
        fn id<T: Row>(list: &ListState, all: &[T]) -> Option<String> {
            list.selected(all).map(|row| row.id().into_owned())
        }
        let snapshot = &self.snapshot;
        match page {
            Page::Containers => id(self.containers.list(), &snapshot.containers),
            Page::Images => id(self.images.list(), &snapshot.images),
            Page::Pods => id(&self.pods, &snapshot.pods),
            Page::Volumes => id(&self.volumes, &snapshot.volumes),
            Page::Networks => id(&self.networks, &snapshot.networks),
            Page::Connections => id(self.connections.list(), &self.connections.entries()),
            _ => None,
        }
    }

    // ---- pages --------------------------------------------------------------------------------

    const fn list_mut(&mut self, page: Page) -> Option<&mut ListState> {
        Some(match page {
            Page::Containers => self.containers.list_mut(),
            Page::Images => self.images.list_mut(),
            Page::Pods => &mut self.pods,
            Page::Volumes => &mut self.volumes,
            Page::Networks => &mut self.networks,
            Page::Compose => &mut self.compose,
            Page::Connections => self.connections.list_mut(),
            Page::Secrets => &mut self.secrets,
            Page::Tools => self.tools.list_mut(),
            Page::Extensions => self.extensions.list_mut(),
            Page::Kubernetes => self.kube.list_mut(),
            Page::Machines => self.machines.list_mut(),
            Page::Quadlets => self.quadlets.list_mut(),
            Page::Registries => self.registries.list_mut(),
            Page::Tasks => self.tasks.list_mut(),
            Page::Dashboard | Page::Docker | Page::Troubleshooting | Page::Settings => return None,
        })
    }

    /// The keys that help when there is no engine, on the pages that need one.
    fn offline_key(&mut self, key: KeyEvent) -> bool {
        if !(self.page.needs_engine() || self.page == Page::Dashboard)
            || self.connection == Connection::Running
        {
            return false;
        }
        match (key.code, &self.connection) {
            (KeyCode::Char('s'), Connection::MachineStopped(name)) => {
                let name = name.clone();
                self.send(Command::Machine(MachineCommand::Start { name }));
            }
            (KeyCode::Char('n'), Connection::NoMachine) => self.open_form(FormKind::Machine),
            (KeyCode::Char('R') | KeyCode::F(5), Connection::Ssh { name, .. }) => {
                let name = name.clone();
                self.send(Command::SelectConnection(Some(name)));
            }
            (KeyCode::Char('R') | KeyCode::F(5), _) => self.send(Command::Refresh),
            _ => return false,
        }
        true
    }

    /// Offer `key` to a page.
    fn page_key(&mut self, page: Page, key: KeyEvent) -> PageKey {
        let snapshot = &self.snapshot;
        match page {
            Page::Containers => {
                self.containers
                    .handle_key(key, &snapshot.containers, &snapshot.networks)
            }
            Page::Images => self.images.handle_key(key, &snapshot.images),
            Page::Pods => pods::handle_key(&mut self.pods, key, &snapshot.pods),
            Page::Volumes => volumes::handle_key(&mut self.volumes, key, &snapshot.volumes),
            Page::Networks => networks::handle_key(&mut self.networks, key, &snapshot.networks),
            Page::Compose => compose::handle_key(&mut self.compose, key, &self.projects),
            Page::Secrets => secrets::handle_key(&mut self.secrets, key, &snapshot.secrets),
            Page::Kubernetes => self.kube.handle_key(key),
            Page::Machines => self.machines.handle_key(key),
            Page::Quadlets => self.quadlets.handle_key(key),
            Page::Registries => self.registries.handle_key(key, self.extensions.all()),
            Page::Connections => self.connections.handle_key(key),
            Page::Tools => self.tools.handle_key(key),
            Page::Extensions => self.extensions.handle_key(key),
            Page::Tasks => self.tasks.handle_key(key),
            Page::Dashboard | Page::Docker | Page::Troubleshooting | Page::Settings => {
                if self.scroll.handle_key(key) {
                    PageKey::Handled
                } else {
                    self.text_page_key(page, key.code)
                }
            }
        }
    }

    fn text_page_key(&self, page: Page, code: KeyCode) -> PageKey {
        match (page, code) {
            (Page::Dashboard, KeyCode::Char('x')) => {
                let items = self.extensions.actions();
                if items.is_empty() {
                    PageKey::Refused("No extension has anything to run".to_owned())
                } else {
                    PageKey::Pick(Picker::new("Run from an extension", items))
                }
            }
            (Page::Dashboard, KeyCode::Char('n')) => PageKey::Form(FormKind::Run {
                image: String::new(),
            }),
            (Page::Dashboard, KeyCode::Char('P')) => clean_up(),
            (Page::Dashboard, KeyCode::Char('R') | KeyCode::F(5)) => {
                PageKey::Commands(vec![Command::Refresh, Command::Load(Load::Disk)])
            }
            (Page::Docker, KeyCode::Char('R') | KeyCode::F(5)) => {
                PageKey::Command(Command::Load(Load::Docker))
            }
            (Page::Docker, KeyCode::Char('c')) => self.copy_docker_command(),
            (Page::Troubleshooting, KeyCode::Char('R') | KeyCode::F(5)) => {
                PageKey::Commands(vec![Command::Refresh, Command::Load(Load::Diagnosis)])
            }
            (Page::Troubleshooting, KeyCode::Char('c')) => self.report().map_or_else(
                || PageKey::Refused("The report is not ready yet".to_owned()),
                |report| PageKey::Command(Command::Local(Local::Copy(report))),
            ),
            (Page::Troubleshooting, KeyCode::Char('w')) => self.report().map_or_else(
                || PageKey::Refused("The report is not ready yet".to_owned()),
                |text| {
                    PageKey::Form(FormKind::SaveText {
                        name: "skie-report.txt".to_owned(),
                        text,
                    })
                },
            ),
            (Page::Troubleshooting, KeyCode::Char(code @ ('s' | 'r'))) => {
                self.default_machine(code == 's')
            }
            (Page::Settings, KeyCode::Enter) => PageKey::Form(FormKind::Settings {
                settings: self.preferences.settings.clone(),
                check_updates: self.preferences.check_updates,
            }),
            (Page::Settings, KeyCode::Char('R') | KeyCode::F(5)) => {
                PageKey::Command(Command::Local(Local::ReadSettings))
            }
            _ => PageKey::Ignored,
        }
    }

    fn copy_docker_command(&self) -> PageKey {
        let mut commands: Vec<String> = self
            .docker
            .iter()
            .flat_map(|(compat, socket)| info::advice(compat, socket.as_deref()))
            .flat_map(|step| step.commands)
            .collect();
        let copy = |command: String| Command::Local(Local::Copy(command));
        match commands.len() {
            0 => PageKey::Refused("There is no command to copy".to_owned()),
            1 => commands
                .pop()
                .map_or(PageKey::Handled, |only| PageKey::Command(copy(only))),
            _ => PageKey::Pick(Picker::new(
                "Copy a command",
                commands
                    .into_iter()
                    .map(|command| Item::new(command.clone(), "", Choice::Run(copy(command))))
                    .collect(),
            )),
        }
    }

    /// Start or restart the machine Skie connects to.
    fn default_machine(&self, start: bool) -> PageKey {
        let Some(machine) = self.diagnosis.as_ref().and_then(|found| found.machine()) else {
            return PageKey::Refused("There is no Podman machine".to_owned());
        };
        let name = machine.name.clone();
        match (start, machine.running || machine.starting) {
            (true, true) => PageKey::Refused(format!("{name} is already running")),
            (false, true) => PageKey::Confirm {
                question: format!("Restart machine {name}? Its containers stop"),
                commands: vec![Command::Machine(MachineCommand::Restart { name })],
            },
            (_, false) => PageKey::Command(Command::Machine(MachineCommand::Start { name })),
        }
    }

    /// Carry out what a page made of a key.
    fn apply(&mut self, outcome: PageKey) {
        match outcome {
            PageKey::Ignored | PageKey::Handled => {}
            PageKey::Command(command) => self.send(command),
            PageKey::Commands(commands) => self.send_all(commands),
            PageKey::Confirm { question, commands } => {
                self.question = Some(Question {
                    text: question,
                    then: Then::Run(commands),
                    form: None,
                });
            }
            PageKey::Pick(picker) => self.picker = Some(picker),
            PageKey::Refused(why) => self.notice = Some(Err(why).into()),
            PageKey::Form(kind) => self.open_form(kind),
            PageKey::Text {
                id,
                name,
                label,
                command,
            } => {
                self.close_detail();
                self.open_text(id, name, label, command);
            }
            PageKey::Show {
                id,
                name,
                label,
                text,
            } => {
                self.close_detail();
                self.open_viewer(id, name, label);
                if let Some(detail) = &mut self.detail {
                    detail.set_text(Tab::Inspect, Ok(text));
                }
            }
            PageKey::Open {
                resource,
                id,
                name,
                tab,
            } => {
                self.close_detail();
                self.open_detail(resource, id, name, tab);
            }
        }
    }

    /// Switch pages, and read what the page needs besides the engine's lists.
    pub(super) fn show_page(&mut self, page: Page) {
        self.page = page;
        self.scroll.reset();
        match page {
            Page::Kubernetes => {
                if let Some(command) = self.kube.on_show() {
                    self.send(command);
                }
                if let Some(command) = self.kube.local().on_show() {
                    self.send(command);
                }
            }
            Page::Machines => self.send(MachinesState::on_show()),
            Page::Quadlets => self.send(QuadletsState::on_show()),
            Page::Registries => self.send(Command::Load(Load::Registries)),
            Page::Docker => self.send(Command::Load(Load::Docker)),
            Page::Tools => self.send(Command::Load(Load::Tools { check: false })),
            Page::Troubleshooting => self.send(Command::Load(Load::Diagnosis)),
            Page::Dashboard | Page::Volumes if self.connection == Connection::Running => {
                self.send(Command::Load(Load::Disk));
            }
            _ => {}
        }
    }

    fn global_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), _) => self.ask_quit(),
            // Everything that Esc closes is closed: one press too many must not end the program.
            (KeyCode::Esc, _) => self.notice = Some(Ok("Press q to quit".to_owned()).into()),
            (KeyCode::Char('U'), _) => self.update_key(),
            (KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h'), _) => {
                self.show_page(self.page.previous());
            }
            (KeyCode::Tab | KeyCode::Right | KeyCode::Char('l'), _) => {
                self.show_page(self.page.next());
            }
            (KeyCode::Char(digit), KeyModifiers::NONE) => {
                if let Some(page) = digit.to_digit(10).and_then(Page::from_digit) {
                    self.show_page(page);
                }
            }
            _ => {}
        }
    }

    /// Quit, or ask first when that would cut something off.
    fn ask_quit(&mut self) {
        let running = self.tasks.running().filter(|task| task.is_long()).count();
        let forwards = self.kube.forwards().len();
        let ends = [(running, "task"), (forwards, "forwarded port")]
            .into_iter()
            .filter(|(number, _)| *number > 0)
            .map(|(number, noun)| crate::fmt::count(number, noun))
            .collect::<Vec<_>>()
            .join(" and ");
        if ends.is_empty() {
            self.should_quit = true;
        } else {
            self.question = Some(Question {
                text: format!("Quit? {ends} would end"),
                then: Then::Quit,
                form: None,
            });
        }
    }

    // ---- forms --------------------------------------------------------------------------------

    pub(super) fn open_form(&mut self, kind: FormKind) {
        let form = forms::new_form(&kind);
        let asks_context = matches!(kind, FormKind::Deploy { .. });
        self.form = Some(ActiveForm { kind, form });
        if asks_context {
            self.prefill_context();
            if let Some(command) = self.kube.on_show() {
                self.send(command);
            }
        }
    }

    /// Fill in the Kubernetes context in use, if the open form asks for one and it is known.
    pub(super) fn prefill_context(&mut self) {
        if let Some(active) = self
            .form
            .as_mut()
            .filter(|active| matches!(active.kind, FormKind::Deploy { .. }))
            && let Some(context) = self.kube.context_in_use()
        {
            active.form.fill_empty("context", context);
        }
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
                Ok(command) => {
                    if let Some(text) = forms::question(&command) {
                        self.question = Some(Question {
                            text,
                            then: Then::Run(vec![command]),
                            form: Some(active),
                        });
                    } else {
                        self.send(command);
                    }
                }
                Err(error) => {
                    active.form.set_error(error);
                    self.form = Some(active);
                }
            },
        }
    }

    // ---- detail views -------------------------------------------------------------------------

    fn detail_key(&mut self, key: KeyEvent) {
        let Some(detail) = self.detail.as_mut() else {
            return;
        };
        match detail.handle_key(key) {
            DetailKey::Close => self.close_detail(),
            DetailKey::Handled | DetailKey::Changed => {
                if detail.nothing_found() {
                    let (needle, _) = detail.search();
                    self.notice = Some(Err(format!("{needle} is not in the text")).into());
                }
            }
            DetailKey::Copy => {
                let text = detail.whole_text();
                self.send(Command::Local(Local::Copy(text)));
            }
            DetailKey::Save => {
                let kind = FormKind::SaveText {
                    name: detail.file_name(),
                    text: detail.whole_text(),
                };
                self.open_form(kind);
            }
        }
    }

    const fn take_session(&mut self) -> u64 {
        let session = self.next_session;
        self.next_session = self.next_session.saturating_add(1);
        session
    }

    /// Open the detail view for a resource: fetch its `inspect` and, for containers, start the
    /// log stream.
    fn open_detail(&mut self, resource: Resource, id: String, name: String, tab: Tab) {
        let session = self.take_session();
        let mut detail = Detail::new(resource, id.clone(), name, tab, session);
        if resource == Resource::Task {
            if let Some(task) = self.tasks.get(&id) {
                detail.push_logs(&task.output());
                match &task.state {
                    TaskState::Running(_) => {}
                    TaskState::Done(_) => detail.end_logs(None),
                    TaskState::Failed(error) => detail.end_logs(Some(error.clone())),
                }
            }
            self.detail = Some(detail);
            return;
        }
        if !image_checkers(self.extensions.all()).is_empty() {
            detail = detail.with_checks();
        }
        self.detail = Some(detail);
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
        self.open_viewer(id, name, label);
        self.send(command);
    }

    pub(super) fn open_viewer(&mut self, id: String, name: String, label: &'static str) {
        let session = self.take_session();
        self.detail =
            Some(Detail::new(Resource::Kube, id, name, Tab::Inspect, session).with_label(label));
    }

    fn close_detail(&mut self) {
        if let Some(closed) = self.detail.take()
            && closed.resource() == Resource::Container
        {
            self.send(Command::StopLogs);
        }
    }

    /// Have the engine keep reporting on what is on the screen, and on nothing else.
    pub(super) fn follow_screen(&mut self) {
        let wanted = match &self.detail {
            Some(detail)
                if !matches!(detail.tab(), Tab::Logs | Tab::Inspect)
                    && !matches!(detail.resource(), Resource::Kube | Resource::Task) =>
            {
                Some(Watch::Tab {
                    session: detail.session(),
                    tab: detail.tab(),
                    resource: detail.resource(),
                    id: detail.id().to_owned(),
                    service: detail.service(),
                })
            }
            None if self.page == Page::Dashboard && self.connection == Connection::Running => {
                Some(Watch::Usage)
            }
            Some(_) | None => None,
        };
        if wanted != self.watching {
            self.watching.clone_from(&wanted);
            self.send(Command::Watch(wanted));
        }
    }

    // ---- commands -----------------------------------------------------------------------------

    /// Send `command`, asking first when it would change something it cannot undo.
    pub(super) fn submit(&mut self, command: Command) {
        match forms::question(&command) {
            Some(text) => {
                self.question = Some(Question {
                    text,
                    then: Then::Run(vec![command]),
                    form: None,
                });
            }
            None => self.send(command),
        }
    }

    fn send_all(&mut self, commands: Vec<Command>) {
        for command in commands {
            self.send(command);
        }
    }

    /// Do what `command` asks: here, if it is something the app does, else in the engine.
    pub(super) fn send(&mut self, command: Command) {
        let target = match &command {
            Command::Op(op) => op.target(),
            Command::Machine(machine) => Op::Machine(machine.clone()).target(),
            Command::Container { id, .. } => Some(format!("container {id}")),
            Command::Pod { id, .. } => Some(format!("pod {id}")),
            Command::Extension(command) => command.target(),
            _ => None,
        };
        if let Some(task) = target.and_then(|target| self.tasks.busy_with(&target)) {
            self.notice = Some(Err(format!("Wait until this is done: {}", task.title)).into());
            return;
        }
        if let Command::Load(Load::Tags { reference }) = &command {
            // The answer opens a list, but a registry takes a second or two.
            self.notice = Some(Ok(format!("Asking for the tags of {reference}…")).into());
        }
        match command {
            Command::SelectConnection(name) => {
                let label = name.clone();
                self.notice = Some(
                    self.connections
                        .select(name.as_deref())
                        .map(|engine| {
                            self.forward(engine);
                            label.map_or_else(
                                || "Using local Podman discovery".to_owned(),
                                |name| format!("Connecting to SSH engine {name}…"),
                            )
                        })
                        .into(),
                );
            }
            Command::SaveConnection {
                connection,
                previous,
            } => {
                let name = connection.name.clone();
                let before = previous
                    .as_deref()
                    .and_then(|previous| self.connections.get(previous).cloned());
                self.notice = Some(
                    self.connections
                        .save(connection, previous.as_deref())
                        .map(|engine| {
                            self.forward(engine);
                            format!("Saved SSH engine {name}; connecting…")
                        })
                        .into(),
                );
                self.forget_secret_of(before);
            }
            Command::RemoveConnection(name) => {
                let before = self.connections.get(&name).cloned();
                self.notice = Some(
                    self.connections
                        .remove(&name)
                        .map(|engine| {
                            self.forward(engine);
                            format!("Removed SSH engine {name}")
                        })
                        .into(),
                );
                self.forget_secret_of(before);
            }
            Command::DefaultConnection(name) => {
                self.notice = Some(
                    self.connections
                        .set_default(&name)
                        .map(|()| format!("{name} is the startup SSH engine"))
                        .into(),
                );
            }
            Command::Local(local) => self.do_here(local),
            // Loading an image into Kubernetes first checks that there is a cluster to load it
            // into, and marks the cluster busy while it runs.
            Command::Cluster(ClusterCommand::LoadImage { ref reference }) => {
                if self.kube.local().is_running() {
                    let step = format!("Loading {reference} into Kubernetes…");
                    self.kube.local_mut().begin(&step);
                    self.forward(command);
                } else {
                    self.notice = Some(
                        Err(
                            "Kubernetes is not running: enable it on the Kubernetes page (6)"
                                .to_owned(),
                        )
                        .into(),
                    );
                }
            }
            // Its output, or why it failed, gets a viewer.
            Command::Kube(crate::kube_worker::KubeCommand::Apply { dry_run, .. }) => {
                let label = if dry_run { "Check" } else { "Apply" };
                let id = crate::kube_worker::APPLY_KEY.to_owned();
                self.close_detail();
                self.open_viewer(id, "Kubernetes YAML".to_owned(), label);
                self.forward(command);
            }
            other => self.forward(other),
        }
    }

    /// Delete the saved password of an engine that is gone or logs in another way now.
    fn forget_secret_of(&mut self, before: Option<SshConnection>) {
        let account = before.map(|before| before.keychain_account());
        if let Some(account) = account.filter(|account| !self.connections.uses_secret(account)) {
            self.forward(Command::ForgetSecret(account));
        }
    }

    fn forward(&mut self, command: Command) {
        if self.commands.send(command).is_err() {
            self.notice = Some(Err("The engine thread has stopped".to_owned()).into());
        }
    }

    fn do_here(&mut self, local: Local) {
        let outcome = match local {
            Local::Edit(purpose) => {
                let (name, text) = match &purpose {
                    EditFor::Quadlet { name } => (name.clone(), String::new()),
                    EditFor::Object { object, yaml, .. } => {
                        (format!("{}.yaml", object.name), yaml.clone())
                    }
                    EditFor::PlayKube { .. } | EditFor::Apply { .. } => {
                        ("manifest.yaml".to_owned(), MANIFEST.to_owned())
                    }
                };
                self.pending = Some(Pending::Edit {
                    name,
                    text,
                    purpose,
                });
                return;
            }
            Local::PodShell { args, name } => {
                self.pending = Some(Pending::PodShell { args, name });
                return;
            }
            Local::Terminal { what, id, name } => {
                self.pending = Some(Pending::Terminal { what, id, name });
                return;
            }
            Local::SaveText { path, text } => std::fs::write(&path, text)
                .map(|()| format!("Saved {}", path.display()))
                .map_err(|error| format!("Could not write {}: {error}", path.display())),
            Local::Copy(text) => desktop::copy(&text).map(|()| "Copied".to_owned()),
            Local::OpenUrl(url) => desktop::open_url(&url).map(|()| format!("Opened {url}")),
            Local::ReadSettings => {
                if let Some(path) = &self.preferences.path {
                    let settings = Settings::load(path);
                    self.use_settings(settings);
                }
                self.look_up_proxy();
                Ok("Read the settings again".to_owned())
            }
            Local::SaveSettings {
                settings,
                check_updates,
            } => self.save_settings(*settings, check_updates),
        };
        self.notice = Some(outcome.into());
    }

    fn save_settings(&mut self, settings: Settings, check_updates: bool) -> Result<String, String> {
        let path = self
            .preferences
            .path
            .as_ref()
            .ok_or("There is no folder to keep settings in")?;
        settings.save(path)?;
        if let Some(path) = &self.preferences.updates_path {
            update::Settings { check_updates }
                .save_to(path)
                .map_err(|error| format!("Could not write {}: {error}", path.display()))?;
        }
        self.preferences.check_updates = check_updates;
        self.use_settings(settings);
        Ok("Saved the settings".to_owned())
    }

    /// Ask this computer for its proxy, for the Settings page.
    pub(super) fn look_up_proxy(&mut self) {
        let answer = Arc::new(OnceLock::new());
        self.preferences.system_proxy = Arc::clone(&answer);
        std::thread::spawn(move || answer.set(skie_podman::proxy::describe_system()));
    }

    /// Settings take effect at once; another socket or program means connecting anew.
    fn use_settings(&mut self, settings: Settings) {
        let old = std::mem::replace(&mut self.preferences.settings, settings);
        let new = &self.preferences.settings;
        if old == *new {
            return;
        }
        new.apply();
        if old.appearance != new.appearance {
            theme::set_palette(theme::for_appearance(&new.appearance));
        }
        let reconnect = old.socket_path != new.socket_path || old.podman_path != new.podman_path;
        let socket = new.socket();
        if reconnect {
            // A local socket replaces the selected SSH engine as well.
            let _ = self.connections.select(None);
            self.send(Command::UseSocket(socket));
        }
    }
}

/// The page that lists a kind of resource.
const fn owner(resource: Resource) -> Option<Page> {
    Some(match resource {
        Resource::Container => Page::Containers,
        Resource::Pod => Page::Pods,
        Resource::Volume => Page::Volumes,
        Resource::Network => Page::Networks,
        Resource::Image => Page::Images,
        Resource::Kube | Resource::Task => return None,
    })
}

/// Offer every way of removing what is not in use. Each asks again, because nothing brings it
/// back.
fn clean_up() -> PageKey {
    let items = [
        ("all stopped containers", Prune::Containers),
        ("all stopped pods", Prune::Pods),
        ("images without a name", Prune::UntaggedImages),
        ("images no container uses", Prune::UnusedImages),
        ("volumes no container uses, with their data", Prune::Volumes),
        ("networks no container uses", Prune::Networks),
    ]
    .into_iter()
    .map(|(what, prune)| {
        let ask = Choice::Ask {
            question: format!("Remove {what}?"),
            command: Command::Op(Op::Prune(prune)),
        };
        Item::new(what, "", ask)
    })
    .collect();
    PageKey::Pick(Picker::new("Remove", items))
}
