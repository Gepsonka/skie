//! GPUI-side model for the extension host: installed extensions, toast notices, status bar items.

use std::{collections::BTreeMap, path::PathBuf, sync::mpsc::Receiver, time::Duration};

use gpui::{Context, Task};
use serde_json::Value;
use skie_extensions::{
    Account, EngineProvider, ExtensionHost, ExtensionInfo, HostEvent, Level, MenuInfo,
    ProviderInfo, RegistryLogins, SuggestedRegistry, default_extensions_dir,
    when::Context as WhenContext,
};

#[derive(Clone, Debug)]
pub struct Notice {
    pub id: u64,
    pub level: Level,
    pub text: String,
}

/// A visible status bar item created by an extension.
#[derive(Clone, Debug)]
pub struct StatusItem {
    pub text: String,
    pub tooltip: String,
    /// Command (of the same extension) to run on click; may be empty.
    pub command: String,
}

/// A system tray menu entry registered by an extension (`tray.registerMenuItem`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayItem {
    pub label: String,
    pub enabled: bool,
    /// `Some` makes it a check item.
    pub checked: Option<bool>,
    /// Command (of the same extension) to run on click.
    pub command: String,
}

pub struct Extensions {
    host: ExtensionHost,
    pub dir: PathBuf,
    pub list: Vec<ExtensionInfo>,
    pub notices: Vec<Notice>,
    /// `(extension, item id)` -> item, for visible status bar items.
    pub status_items: BTreeMap<(String, String), StatusItem>,
    /// `(extension, item id)` -> entry, for visible tray menu items.
    pub tray_items: BTreeMap<(String, String), TrayItem>,
    pub logs: Vec<(String, Level, String)>,
    /// Set while an install or uninstall is running (shown on the Extensions page).
    pub busy: Option<String>,
    next_notice: u64,
    _events: Task<()>,
}

impl Extensions {
    pub fn new(engine: EngineProvider, cx: &Context<'_, Self>) -> Self {
        let dir = default_extensions_dir();
        let (host, events) = ExtensionHost::start(dir.clone(), engine);
        let task = Self::drain_events(events, cx);
        Self {
            host,
            dir,
            list: Vec::new(),
            notices: Vec::new(),
            status_items: BTreeMap::new(),
            tray_items: BTreeMap::new(),
            logs: Vec::new(),
            busy: None,
            next_notice: 0,
            _events: task,
        }
    }

    /// A handle for work that waits for an extension, on a background thread.
    pub fn host(&self) -> ExtensionHost {
        self.host.clone()
    }

    /// The registry logins that extensions provide.
    pub fn registry_logins(&self) -> RegistryLogins {
        self.host.registry_logins()
    }

    /// Registries the active extensions suggest, sorted by name, without duplicate hosts.
    pub fn suggested_registries(&self) -> Vec<SuggestedRegistry> {
        skie_extensions::suggested_registries(&self.list)
    }

    /// Polls the host's event channel; cheap (a non-blocking `try_recv` every 150 ms).
    fn drain_events(events: Receiver<HostEvent>, cx: &Context<'_, Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                let mut batch = Vec::new();
                while let Ok(ev) = events.try_recv() {
                    batch.push(ev);
                }
                if !batch.is_empty() && this.update(cx, |this, cx| this.handle(batch, cx)).is_err()
                {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
        })
    }

    fn handle(&mut self, events: Vec<HostEvent>, cx: &mut Context<'_, Self>) {
        let mut changed = false;
        for ev in events {
            match ev {
                HostEvent::Message {
                    extension,
                    level,
                    text,
                } => {
                    self.notify(level, format!("{extension}: {text}"));
                }
                HostEvent::Log {
                    extension,
                    level,
                    text,
                } => {
                    self.logs.push((extension, level, text));
                    if self.logs.len() > 500 {
                        self.logs.remove(0);
                    }
                }
                HostEvent::StatusBar {
                    extension,
                    id,
                    text,
                    tooltip,
                    command,
                    visible,
                } => {
                    if visible {
                        self.status_items.insert(
                            (extension, id),
                            StatusItem {
                                text,
                                tooltip,
                                command,
                            },
                        );
                    } else {
                        self.status_items.remove(&(extension, id));
                    }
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
                    if visible {
                        self.tray_items.insert(
                            (extension, id),
                            TrayItem {
                                label,
                                enabled,
                                checked,
                                command,
                            },
                        );
                    } else {
                        self.tray_items.remove(&(extension, id));
                    }
                }
                HostEvent::Stopped { extension } => {
                    self.status_items.retain(|(ext, _), _| *ext != extension);
                    self.tray_items.retain(|(ext, _), _| *ext != extension);
                }
                HostEvent::OpenExternal { uri } => cx.open_url(&uri),
                HostEvent::Changed => changed = true,
            }
        }
        if changed {
            self.refresh_list(cx);
        }
        cx.notify();
    }

    pub fn notify(&mut self, level: Level, text: String) {
        self.next_notice += 1;
        self.notices.push(Notice {
            id: self.next_notice,
            level,
            text,
        });
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<'_, Self>) {
        self.notices.retain(|n| n.id != id);
        cx.notify();
    }

    pub fn refresh_list(&mut self, cx: &mut Context<'_, Self>) {
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            let list = cx
                .background_executor()
                .spawn(async move { host.list() })
                .await;
            this.update(cx, |this, cx| {
                this.list = list;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        let host = self.host.clone();
        self.status_items.clear();
        self.tray_items.clear();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move { host.reload() })
                .await;
            this.update(cx, Self::refresh_list).ok();
        })
        .detach();
    }

    /// Runs `work` against the host on a background thread, then reports failures as a toast.
    fn run<T: Send + 'static>(
        &mut self,
        label: String,
        busy: Option<String>,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(ExtensionHost) -> Result<T, String> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<'_, Self>) + 'static,
    ) {
        let host = self.host.clone();
        if busy.is_some() {
            self.busy = busy;
            cx.notify();
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { work(host) })
                .await;
            this.update(cx, |this, cx| {
                this.busy = None;
                match result {
                    Ok(v) => done(this, v, cx),
                    Err(e) => this.notify(Level::Error, format!("{label}: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn run_command(&mut self, extension: String, command: String, cx: &mut Context<'_, Self>) {
        self.run_command_with(extension, command, Vec::new(), cx);
    }

    /// Runs the command of a tray item the user clicked. Disabled or unknown items do nothing.
    pub fn run_tray_item(&mut self, extension: &str, id: &str, cx: &mut Context<'_, Self>) {
        let command = self
            .tray_items
            .get(&(extension.to_owned(), id.to_owned()))
            .filter(|item| item.enabled)
            .map(|item| item.command.clone());
        if let Some(command) = command {
            self.run_command(extension.to_owned(), command, cx);
        }
    }

    /// Runs a command with arguments (menu items pass the container or image they were used on).
    pub fn run_command_with(
        &mut self,
        extension: String,
        command: String,
        args: Vec<Value>,
        cx: &mut Context<'_, Self>,
    ) {
        let label = format!("{extension}: {command} failed");
        self.run(
            label,
            None,
            cx,
            move |host| host.execute_with(&extension, &command, args),
            |_, (), _| {},
        );
    }

    pub fn set_enabled(&mut self, id: String, enabled: bool, cx: &mut Context<'_, Self>) {
        let label = format!(
            "{id}: could not {}",
            if enabled { "enable" } else { "disable" }
        );
        self.run(
            label,
            None,
            cx,
            move |host| host.set_enabled(&id, enabled),
            |this, (), cx| this.refresh_list(cx),
        );
    }

    pub fn install_folder(&mut self, path: PathBuf, cx: &mut Context<'_, Self>) {
        let busy = format!("Installing {}…", path.display());
        self.run(
            "Install failed".into(),
            Some(busy),
            cx,
            move |host| host.install_folder(&path),
            |this, id, cx| {
                this.notify(Level::Info, format!("Installed {id}"));
                this.refresh_list(cx);
            },
        );
    }

    /// Pulls an OCI image and installs the extension it carries.
    pub fn install_image(&mut self, reference: String, cx: &mut Context<'_, Self>) {
        let busy = format!("Pulling {reference}…");
        self.run(
            "Install failed".into(),
            Some(busy),
            cx,
            move |host| host.install_oci(&reference),
            |this, id, cx| {
                this.notify(Level::Info, format!("Installed {id}"));
                this.refresh_list(cx);
            },
        );
    }

    pub fn uninstall(&mut self, id: String, cx: &mut Context<'_, Self>) {
        let busy = format!("Uninstalling {id}…");
        let label = format!("{id}: uninstall failed");
        self.run(
            label,
            Some(busy),
            cx,
            {
                let id = id.clone();
                move |host| host.uninstall(&id)
            },
            move |this, (), cx| {
                this.notify(Level::Info, format!("Uninstalled {id}"));
                this.refresh_list(cx);
            },
        );
    }

    /// Signs in to `label` through the extension that provides it.
    pub fn sign_in(
        &mut self,
        provider: String,
        label: String,
        scopes: Vec<String>,
        cx: &mut Context<'_, Self>,
    ) {
        self.run(
            format!("Could not sign in to {label}"),
            None,
            cx,
            move |host| host.sign_in(&provider, &scopes),
            move |this, done, cx| {
                let text = if done {
                    format!("Signed in to {label}")
                } else {
                    format!("{label} has not finished signing you in yet")
                };
                this.notify(Level::Info, text);
                this.refresh_list(cx);
            },
        );
    }

    /// Ends the session of `account` with `label`.
    pub fn sign_out(
        &mut self,
        provider: String,
        label: String,
        account: Account,
        cx: &mut Context<'_, Self>,
    ) {
        let who = account.label;
        self.run(
            format!("Could not sign {who} out of {label}"),
            None,
            cx,
            move |host| host.sign_out(&provider, &account.session),
            move |this, done, cx| {
                let text = if done {
                    format!("Signed {who} out of {label}")
                } else {
                    format!("{label} has not finished signing {who} out yet")
                };
                this.notify(Level::Info, text);
                this.refresh_list(cx);
            },
        );
    }

    /// Saves a configuration value (`Value::Null` resets it to the default).
    pub fn set_config(&mut self, key: String, value: Value, cx: &mut Context<'_, Self>) {
        let label = format!("Could not save {key}");
        self.run(
            label,
            None,
            cx,
            move |host| host.set_config(&key, value),
            |this, (), cx| this.refresh_list(cx),
        );
    }

    pub fn provider_lifecycle(
        &mut self,
        extension: String,
        provider: String,
        action: &'static str,
        cx: &mut Context<'_, Self>,
    ) {
        let label = format!("{provider}: {action} failed");
        self.run(
            label,
            None,
            cx,
            move |host| host.provider_lifecycle(&extension, &provider, action),
            |_, (), _| {},
        );
    }

    /// Menu entries contributed to `menu` by running extensions: `(extension id, entry)`.
    ///
    /// `context` describes the row the entries would act on (see
    /// `skie_extensions::when::menu_context`); entries whose `when` clause does not hold for it
    /// are left out.
    pub fn menu_items(&self, menu: &str, context: &WhenContext) -> Vec<(String, MenuInfo)> {
        skie_extensions::menu_items(&self.list, menu, context)
    }

    /// Providers registered by running extensions: `(extension id, provider)`.
    pub fn providers(&self) -> Vec<(String, ProviderInfo)> {
        skie_extensions::providers(&self.list)
    }
}
