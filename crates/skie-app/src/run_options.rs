//! The "More options" part of the run form: identity, name resolution and security.

use gpui::{ClickEvent, Context, Div, Entity, Window, div, prelude::*, px};
use gpui_component::input::InputState;
use skie_podman::{RunSpec, Security};

use crate::{
    app::Skie,
    forms,
    images::{chip, field, hint, label},
    ui::{Kind, button},
};

/// The switches, in the order they are shown.
#[derive(Clone, Copy)]
enum Switch {
    ReadOnly,
    NoNewPrivileges,
    Privileged,
}

pub struct RunOptions {
    /// Whether the section is unfolded.
    pub open: bool,
    pub entrypoint: Entity<InputState>,
    pub workdir: Entity<InputState>,
    pub user: Entity<InputState>,
    pub hostname: Entity<InputState>,
    pub dns: Entity<InputState>,
    pub hosts: Entity<InputState>,
    pub secrets: Entity<InputState>,
    pub cap_add: Entity<InputState>,
    pub cap_drop: Entity<InputState>,
    pub read_only: bool,
    pub no_new_privileges: bool,
    pub privileged: bool,
}

impl RunOptions {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Skie>) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        Self {
            open: false,
            entrypoint: input("optional, overrides the image entrypoint"),
            workdir: input("optional, e.g. /app"),
            user: input("optional, e.g. 1000:1000"),
            hostname: input("optional, e.g. web"),
            dns: input("optional, e.g. 1.1.1.1"),
            hosts: input("optional, e.g. db:10.0.0.5"),
            secrets: input("optional, e.g. server-key, TOKEN=api-token"),
            cap_add: input("optional, e.g. NET_ADMIN"),
            cap_drop: input("optional, e.g. ALL"),
            read_only: false,
            no_new_privileges: false,
            privileged: false,
        }
    }

    /// Copies what was entered into `spec`; the error is ready to show.
    pub fn apply(&self, spec: &mut RunSpec, cx: &gpui::App) -> Result<(), String> {
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let workdir = read(&self.workdir);
        if !workdir.is_empty() && !workdir.starts_with('/') {
            return Err(format!(
                "the working directory “{workdir}” must be an absolute path in the container"
            ));
        }
        spec.entrypoint = forms::split_command(&read(&self.entrypoint))?;
        spec.workdir = workdir;
        spec.user = read(&self.user);
        spec.hostname = read(&self.hostname);
        spec.dns = forms::parse_dns(&read(&self.dns))?;
        spec.hosts = forms::parse_hosts(&read(&self.hosts))?;
        spec.secrets = forms::parse_secrets(&read(&self.secrets))?;
        spec.security = Security {
            privileged: self.privileged,
            read_only_root: self.read_only,
            no_new_privileges: self.no_new_privileges,
            cap_add: forms::parse_capabilities(&read(&self.cap_add))?,
            cap_drop: forms::parse_capabilities(&read(&self.cap_drop))?,
        };
        Ok(())
    }

    const fn is_on(&self, switch: Switch) -> bool {
        match switch {
            Switch::ReadOnly => self.read_only,
            Switch::NoNewPrivileges => self.no_new_privileges,
            Switch::Privileged => self.privileged,
        }
    }

    const fn toggle(&mut self, switch: Switch) {
        let on = match switch {
            Switch::ReadOnly => &mut self.read_only,
            Switch::NoNewPrivileges => &mut self.no_new_privileges,
            Switch::Privileged => &mut self.privileged,
        };
        *on = !*on;
    }

    pub fn section(&self, cx: &Context<'_, Skie>) -> Div {
        let toggle = button(
            "run-more",
            if self.open {
                "Fewer options"
            } else {
                "More options"
            },
            Kind::Subtle,
            false,
        )
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            if let Some(form) = &mut this.run {
                form.options.open = !form.options.open;
                cx.notify();
            }
        }));
        let section = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(div().flex().child(toggle));
        if !self.open {
            return section;
        }
        let pair = |left: Div, right: Div| {
            // A flex column, or a box is only as wide as the hint below it.
            let half = |field: Div| div().flex().flex_col().flex_1().min_w_0().child(field);
            div().flex().gap_4().child(half(left)).child(half(right))
        };
        let switches = [
            ("run-read-only", "Read-only filesystem", Switch::ReadOnly),
            (
                "run-no-new-privileges",
                "No new privileges",
                Switch::NoNewPrivileges,
            ),
            ("run-privileged", "Privileged", Switch::Privileged),
        ]
        .map(|(id, text, switch)| {
            chip(id, text, self.is_on(switch)).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if let Some(form) = &mut this.run {
                        form.options.toggle(switch);
                        cx.notify();
                    }
                },
            ))
        });
        section
            .child(pair(
                field(
                    "Entrypoint",
                    "Gets the command as its arguments.",
                    &self.entrypoint,
                ),
                field(
                    "Working directory",
                    "Where the command starts.",
                    &self.workdir,
                ),
            ))
            .child(pair(
                field("User", "Name or UID, optionally with :GROUP.", &self.user),
                field(
                    "Hostname",
                    "What the container calls itself.",
                    &self.hostname,
                ),
            ))
            .child(pair(
                field(
                    "DNS servers",
                    "Comma-separated addresses, used instead of the host's.",
                    &self.dns,
                ),
                field(
                    "Extra hosts",
                    "Comma-separated NAME:ADDRESS pairs for /etc/hosts.",
                    &self.hosts,
                ),
            ))
            .child(field(
                "Secrets",
                "Comma-separated names from the Secrets page: NAME is the file /run/secrets/NAME, VARIABLE=NAME sets a variable.",
                &self.secrets,
            ))
            .child(pair(
                field(
                    "Add capabilities",
                    "Comma-separated, on top of Podman's defaults.",
                    &self.cap_add,
                ),
                field(
                    "Drop capabilities",
                    "Comma-separated; ALL drops every one.",
                    &self.cap_drop,
                ),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label("Security"))
                    .child(div().flex().flex_wrap().gap_2().children(switches))
                    .child(hint(
                        "Read-only keeps /tmp and /run writable. Privileged turns off most isolation from the machine: only for images you trust.",
                    )),
            )
            .max_w(px(640.))
    }
}
