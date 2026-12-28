//! The Extensions page: what is installed, what it offers, and its settings. What extensions add
//! elsewhere (menus of containers and images, registries, the dashboard) comes from here too.

use std::borrow::Cow;
use std::collections::{BTreeMap, VecDeque};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;
use skie_extensions::when::menu_context;
use skie_extensions::{
    ConfigField, ConfigKind, ExtState, ExtensionInfo, HostEvent, Kind, Level, ProviderInfo, SignIn,
    menu_items, providers, setting_text,
};

use crate::describe::Text;
use crate::engine::Command;
use crate::ext_worker::ExtCommand;
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, SortKey, dispatch};
use crate::picker::{Choice, Item, Picker};

/// Lines kept of what extensions print.
const MAX_LOG: usize = 500;

/// How a viewer on an extension is told apart from others.
const VIEWER: &str = "extension:";

impl Row for ExtensionInfo {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.id)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        [&self.name, &self.id, &self.description]
            .iter()
            .any(|text| text.to_lowercase().contains(needle))
    }

    fn sort_columns() -> &'static [&'static str] {
        &["name", "state"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        SortKey::Text(if column == 1 {
            state_word(&self.state).to_owned()
        } else {
            self.name.to_lowercase()
        })
    }
}

/// An extension's state in one word.
#[must_use]
pub const fn state_word(state: &ExtState) -> &'static str {
    match state {
        ExtState::Active => "active",
        ExtState::Disabled => "disabled",
        ExtState::Failed(_) => "failed",
    }
}

/// Something an extension shows all the time, or offers in a menu of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    /// What it says.
    pub text: String,
    /// More about it.
    pub note: String,
    /// The extension's command it runs; empty when it only shows something.
    pub command: String,
}

/// The page's state, and everything extensions said.
#[derive(Debug, Default)]
pub struct Extensions {
    list: ListState,
    /// `None` until the first answer.
    installed: Option<Vec<ExtensionInfo>>,
    /// Status bar items by extension and item id.
    status: BTreeMap<(String, String), Shown>,
    /// Entries for the desktop's tray menu, by extension and item id.
    tray: BTreeMap<(String, String), Shown>,
    /// What they printed: extension, how bad, text.
    log: VecDeque<(String, Level, String)>,
}

impl Extensions {
    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// The extensions; `None` while waiting for the first answer.
    #[must_use]
    pub fn installed(&self) -> Option<&[ExtensionInfo]> {
        self.installed.as_deref()
    }

    /// Every installed extension; none while they are not known yet.
    #[must_use]
    pub fn all(&self) -> &[ExtensionInfo] {
        self.installed.as_deref().unwrap_or_default()
    }

    /// The installed extensions arrived.
    pub fn apply(&mut self, installed: Vec<ExtensionInfo>) {
        self.installed = Some(installed);
    }

    /// Something happened in an extension. Returns what to tell the user right away, if
    /// anything.
    pub fn event(&mut self, event: HostEvent) -> Option<Result<String, String>> {
        match event {
            HostEvent::Message {
                extension,
                level,
                text,
            } => {
                let said = format!("{extension}: {text}");
                self.print(extension, level, text);
                return Some(if level == Level::Error {
                    Err(said)
                } else {
                    Ok(said)
                });
            }
            HostEvent::Log {
                extension,
                level,
                text,
            } => self.print(extension, level, text),
            HostEvent::StatusBar {
                extension,
                id,
                text,
                tooltip,
                command,
                visible,
            } => {
                let item = visible.then_some(Shown {
                    text,
                    note: tooltip,
                    command,
                });
                put(&mut self.status, (extension, id), item);
            }
            HostEvent::TrayItem {
                extension,
                id,
                label,
                enabled,
                checked,
                command,
                visible,
            } => {
                let item = (visible && enabled).then_some(Shown {
                    text: label,
                    note: match checked {
                        Some(true) => "on".to_owned(),
                        Some(false) => "off".to_owned(),
                        None => String::new(),
                    },
                    command,
                });
                put(&mut self.tray, (extension, id), item);
            }
            HostEvent::Stopped { extension } => {
                self.status.retain(|(owner, _), _| *owner != extension);
                self.tray.retain(|(owner, _), _| *owner != extension);
            }
            HostEvent::OpenExternal { .. } | HostEvent::Changed => {}
        }
        None
    }

    fn print(&mut self, extension: String, level: Level, text: String) {
        self.log.push_back((extension, level, text));
        if self.log.len() > MAX_LOG {
            self.log.pop_front();
        }
    }

    // ---- what they add elsewhere --------------------------------------------------------------

    /// Entries for the menu of a container or an image, given as the engine describes it.
    #[must_use]
    pub fn entries_for(&self, menu: &str, about: &Value) -> Vec<Item> {
        menu_items(self.all(), menu, &menu_context(menu, about))
            .into_iter()
            .map(|(extension, entry)| {
                let note = self.name_of(&extension);
                run(
                    extension,
                    entry.command,
                    entry.title,
                    note,
                    vec![about.clone()],
                )
            })
            .collect()
    }

    /// What they show all the time: whose it is, and what it says.
    #[must_use]
    pub fn status(&self) -> Vec<(String, String)> {
        self.status
            .iter()
            .filter(|(_, item)| !item.text.is_empty())
            .map(|((extension, _), item)| (self.name_of(extension), item.text.clone()))
            .collect()
    }

    /// The providers they registered.
    #[must_use]
    pub fn providers(&self) -> Vec<ProviderInfo> {
        providers(self.all())
            .into_iter()
            .map(|(_, provider)| provider)
            .collect()
    }

    /// Everything the running extensions can do by themselves.
    #[must_use]
    pub fn actions(&self) -> Vec<Item> {
        self.all()
            .iter()
            .flat_map(|extension| self.actions_of(extension))
            .collect()
    }

    fn name_of(&self, id: &str) -> String {
        self.all()
            .iter()
            .find(|extension| extension.id == id)
            .map_or_else(|| id.to_owned(), |extension| extension.name.clone())
    }

    /// An extension's commands, menu entries and providers, as things to choose.
    fn actions_of(&self, extension: &ExtensionInfo) -> Vec<Item> {
        if !extension.is_active() {
            return Vec::new();
        }
        let id = &extension.id;
        let name = &extension.name;
        let mut items: Vec<Item> = extension
            .commands
            .iter()
            .filter(|command| command.registered)
            .map(|command| {
                run(
                    id.clone(),
                    command.id.clone(),
                    command.title.clone(),
                    name.clone(),
                    Vec::new(),
                )
            })
            .collect();
        for (shown, what) in [(&self.status, "status"), (&self.tray, "menu")] {
            items.extend(
                shown
                    .iter()
                    .filter(|((owner, _), item)| owner == id && !item.command.is_empty())
                    .map(|(_, item)| {
                        let note = [name.as_str(), what, item.note.as_str()]
                            .into_iter()
                            .filter(|part| !part.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · ");
                        run(
                            id.clone(),
                            item.command.clone(),
                            item.text.clone(),
                            note,
                            Vec::new(),
                        )
                    }),
            );
        }
        items.extend(
            extension
                .providers
                .iter()
                .filter(|provider| {
                    provider.can_control
                        && !matches!(provider.status.as_str(), "starting" | "stopping")
                })
                .map(|provider| {
                    let start = provider.status != "started";
                    let verb = if start { "Start" } else { "Stop" };
                    Item::new(
                        format!("{verb} {}", provider.name),
                        format!("{name} · {}", provider.status),
                        Choice::Run(Command::Extension(ExtCommand::Provider {
                            extension: id.clone(),
                            provider: provider.id.clone(),
                            name: provider.name.clone(),
                            start,
                        })),
                    )
                }),
        );
        for sign_in in &extension.sign_ins {
            items.extend(accounts(sign_in, name));
        }
        items
    }

    // ---- the page -----------------------------------------------------------------------------

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageKey {
        let all = self.installed.as_deref().unwrap_or_default();
        match dispatch(
            &mut self.list,
            key,
            all,
            |id, _| Command::Extension(ExtCommand::Uninstall { id }),
            None,
            own_key,
        ) {
            PageKey::Command(Command::Refresh) => {
                PageKey::Command(Command::Extension(ExtCommand::Reload))
            }
            PageKey::Ignored if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.key_about_selected(key.code)
            }
            other => other,
        }
    }

    /// The keys that need to know what the selected extension said and offers.
    fn key_about_selected(&self, code: KeyCode) -> PageKey {
        let Some(extension) = self.list.selected(self.all()) else {
            return PageKey::Ignored;
        };
        let name = &extension.name;
        match code {
            KeyCode::Enter | KeyCode::Char('i' | 'o') => PageKey::Show {
                id: format!("{VIEWER}{}", extension.id),
                name: name.clone(),
                label: "Extension",
                text: self.describe(extension),
            },
            KeyCode::Char('x' | 'e') if extension.state == ExtState::Disabled => {
                PageKey::Refused(format!("{name} is disabled: press s to enable it"))
            }
            KeyCode::Char('x') => {
                let items = self.actions_of(extension);
                if items.is_empty() {
                    PageKey::Refused(format!("{name} has nothing to run"))
                } else {
                    PageKey::Pick(Picker::new(format!("Run from {name}"), items))
                }
            }
            KeyCode::Char('e') => {
                let items = settings(extension);
                if items.is_empty() {
                    PageKey::Refused(format!("{name} has no settings"))
                } else {
                    PageKey::Pick(Picker::new(format!("Settings of {name}"), items))
                }
            }
            _ => PageKey::Ignored,
        }
    }

    /// The text of an open viewer on an extension, brought up to date. `None` when `viewer` is
    /// about something else, or the extension is gone.
    #[must_use]
    pub fn viewer_text(&self, viewer: &str) -> Option<String> {
        let id = viewer.strip_prefix(VIEWER)?;
        self.all()
            .iter()
            .find(|extension| extension.id == id)
            .map(|extension| self.describe(extension))
    }

    /// Everything there is to know about an extension.
    fn describe(&self, extension: &ExtensionInfo) -> String {
        let mut text = Text::default();
        text.pair("Name", &extension.name);
        text.pair("Id", &extension.id);
        text.pair("Version", &extension.version);
        text.pair("About", &extension.description);
        text.pair(
            "Kind",
            match extension.kind {
                Kind::JavaScript => "JavaScript",
                Kind::Wasm => "WebAssembly",
            },
        );
        text.pair("State", state_word(&extension.state));
        if let ExtState::Failed(error) = &extension.state {
            text.pair("Why", error);
        }
        text.pair("Folder", &extension.path.display().to_string());

        if !extension.commands.is_empty() {
            text.heading("Commands");
            for command in &extension.commands {
                let missing = if command.registered || !extension.is_active() {
                    ""
                } else {
                    ", not offered now"
                };
                text.line(&format!("{} ({}{missing})", command.title, command.id));
            }
        }
        if !extension.menus.is_empty() {
            text.heading("Adds to menus");
            for entry in &extension.menus {
                let place = match entry.menu.as_str() {
                    "dashboard/container" => "containers",
                    "dashboard/image" => "images",
                    other => other,
                };
                let problem = match &entry.when_error {
                    Some(error) => format!(", never shown: {error}"),
                    None if !entry.registered && extension.is_active() => {
                        ", not offered now".to_owned()
                    }
                    None => String::new(),
                };
                text.line(&format!("{} (for {place}{problem})", entry.title));
            }
        }
        if !extension.providers.is_empty() {
            text.heading("Provides");
            for provider in &extension.providers {
                text.line(&provider_line(provider));
            }
        }
        for (shown, title) in [(&self.status, "Shows"), (&self.tray, "Adds to the tray")] {
            let mut lines = shown
                .iter()
                .filter(|((owner, _), item)| *owner == extension.id && !item.text.is_empty())
                .map(|(_, item)| {
                    if item.note.is_empty() {
                        item.text.clone()
                    } else {
                        format!("{} ({})", item.text, item.note)
                    }
                })
                .peekable();
            if lines.peek().is_some() {
                text.heading(title);
                for line in lines {
                    text.line(&line);
                }
            }
        }
        if !extension.sign_ins.is_empty() {
            text.heading("Accounts");
            for sign_in in &extension.sign_ins {
                for line in account_lines(sign_in) {
                    text.line(&line);
                }
            }
        }
        if !extension.registries.is_empty() {
            text.heading("Suggests registries");
            for registry in &extension.registries {
                text.line(&format!("{} ({})", registry.name, registry.url));
            }
        }
        let mut fields = extension
            .configuration
            .iter()
            .filter(|field| !field.hidden)
            .peekable();
        if fields.peek().is_some() {
            text.heading("Settings");
            for field in fields {
                text.line(&format!("{} = {}", field.key, value_words(field)));
                if !field.description.is_empty() {
                    text.line(&format!("    {}", field.description));
                }
            }
        }
        let mut printed = self
            .log
            .iter()
            .filter(|(owner, ..)| *owner == extension.id)
            .peekable();
        if printed.peek().is_some() {
            text.heading("Printed");
            for (_, level, line) in printed {
                let mark = match level {
                    Level::Error => "error: ",
                    Level::Warning => "warning: ",
                    Level::Info | Level::Log => "",
                };
                text.line(&format!("{mark}{line}"));
            }
        }
        text.finish()
    }
}

fn put(shown: &mut BTreeMap<(String, String), Shown>, key: (String, String), item: Option<Shown>) {
    match item {
        Some(item) => drop(shown.insert(key, item)),
        None => drop(shown.remove(&key)),
    }
}

/// An item that runs an extension's command.
fn run(extension: String, command: String, title: String, note: String, args: Vec<Value>) -> Item {
    Item::new(
        title.clone(),
        note,
        Choice::Run(Command::Extension(ExtCommand::Run {
            extension,
            command,
            title,
            args,
        })),
    )
}

/// Signing in where another extension waits for it, and signing out.
fn accounts(sign_in: &SignIn, extension: &str) -> Vec<Item> {
    let (provider, label) = (&sign_in.provider, &sign_in.label);
    let note = |parts: &[&str]| {
        let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
        parts.join(" · ")
    };
    let wanted = sign_in.wanted.iter().map(|wanted| {
        Item::new(
            format!("Sign in to {label}"),
            note(&[
                extension,
                &format!("for {}", wanted.extension),
                &wanted.scopes.join(", "),
            ]),
            Choice::Run(Command::Extension(ExtCommand::SignIn {
                provider: provider.clone(),
                label: label.clone(),
                scopes: wanted.scopes.clone(),
            })),
        )
    });
    let signed_in = sign_in
        .accounts
        .iter()
        .filter(|_| sign_in.can_sign_out)
        .map(|account| {
            Item::new(
                format!("Sign {} out of {label}", account.label),
                note(&[extension, &account.scopes.join(", ")]),
                Choice::Run(Command::Extension(ExtCommand::SignOut {
                    provider: provider.clone(),
                    label: label.clone(),
                    session: account.session.clone(),
                    account: account.label.clone(),
                })),
            )
        });
    wanted.chain(signed_in).collect()
}

/// Who is signed in to a service, and which extensions wait for someone to be.
fn account_lines(sign_in: &SignIn) -> Vec<String> {
    let label = &sign_in.label;
    let scopes = |scopes: &[String]| {
        if scopes.is_empty() {
            String::new()
        } else {
            format!(" (for {})", scopes.join(", "))
        }
    };
    let mut lines: Vec<String> = sign_in
        .accounts
        .iter()
        .map(|account| format!("{label}: {}{}", account.label, scopes(&account.scopes)))
        .collect();
    lines.extend(sign_in.wanted.iter().map(|wanted| {
        format!(
            "{label}: {} wants you to sign in{}, press x",
            wanted.extension,
            scopes(&wanted.scopes)
        )
    }));
    if let Some(problem) = &sign_in.problem {
        lines.push(format!("{label}: {problem}"));
    } else if lines.is_empty() {
        lines.push(format!("{label}: nobody is signed in"));
    }
    lines
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[ExtensionInfo]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::InstallFolder),
        KeyCode::Char('p') => PageKey::Form(FormKind::InstallImage),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Char('s') => list.selected(all).map_or(PageKey::Handled, |extension| {
            PageKey::Command(Command::Extension(ExtCommand::SetEnabled {
                id: extension.id.clone(),
                enabled: extension.state == ExtState::Disabled,
            }))
        }),
        _ => PageKey::Ignored,
    }
}

/// A provider, how it stands and what it connects to, in one line.
#[must_use]
pub fn provider_line(provider: &ProviderInfo) -> String {
    let mut line = format!("{}: {}", provider.name, provider.status);
    for connection in &provider.connections {
        for part in [&connection.name, &connection.status, &connection.endpoint] {
            if !part.is_empty() {
                line.push_str(" · ");
                line.push_str(part);
            }
        }
    }
    line
}

/// A setting's value in words.
fn value_words(field: &ConfigField) -> String {
    let value = match (&field.value, setting_text(&field.value)) {
        (Value::Bool(true), _) => "on".to_owned(),
        (Value::Bool(false), _) => "off".to_owned(),
        (_, text) if text.is_empty() => "not set".to_owned(),
        (_, text) => text,
    };
    if field.modified {
        format!("{value} (changed)")
    } else {
        value
    }
}

/// An extension's settings, as things to choose: a switch flips, a choice offers its values,
/// anything else opens a form.
fn settings(extension: &ExtensionInfo) -> Vec<Item> {
    let set = |key: &str, value: Value| {
        Choice::Run(Command::Extension(ExtCommand::SetConfig {
            key: key.to_owned(),
            value,
        }))
    };
    let mut items = Vec::new();
    for field in extension
        .configuration
        .iter()
        .filter(|field| !field.hidden && extension.is_active())
    {
        let choice = if field.kind == ConfigKind::Boolean {
            set(
                &field.key,
                Value::Bool(!field.value.as_bool().unwrap_or(false)),
            )
        } else if !field.choices.is_empty() {
            let values = field
                .choices
                .iter()
                .map(|value| {
                    let now = if *value == field.value { "now" } else { "" };
                    Item::new(setting_text(value), now, set(&field.key, value.clone()))
                })
                .collect();
            Choice::More(Box::new(Picker::new(field.key.clone(), values)))
        } else if field.kind == ConfigKind::Other {
            continue;
        } else {
            Choice::Form(FormKind::ExtensionSetting {
                key: field.key.clone(),
                kind: field.kind,
                text: setting_text(&field.value),
            })
        };
        let note = [value_words(field), field.description.clone()]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        items.push(Item::new(field.key.clone(), note, choice));
        if field.modified {
            items.push(Item::new(
                format!("Reset {}", field.key),
                "put the default back",
                set(&field.key, Value::Null),
            ));
        }
    }
    items
}

/// A made-up extension with one of everything, for tests.
#[cfg(test)]
pub(crate) fn sample() -> ExtensionInfo {
    use skie_extensions::{
        Account, CommandInfo, ConnectionInfo, ImageChecker, MenuInfo, RegistrySuggestion, Wanted,
    };

    let field = |key: &str, kind, value: Value| ConfigField {
        key: key.to_owned(),
        section: "Demo".to_owned(),
        kind,
        description: String::new(),
        default: value.clone(),
        value,
        modified: false,
        choices: Vec::new(),
        minimum: None,
        maximum: None,
        hidden: false,
    };
    let menu = |menu: &str| MenuInfo {
        menu: menu.to_owned(),
        command: "demo.greet".to_owned(),
        title: "Greet it".to_owned(),
        registered: true,
        when: None,
        when_error: None,
    };
    ExtensionInfo {
        id: "acme.demo".to_owned(),
        name: "Demo".to_owned(),
        version: "1.2.3".to_owned(),
        description: "Shows what extensions can do".to_owned(),
        path: "/tmp/acme.demo".into(),
        kind: Kind::JavaScript,
        state: ExtState::Active,
        commands: vec![
            CommandInfo {
                id: "demo.greet".to_owned(),
                title: "Demo: Greet".to_owned(),
                registered: true,
            },
            CommandInfo {
                id: "demo.missing".to_owned(),
                title: "Demo: Missing".to_owned(),
                registered: false,
            },
        ],
        menus: vec![menu("dashboard/container")],
        providers: vec![ProviderInfo {
            id: "demo".to_owned(),
            name: "Demo Engine".to_owned(),
            status: "stopped".to_owned(),
            can_control: true,
            connections: vec![ConnectionInfo {
                name: "demo-machine".to_owned(),
                endpoint: "/tmp/demo.sock".to_owned(),
                status: "started".to_owned(),
            }],
        }],
        registries: vec![RegistrySuggestion {
            name: "Acme".to_owned(),
            url: "registry.acme.example".to_owned(),
        }],
        registry_logins: vec![("ghcr.io".to_owned(), "ada".to_owned())],
        registry_providers: vec!["Vault".to_owned()],
        image_checkers: vec![ImageChecker {
            id: "demo-1".to_owned(),
            label: "Demo Checks".to_owned(),
        }],
        sign_ins: vec![SignIn {
            provider: "acme.auth".to_owned(),
            label: "Acme".to_owned(),
            can_sign_out: true,
            accounts: vec![Account {
                session: "s1".to_owned(),
                label: "Ada".to_owned(),
                scopes: vec!["read".to_owned()],
            }],
            wanted: vec![Wanted {
                extension: "Scanner".to_owned(),
                scopes: vec!["write".to_owned()],
            }],
            problem: None,
        }],
        configuration: vec![
            field("demo.loud", ConfigKind::Boolean, Value::Bool(false)),
            ConfigField {
                choices: vec!["a".into(), "b".into()],
                modified: true,
                ..field("demo.mode", ConfigKind::String, "a".into())
            },
            field("demo.times", ConfigKind::Integer, 3.into()),
            ConfigField {
                hidden: true,
                ..field("demo.secret", ConfigKind::String, "xyzzy".into())
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use serde_json::{Value, json};
    use skie_extensions::{ExtState, ExtensionInfo, HostEvent, Level, SignIn};

    use super::{Extensions, account_lines, accounts, sample};
    use crate::engine::Command;
    use crate::ext_worker::ExtCommand;
    use crate::forms::FormKind;
    use crate::list::PageKey;
    use crate::picker::{Choice, Item, Picker};

    fn with(installed: Vec<ExtensionInfo>) -> Extensions {
        let mut state = Extensions::default();
        state.apply(installed);
        state
    }

    fn press(state: &mut Extensions, code: KeyCode) -> PageKey {
        state.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn letter(state: &mut Extensions, letter: char) -> PageKey {
        press(state, KeyCode::Char(letter))
    }

    fn picked(outcome: PageKey) -> Picker {
        match outcome {
            PageKey::Pick(picker) => picker,
            other => panic!("no picker: {other:?}"),
        }
    }

    fn labels(items: &[Item]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    fn command(command: ExtCommand) -> PageKey {
        PageKey::Command(Command::Extension(command))
    }

    fn message(level: Level) -> HostEvent {
        HostEvent::Message {
            extension: "acme.demo".to_owned(),
            level,
            text: "hi".to_owned(),
        }
    }

    fn status(command: &str, visible: bool) -> HostEvent {
        HostEvent::StatusBar {
            extension: "acme.demo".to_owned(),
            id: "one".to_owned(),
            text: "3 hosts".to_owned(),
            tooltip: "Counted now".to_owned(),
            command: command.to_owned(),
            visible,
        }
    }

    #[test]
    fn without_extensions_only_installing_and_reloading_work() {
        let mut state = Extensions::default();
        assert_eq!(
            letter(&mut state, 'n'),
            PageKey::Form(FormKind::InstallFolder)
        );
        assert_eq!(
            letter(&mut state, 'p'),
            PageKey::Form(FormKind::InstallImage)
        );
        assert_eq!(letter(&mut state, 'R'), command(ExtCommand::Reload));
        for key in ['x', 'e', 'i'] {
            assert_eq!(letter(&mut state, key), PageKey::Ignored, "{key}");
        }
    }

    #[test]
    fn s_flips_and_d_asks_before_uninstalling() {
        let mut state = with(vec![sample()]);
        let set = |enabled| {
            command(ExtCommand::SetEnabled {
                id: "acme.demo".to_owned(),
                enabled,
            })
        };
        assert_eq!(letter(&mut state, 's'), set(false));
        assert_eq!(letter(&mut state, 'd'), PageKey::Handled, "asks");
        assert_eq!(
            letter(&mut state, 'y'),
            command(ExtCommand::Uninstall {
                id: "acme.demo".to_owned()
            })
        );
        state.apply(vec![ExtensionInfo {
            state: ExtState::Disabled,
            ..sample()
        }]);
        assert_eq!(letter(&mut state, 's'), set(true));
        for key in ['x', 'e'] {
            assert!(
                matches!(letter(&mut state, key), PageKey::Refused(why) if why.contains("press s")),
                "{key}"
            );
        }
        state.apply(vec![ExtensionInfo {
            state: ExtState::Failed("boom".to_owned()),
            ..sample()
        }]);
        assert_eq!(letter(&mut state, 's'), set(false), "it can be silenced");
        assert!(matches!(letter(&mut state, 'x'), PageKey::Refused(_)));
    }

    #[test]
    fn x_offers_commands_items_and_providers() {
        let mut state = with(vec![sample()]);
        state.event(status("demo.greet", true));
        let picker = picked(letter(&mut state, 'x'));
        let shown = picker.visible();
        let names: Vec<&str> = shown.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(
            names,
            [
                "Demo: Greet",
                "3 hosts",
                "Start Demo Engine",
                "Sign in to Acme",
                "Sign Ada out of Acme"
            ],
            "not the command it never registered"
        );
        assert_eq!(
            labels(&state.actions()),
            names,
            "the palette offers the same"
        );

        // What is only shown cannot be run, and what it hid or stopped showing is gone.
        state.event(status("", true));
        assert_eq!(state.actions().len(), 4);
        assert_eq!(state.status(), [("Demo".to_owned(), "3 hosts".to_owned())]);
        state.event(status("", false));
        assert!(state.status().is_empty());
        state.event(status("", true));
        state.event(HostEvent::Stopped {
            extension: "acme.demo".to_owned(),
        });
        assert!(state.status().is_empty());
    }

    #[test]
    fn signing_in_and_out_say_who_and_what_for() {
        let demo = sample();
        let state = with(vec![demo.clone()]);
        let find = |label: &str| {
            state
                .actions()
                .into_iter()
                .find(|item| item.label == label)
                .unwrap_or_else(|| panic!("no {label}"))
        };
        let sign_in = find("Sign in to Acme");
        assert_eq!(sign_in.note, "Demo · for Scanner · write");
        assert_eq!(
            sign_in.choice,
            Choice::Run(Command::Extension(ExtCommand::SignIn {
                provider: "acme.auth".to_owned(),
                label: "Acme".to_owned(),
                scopes: vec!["write".to_owned()],
            }))
        );
        assert_eq!(
            find("Sign Ada out of Acme").choice,
            Choice::Run(Command::Extension(ExtCommand::SignOut {
                provider: "acme.auth".to_owned(),
                label: "Acme".to_owned(),
                session: "s1".to_owned(),
                account: "Ada".to_owned(),
            }))
        );

        // Not every extension can end a session, and some cannot even say who is signed in.
        let [acme] = demo.sign_ins.as_slice() else {
            panic!("{:?}", demo.sign_ins);
        };
        let fixed = SignIn {
            can_sign_out: false,
            wanted: Vec::new(),
            ..acme.clone()
        };
        assert!(accounts(&fixed, "Demo").is_empty());
        let unknown = SignIn {
            accounts: Vec::new(),
            ..fixed
        };
        assert_eq!(account_lines(&unknown), ["Acme: nobody is signed in"]);
        let broken = SignIn {
            problem: Some("backend down".to_owned()),
            ..unknown
        };
        assert_eq!(account_lines(&broken), ["Acme: backend down"]);
    }

    #[test]
    fn settings_flip_choose_or_ask() {
        let mut state = with(vec![sample()]);
        let picker = picked(letter(&mut state, 'e'));
        let items = picker.visible();
        let find = |label: &str| {
            items
                .iter()
                .find(|item| item.label == label)
                .unwrap_or_else(|| panic!("no {label}"))
        };
        assert_eq!(items.len(), 4, "the hidden one is not offered");
        let set = |key: &str, value: Value| {
            Choice::Run(Command::Extension(ExtCommand::SetConfig {
                key: key.to_owned(),
                value,
            }))
        };
        assert_eq!(find("demo.loud").choice, set("demo.loud", json!(true)));
        assert_eq!(find("demo.mode").note, "a (changed)");
        match &find("demo.mode").choice {
            Choice::More(values) => assert_eq!(
                values
                    .visible()
                    .iter()
                    .map(|item| (item.label.as_str(), item.choice.clone()))
                    .collect::<Vec<_>>(),
                [
                    ("a", set("demo.mode", json!("a"))),
                    ("b", set("demo.mode", json!("b"))),
                ]
            ),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            find("Reset demo.mode").choice,
            set("demo.mode", Value::Null)
        );
        assert!(matches!(
            &find("demo.times").choice,
            Choice::Form(FormKind::ExtensionSetting { text, .. }) if text == "3"
        ));
    }

    #[test]
    fn the_details_name_everything_but_hidden_settings() {
        let mut state = with(vec![sample()]);
        state.event(message(Level::Warning));
        state.event(status("", true));
        let text = match press(&mut state, KeyCode::Enter) {
            PageKey::Show { id, text, .. } => {
                assert_eq!(state.viewer_text(&id), Some(text.clone()));
                text
            }
            other => panic!("{other:?}"),
        };
        for part in [
            "Demo: Greet (demo.greet)",
            "Demo: Missing (demo.missing, not offered now)",
            "Greet it (for containers)",
            "Demo Engine: stopped · demo-machine · started · /tmp/demo.sock",
            "3 hosts (Counted now)",
            "Acme (registry.acme.example)",
            "Acme: Ada (for read)",
            "Acme: Scanner wants you to sign in (for write), press x",
            "demo.mode = a (changed)",
            "demo.loud = off",
            "warning: hi",
        ] {
            assert!(text.contains(part), "{part} is missing from:\n{text}");
        }
        assert!(!text.contains("secret"));
        assert_eq!(state.viewer_text("extension:gone"), None);
        assert_eq!(state.viewer_text("pod/web"), None);
    }

    #[test]
    fn messages_are_told_and_kept_and_the_log_has_an_end() {
        let mut state = with(vec![sample()]);
        assert_eq!(
            state.event(message(Level::Info)),
            Some(Ok("acme.demo: hi".to_owned()))
        );
        assert_eq!(
            state.event(message(Level::Error)),
            Some(Err("acme.demo: hi".to_owned()))
        );
        for number in 0..600 {
            let printed = state.event(HostEvent::Log {
                extension: "acme.demo".to_owned(),
                level: Level::Log,
                text: format!("line {number}"),
            });
            assert_eq!(printed, None, "printing disturbs nobody");
        }
        assert_eq!(state.log.len(), 500);
    }

    #[test]
    fn menus_get_what_they_are_about() {
        let state = with(vec![sample()]);
        let about = json!({ "Id": "abc", "State": "running" });
        assert_eq!(
            state
                .entries_for("dashboard/container", &about)
                .into_iter()
                .map(|item| item.choice)
                .collect::<Vec<_>>(),
            [Choice::Run(Command::Extension(ExtCommand::Run {
                extension: "acme.demo".to_owned(),
                command: "demo.greet".to_owned(),
                title: "Greet it".to_owned(),
                args: vec![about.clone()],
            }))]
        );
        assert!(state.entries_for("dashboard/image", &about).is_empty());
    }
}
