//! Podman on other machines, over SSH: the Connections page, and the login card that every page
//! shows while the chosen engine needs a password, a passphrase or trust in its server.
//!
//! The saved engines are shared with the terminal app. (Networks are joined in `connections.rs`.)

use std::path::PathBuf;

use gpui::{
    App, ClickEvent, Context, Div, Entity, FontWeight, IntoElement, Render, Subscription, Window,
    div, prelude::*, px,
};
use gpui_component::{
    checkbox::Checkbox,
    input::{InputEvent, InputState},
};
use skie_podman::{Remote, RemoteEngines, SshAuth, SshConnection, SshProblem, expand_home};

use crate::{
    engine::{Answer, Connection, Engine},
    images::field,
    theme,
    ui::{Kind, badge, button, card, page},
};

/// The file with the saved engines. Every test app has its own, next to its settings.
fn path(cx: &App) -> Option<PathBuf> {
    #[cfg(test)]
    return crate::settings::file(cx).map(|file| file.with_extension("engines"));
    #[cfg(not(test))]
    {
        let _ = cx;
        RemoteEngines::default_path()
    }
}

/// The engine to start with, if one was chosen for that.
pub fn startup(cx: &App) -> Option<SshConnection> {
    // The page says what is wrong with the file.
    let engines = RemoteEngines::load(&path(cx)?).ok()?;
    engines.default_connection().cloned()
}

/// Ready to log in to `connection`.
pub fn login(connection: SshConnection, cx: &App) -> Remote {
    #[cfg(test)]
    let programs = skie_podman::Programs {
        // Missing unless the test puts a stand-in there, so none runs the real one.
        ssh: path(cx).unwrap_or_default().with_extension("ssh"),
        askpass: PathBuf::from("/nonexistent"),
    };
    #[cfg(not(test))]
    let programs = {
        let _ = cx;
        skie_podman::Programs::system()
    };
    Remote::new(connection, crate::keychain::ssh_secrets(), programs)
}

// ---------------------------------------------------------------------------------------------
// Logging in
// ---------------------------------------------------------------------------------------------

/// What the user has to do before the chosen SSH engine can be used.
pub struct LoginView {
    engine: Entity<Engine>,
    pub(crate) secret: Entity<InputState>,
    pub(crate) remember: bool,
    _subs: [Subscription; 2],
}

impl LoginView {
    pub fn new(engine: Entity<Engine>, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let secret = cx.new(|cx| InputState::new(window, cx).masked(true));
        Self {
            _subs: [
                cx.observe(&engine, |_, _, cx| cx.notify()),
                cx.subscribe_in(&secret, window, |this, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                }),
            ],
            engine,
            secret,
            remember: false,
        }
    }

    pub(crate) fn submit(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        // As typed: spaces can be part of a password.
        let secret = self.secret.read(cx).value().to_string();
        if secret.is_empty() {
            return;
        }
        self.secret
            .update(cx, |input, cx| input.set_value("", window, cx));
        let remember = self.remember;
        self.answer(Answer::Secret { secret, remember }, cx);
    }

    fn answer(&self, answer: Answer, cx: &mut Context<'_, Self>) {
        self.engine.update(cx, |e, cx| e.answer_remote(answer, cx));
    }

    fn secret_form(&self, wanted: &'static str, cx: &Context<'_, Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(field(
                wanted,
                "Skie gives it to OpenSSH for this server, and to nothing else.",
                &self.secret,
            ))
            .child(
                Checkbox::new("ssh-remember")
                    .label("Remember it in the system keychain")
                    .checked(self.remember)
                    .on_click(cx.listener(|this, on, _, cx| {
                        this.remember = *on;
                        cx.notify();
                    })),
            )
            .child(div().flex().child(
                button("ssh-connect", "Connect", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx)),
                ),
            ))
    }

    fn trust_form(fingerprint: &str, cx: &Context<'_, Self>) -> Div {
        let trusted = fingerprint.to_owned();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .debug_selector(|| "ssh-fingerprint".to_owned())
                    .font_family(crate::ui::MONO)
                    .text_sm()
                    .child(fingerprint.to_owned()),
            )
            .child(dim(
                "Compare it with what the server itself, or whoever runs it, says. On the server: ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub",
            ))
            .child(
                div().flex().child(
                    button("ssh-trust", "Trust and connect", Kind::Primary, false).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.answer(Answer::Trust(trusted.clone()), cx);
                        }),
                    ),
                ),
            )
    }
}

impl Render for LoginView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let engine = self.engine.read(cx);
        let (Connection::Ssh(problem), Some(remote)) = (&engine.connection, engine.remote()) else {
            return div();
        };
        let (title, text) = match problem {
            SshProblem::UnknownHost { .. } => (
                "New server".to_owned(),
                format!(
                    "OpenSSH has not connected to {} before. Is this its key?",
                    remote.host
                ),
            ),
            problem => (
                format!("Not connected to {}", remote.name),
                sentence(&problem.to_string()),
            ),
        };
        let body = if let SshProblem::UnknownHost { fingerprint, .. } = problem {
            Self::trust_form(fingerprint, cx)
        } else if let Some(wanted) = problem.wanted_secret() {
            self.secret_form(wanted, cx)
        } else {
            div().flex().child(
                button("ssh-retry", "Try again", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.answer(Answer::Retry, cx)),
                ),
            )
        };
        card()
            .debug_selector(|| "ssh-login".to_owned())
            // No narrower: gpui works out how high wrapped text is for the full width.
            .w_full()
            .gap_3()
            .border_color(theme::amber())
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(dim(remote.display_url()))
            .child(div().text_sm().child(text))
            .child(body)
    }
}

/// `text` with a capital letter and a full stop.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let mut out: String = letters
        .next()
        .into_iter()
        .flat_map(char::to_uppercase)
        .chain(letters)
        .collect();
    if !out.ends_with(['.', '!', '?', ')']) {
        out.push('.');
    }
    out
}

fn dim(text: impl Into<String>) -> Div {
    div()
        .text_xs()
        .text_color(theme::text_dim())
        .child(text.into())
}

// ---------------------------------------------------------------------------------------------
// The Connections page
// ---------------------------------------------------------------------------------------------

/// The form for an engine. `previous` is the name it was saved under.
struct Form {
    previous: Option<String>,
    auth: SshAuth,
    allow_changes: bool,
}

pub struct RemotesView {
    engine: Entity<Engine>,
    login: Entity<LoginView>,
    pub(crate) saved: RemoteEngines,
    form: Option<Form>,
    pub(crate) name: Entity<InputState>,
    pub(crate) host: Entity<InputState>,
    pub(crate) user: Entity<InputState>,
    pub(crate) port: Entity<InputState>,
    pub(crate) key_file: Entity<InputState>,
    pub(crate) error: Option<String>,
    confirm_remove: Option<String>,
    _sub: Subscription,
}

impl RemotesView {
    pub fn new(
        engine: Entity<Engine>,
        login: Entity<LoginView>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let mut input =
            |hint: &'static str| cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let mut this = Self {
            name: input("e.g. build server"),
            host: input("e.g. server.example.com"),
            user: input("e.g. podman"),
            port: input("22"),
            key_file: input("Empty: the SSH agent and default keys"),
            _sub: cx.observe(&engine, |_, _, cx| cx.notify()),
            engine,
            login,
            saved: RemoteEngines::default(),
            form: None,
            error: None,
            confirm_remove: None,
        };
        this.reload(cx);
        this
    }

    /// Reads the file again: the terminal app may have changed it.
    pub fn reload(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(path) = path(cx) {
            match RemoteEngines::load(&path) {
                Ok(saved) => {
                    self.saved = saved;
                    self.error = None;
                }
                Err(e) => self.error = Some(format!("Could not read {}: {e}", path.display())),
            }
        }
        cx.notify();
    }

    /// Changes the file. `false` if that did not work; the page then says why.
    fn update(
        &mut self,
        cx: &mut Context<'_, Self>,
        change: impl FnOnce(&mut RemoteEngines) -> std::io::Result<()>,
    ) -> bool {
        let result = path(cx)
            .ok_or_else(|| "there is no home folder to keep it in".to_owned())
            .and_then(|path| RemoteEngines::update(&path, change).map_err(|e| e.to_string()));
        cx.notify();
        match result {
            Ok(saved) => {
                self.saved = saved;
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(format!("That could not be saved: {e}"));
                false
            }
        }
    }

    pub(crate) fn open_form(
        &mut self,
        existing: Option<&SshConnection>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let text = |get: fn(&SshConnection) -> String| existing.map(get).unwrap_or_default();
        for (input, value) in [
            (&self.name, text(|e| e.name.clone())),
            (&self.host, text(|e| e.host.clone())),
            (&self.user, text(|e| e.user.clone())),
            (
                &self.port,
                existing.map_or_else(|| "22".to_owned(), |e| e.port.to_string()),
            ),
            (
                &self.key_file,
                text(|e| {
                    e.identity_file
                        .as_ref()
                        .map_or_else(String::new, |file| file.display().to_string())
                }),
            ),
        ] {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        self.form = Some(Form {
            previous: existing.map(|e| e.name.clone()),
            auth: existing.map_or(SshAuth::Key, |e| e.auth),
            allow_changes: existing.is_some_and(|e| !e.read_only),
        });
        self.error = None;
        self.confirm_remove = None;
        cx.notify();
    }

    pub(crate) fn set_login(&mut self, auth: SshAuth, cx: &mut Context<'_, Self>) {
        if let Some(form) = &mut self.form {
            form.auth = auth;
        }
        cx.notify();
    }

    /// The engine as typed.
    fn typed(&self, form: &Form, cx: &App) -> Result<SshConnection, String> {
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let port = read(&self.port);
        let connection = SshConnection {
            name: read(&self.name),
            host: read(&self.host),
            user: read(&self.user),
            port: port
                .parse()
                .map_err(|_err| "The port must be a number from 1 to 65535".to_owned())?,
            auth: form.auth,
            identity_file: Some(read(&self.key_file))
                .filter(|file| form.auth == SshAuth::Key && !file.is_empty())
                .map(|file| expand_home(&file)),
            read_only: !form.allow_changes,
        };
        connection.validate().map_err(|e| e.to_string())?;
        Ok(connection)
    }

    pub(crate) fn save(&mut self, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.form else {
            return;
        };
        let previous = form.previous.clone();
        let connection = match self.typed(form, cx) {
            Ok(connection) => connection,
            Err(e) => {
                self.error = Some(e);
                return cx.notify();
            }
        };
        let before = previous.as_deref().and_then(|name| self.saved.get(name));
        let before = before.cloned();
        let saved = self.update(cx, |engines| {
            engines.replace(previous.as_deref(), connection.clone())
        });
        if saved {
            self.form = None;
            self.forget_secret_of(before, cx);
            self.engine
                .update(cx, |e, cx| e.use_remote(Some(connection), cx));
        }
    }

    fn remove(&mut self, name: &str, cx: &mut Context<'_, Self>) {
        self.confirm_remove = None;
        let before = self.saved.get(name).cloned();
        let removed = self.update(cx, |engines| {
            engines.remove(name);
            Ok(())
        });
        if removed {
            self.forget_secret_of(before, cx);
            if self.active(cx).as_deref() == Some(name) {
                self.engine.update(cx, |e, cx| e.use_remote(None, cx));
            }
        }
    }

    /// Takes the saved password or passphrase of an engine that is gone, or logs in differently
    /// now, out of the keychain, unless another engine uses the same.
    fn forget_secret_of(&self, before: Option<SshConnection>, cx: &Context<'_, Self>) {
        let Some(account) = before.map(|before| before.keychain_account()) else {
            return;
        };
        let still_used = self
            .saved
            .connections()
            .iter()
            .any(|engine| engine.keychain_account() == account);
        if !still_used {
            let secrets = crate::keychain::ssh_secrets();
            cx.background_executor()
                // Nothing saved is the usual case, and as good.
                .spawn(async move { drop(secrets.delete(&account)) })
                .detach();
        }
    }

    fn set_startup(&mut self, name: Option<&str>, cx: &mut Context<'_, Self>) {
        self.update(cx, |engines| {
            engines.set_default(name).map_err(std::io::Error::other)
        });
    }

    fn active(&self, cx: &App) -> Option<String> {
        self.engine.read(cx).remote().map(|e| e.name.clone())
    }

    fn form_view(&self, form: &Form, cx: &Context<'_, Self>) -> Div {
        let login = |auth: SshAuth, id: &'static str, label: &'static str| {
            let kind = if form.auth == auth {
                Kind::Primary
            } else {
                Kind::Subtle
            };
            button(id, label, kind, false)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_login(auth, cx)))
        };
        card()
            .max_w(px(640.))
            .gap_4()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(
                form.previous.as_ref().map_or_else(
                    || "Add an SSH engine".to_owned(),
                    |name| format!("Edit “{name}”"),
                ),
            ))
            .child(field("Name", "What Skie calls it.", &self.name))
            .child(field(
                "Host",
                "Its name or address, or a Host from ~/.ssh/config.",
                &self.host,
            ))
            .child(field(
                "User",
                "Who to log in as. Skie sees this user's containers.",
                &self.user,
            ))
            .child(field("Port", "The SSH server's port.", &self.port))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Log in with"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(login(SshAuth::Key, "ssh-auth-key", "Key"))
                            .child(login(SshAuth::Password, "ssh-auth-password", "Password")),
                    ),
            )
            .child(match form.auth {
                SshAuth::Key => div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(field(
                        "Key file",
                        "Skie asks for its passphrase if it has one.",
                        &self.key_file,
                    ))
                    .child(div().flex().child(self.choose_key(cx))),
                SshAuth::Password => dim("Skie asks for it when it connects."),
            })
            .child(
                Checkbox::new("ssh-changes")
                    .label("Allow changes: start, stop, create, remove and shells")
                    .checked(form.allow_changes)
                    .on_click(cx.listener(|this, on, _, cx| {
                        if let Some(form) = &mut this.form {
                            form.allow_changes = *on;
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("ssh-save", "Save and connect", Kind::Primary, false)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
                    )
                    .child(
                        button("ssh-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.form = None;
                                this.error = None;
                                cx.notify();
                            },
                        )),
                    ),
            )
    }

    fn choose_key(&self, cx: &Context<'_, Self>) -> impl IntoElement {
        let input = self.key_file.clone();
        button("ssh-choose-key", "Choose…", Kind::Subtle, false).on_click(cx.listener(
            move |_, _: &ClickEvent, window, cx| {
                let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Choose".into()),
                });
                let input = input.clone();
                cx.spawn_in(window, async move |_, cx| {
                    if let Ok(Ok(Some(paths))) = chosen.await
                        && let Some(path) = paths.into_iter().next()
                    {
                        input
                            .update_in(cx, |s, window, cx| {
                                s.set_value(path.display().to_string(), window, cx);
                            })
                            .ok();
                    }
                })
                .detach();
            },
        ))
    }

    /// One engine: `saved` is `None` for the one on this computer.
    fn engine_card(&self, saved: Option<&SshConnection>, cx: &Context<'_, Self>) -> Div {
        let engine = self.engine.read(cx);
        let active = engine.remote().map(|e| e.name.as_str()) == saved.map(|e| e.name.as_str());
        let id = saved.map_or_else(|| "local".to_owned(), |e| e.name.clone());
        let startup = self.saved.default_name() == saved.map(|e| e.name.as_str());
        let state = active.then(|| match &engine.connection {
            Connection::Running => badge("Connected", theme::green()),
            Connection::Connecting => badge("Connecting…", theme::amber()),
            Connection::Ssh(problem) if problem.needs_user() => badge("Needs you", theme::amber()),
            _ => badge("Not connected", theme::red()),
        });
        let name = saved.map(|e| e.name.clone());
        let heading = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.unwrap_or_else(|| "This computer".to_owned())),
            )
            .children(state)
            .children(startup.then(|| badge("At startup", theme::accent_text())))
            .children(
                saved
                    .filter(|e| e.read_only)
                    .map(|_| badge("Read-only", theme::gray())),
            );
        let about = saved.map_or_else(
            || "The Podman machine, or Podman itself on Linux.".to_owned(),
            |e| {
                let login = match (e.auth, &e.identity_file) {
                    (SshAuth::Password, _) => "password".to_owned(),
                    (SshAuth::Key, Some(file)) => format!("key {}", file.display()),
                    (SshAuth::Key, None) => "SSH agent or default key".to_owned(),
                };
                format!("{} · {login}", e.display_url())
            },
        );
        card().child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .min_w_0()
                        .child(heading)
                        .child(dim(about)),
                )
                .child(self.actions(&id, saved, active, startup, cx)),
        )
    }

    fn actions(
        &self,
        id: &str,
        saved: Option<&SshConnection>,
        active: bool,
        startup: bool,
        cx: &Context<'_, Self>,
    ) -> Div {
        let row = div().flex().flex_none().items_center().gap_2();
        let name = saved.map(|e| e.name.clone());
        if name.is_some() && self.confirm_remove == name {
            let gone = id.to_owned();
            return row
                .child(dim("Forget this engine? Nothing on it changes.").text_color(theme::red()))
                .child(
                    button("ssh-remove-confirm", "Remove", Kind::Danger, false).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.remove(&gone, cx)),
                    ),
                )
                .child(
                    button("ssh-remove-cancel", "Cancel", Kind::Subtle, false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.confirm_remove = None;
                            cx.notify();
                        }),
                    ),
                );
        }
        let (usable, at_startup) = (saved.cloned(), name.clone());
        row.children((!active).then(|| {
            button(format!("ssh-use-{id}"), "Use", Kind::Primary, false).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    let usable = usable.clone();
                    this.engine.update(cx, |e, cx| e.use_remote(usable, cx));
                },
            ))
        }))
        .children((!startup).then(|| {
            button(
                format!("ssh-startup-{id}"),
                "Use at startup",
                Kind::Subtle,
                false,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_startup(at_startup.as_deref(), cx);
            }))
        }))
        .children(saved.cloned().map(|e| {
            button(format!("ssh-edit-{id}"), "Edit", Kind::Subtle, false).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| this.open_form(Some(&e), window, cx),
            ))
        }))
        .children(name.map(|name| {
            button(format!("ssh-remove-{id}"), "Remove", Kind::Danger, false).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.confirm_remove = Some(name.clone());
                    cx.notify();
                },
            ))
        }))
    }
}

impl Render for RemotesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let needs_login = matches!(self.engine.read(cx).connection, Connection::Ssh(_));
        let body = div()
            .id("connections-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap_3()
            .children(self.error.clone().map(|e| {
                div()
                    .debug_selector(|| "ssh-error".to_owned())
                    .text_sm()
                    .text_color(theme::red())
                    .child(e)
            }))
            .children(self.form.as_ref().map(|form| self.form_view(form, cx)))
            .children(
                (needs_login && self.form.is_none())
                    .then(|| div().flex_none().w_full().child(self.login.clone())),
            )
            .child(self.engine_card(None, cx))
            .children(
                self.saved
                    .connections()
                    .iter()
                    .map(|saved| self.engine_card(Some(saved), cx)),
            );
        page(
            "Connections",
            Some("Podman on this computer, or on another one over SSH".to_owned()),
            button("ssh-add", "Add SSH engine", Kind::Primary, false).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.open_form(None, window, cx)),
            ),
            body,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::sentence;

    #[test]
    fn a_problem_reads_as_a_sentence() {
        assert_eq!(sentence("the key is wrong"), "The key is wrong.");
        assert_eq!(sentence("élan (a: b)"), "Élan (a: b)");
        assert_eq!(sentence(""), ".");
    }
}
