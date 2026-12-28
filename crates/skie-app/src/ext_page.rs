//! Everything the UI shows for extensions: the Extensions page (install, enable/disable,
//! settings), contributed menu entries, extension providers and the status bar area.

use crate::ui::Clickable as _;
use std::collections::BTreeMap;

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, PathPromptOptions, Stateful, Subscription,
    Window, div, prelude::*, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use serde_json::Value;
use skie_extensions::{
    ConfigField, ConfigKind, ExtState, ExtensionInfo, Kind as ExtKind, Level, SignIn,
    parse_setting, setting_text,
};

use crate::{
    app::Skie,
    theme,
    ui::{Kind, badge, button, card, empty, page},
};

/// Input widgets and transient UI state owned by the Extensions page.
pub struct ExtUi {
    /// OCI image reference to install an extension from.
    pub image: Entity<InputState>,
    /// Text inputs for string/number settings, by configuration key.
    inputs: BTreeMap<String, Entity<InputState>>,
    /// What each input was last set to from the model, to spot external changes (e.g. reset).
    synced: BTreeMap<String, String>,
    /// Extension whose uninstall button was clicked once and awaits confirmation.
    confirm_uninstall: Option<String>,
    subs: Vec<Subscription>,
}

impl ExtUi {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Skie>) -> Self {
        let image = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Extension image, e.g. ghcr.io/podman-desktop/extension:latest")
        });
        let sub = cx.subscribe_in(&image, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.install_ext_image(cx);
            }
        });
        Self {
            image,
            inputs: BTreeMap::new(),
            synced: BTreeMap::new(),
            confirm_uninstall: None,
            subs: vec![sub],
        }
    }
}

/// What an account may be used for, in the provider's own words.
fn scopes_note(scopes: &[String]) -> String {
    if scopes.is_empty() {
        String::new()
    } else {
        format!("For {}", scopes.join(", "))
    }
}

impl Skie {
    /// Makes sure every editable text/number setting has an input widget showing its current value.
    pub fn sync_ext_inputs(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let fields: Vec<ConfigField> = self
            .extensions
            .read(cx)
            .list
            .iter()
            .filter(|x| x.is_active())
            .flat_map(|x| x.configuration.clone())
            .filter(|f| {
                !f.hidden
                    && f.choices.is_empty()
                    && matches!(
                        f.kind,
                        ConfigKind::String | ConfigKind::Number | ConfigKind::Integer
                    )
            })
            .collect();
        for field in fields {
            let text = setting_text(&field.value);
            if let Some(input) = self.ext_ui.inputs.get(&field.key).cloned() {
                if self.ext_ui.synced.get(&field.key) != Some(&text) {
                    self.ext_ui.synced.insert(field.key.clone(), text.clone());
                    input.update(cx, |i, cx| i.set_value(text, window, cx));
                }
                continue;
            }
            let initial = text.clone();
            let input = cx.new(|cx| InputState::new(window, cx).default_value(initial));
            let key = field.key.clone();
            let sub = cx.subscribe_in(
                &input,
                window,
                move |this, input, ev: &InputEvent, _, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        let text = input.read(cx).value().to_string();
                        this.commit_ext_config(&key, &text, cx);
                    }
                },
            );
            self.ext_ui.subs.push(sub);
            self.ext_ui.synced.insert(field.key.clone(), text);
            self.ext_ui.inputs.insert(field.key, input);
        }
    }

    fn commit_ext_config(&self, key: &str, text: &str, cx: &mut Context<'_, Self>) {
        let field = self
            .extensions
            .read(cx)
            .list
            .iter()
            .flat_map(|x| x.configuration.iter())
            .find(|f| f.key == key)
            .cloned();
        let Some(field) = field else { return };
        // Nothing to do when the text still shows the saved value.
        if parse_setting(field.kind, text)
            .is_ok_and(|v| (v.is_null() && !field.modified) || (!v.is_null() && v == field.value))
        {
            return;
        }
        match parse_setting(field.kind, text) {
            Ok(value) => {
                let key = key.to_owned();
                self.extensions
                    .update(cx, |e, cx| e.set_config(key, value, cx));
            }
            Err(msg) => self.extensions.update(cx, |e, cx| {
                e.notify(Level::Error, format!("{key}: {msg}"));
                cx.notify();
            }),
        }
    }

    pub fn install_ext_image(&self, cx: &mut Context<'_, Self>) {
        let reference = self.ext_ui.image.read(cx).value().trim().to_owned();
        if reference.is_empty() {
            return;
        }
        self.extensions
            .update(cx, |e, cx| e.install_image(reference, cx));
    }

    fn pick_extension_folder(cx: &Context<'_, Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Install".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                this.update(cx, |this, cx| {
                    this.extensions
                        .update(cx, |e, cx| e.install_folder(path, cx));
                })
                .ok();
            }
        })
        .detach();
    }

    // ---- the page ----

    pub fn extensions_page(&self, cx: &Context<'_, Self>) -> Div {
        let ext = self.extensions.read(cx);
        let busy = ext.busy.is_some();
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("ext-folder", "Install from folder…", Kind::Primary, busy).on_click(
                    cx.listener(|_, _: &ClickEvent, _, cx| Self::pick_extension_folder(cx)),
                ),
            )
            .child(
                button("ext-reload", "Reload", Kind::Subtle, busy).on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| {
                        this.extensions
                            .update(cx, super::extensions::Extensions::reload);
                    },
                )),
            );

        let install_bar = card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.ext_ui.image).border_2()))
                    .child(
                        button("ext-image", "Install from image", Kind::Subtle, busy).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.install_ext_image(cx)),
                        ),
                    ),
            )
            .children(ext.busy.clone().map(|b| {
                div()
                    .text_xs()
                    .text_color(theme::amber())
                    .child(b)
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_faint())
                    .child(format!(
                        "Installs into {}. Images are pulled with Podman and must carry the extension under /extension.",
                        ext.dir.display()
                    )),
            );

        let list = if ext.list.is_empty() {
            div().id("ext-list").flex_1().child(empty(
                "No extensions installed",
                "Install one from a folder or an OCI image above.",
            ))
        } else {
            div()
                .id("ext-list")
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .gap_3()
                .children(ext.list.iter().map(|x| self.extension_card(x, cx)))
        };
        page(
            "Extensions",
            Some(format!(
                "{} installed · {}",
                ext.list.len(),
                ext.dir.display()
            )),
            actions,
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .gap_3()
                .child(install_bar)
                .child(list),
        )
    }

    fn extension_card(&self, x: &ExtensionInfo, cx: &Context<'_, Self>) -> Div {
        let (color, state) = match &x.state {
            ExtState::Active => (theme::green(), "Active"),
            ExtState::Disabled => (theme::gray(), "Disabled"),
            ExtState::Failed(_) => (theme::red(), "Failed"),
        };
        let kind = match x.kind {
            ExtKind::JavaScript => "JS",
            ExtKind::Wasm => "WASM",
        };
        let enabled = x.state != ExtState::Disabled;
        let busy = self.extensions.read(cx).busy.is_some();
        let toggle = {
            let id = x.id.clone();
            button(
                format!("ext-toggle-{}", x.id),
                if enabled { "Disable" } else { "Enable" },
                Kind::Subtle,
                busy,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let id = id.clone();
                this.extensions
                    .update(cx, |e, cx| e.set_enabled(id, !enabled, cx));
            }))
        };
        let confirming = self.ext_ui.confirm_uninstall.as_deref() == Some(x.id.as_str());
        let uninstall = {
            let id = x.id.clone();
            button(
                format!("ext-rm-{}", x.id),
                if confirming {
                    "Confirm uninstall"
                } else {
                    "Uninstall"
                },
                Kind::Danger,
                busy,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if this.ext_ui.confirm_uninstall.as_deref() == Some(id.as_str()) {
                    this.ext_ui.confirm_uninstall = None;
                    let id = id.clone();
                    this.extensions.update(cx, |e, cx| e.uninstall(id, cx));
                } else {
                    this.ext_ui.confirm_uninstall = Some(id.clone());
                    cx.notify();
                }
            }))
        };

        let commands = x.commands.iter().map(|c| {
            let (ext_id, cmd) = (x.id.clone(), c.id.clone());
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(div().child(c.title.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme::text_faint())
                                .child(c.id.clone()),
                        ),
                )
                .child(
                    button(
                        format!("run-{}-{}", x.id, c.id),
                        "Run",
                        Kind::Subtle,
                        !c.registered,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            let (e, c) = (ext_id.clone(), cmd.clone());
                            this.extensions.update(cx, |x, cx| x.run_command(e, c, cx));
                        },
                    )),
                )
        });

        let settings: Vec<&ConfigField> = if x.is_active() {
            x.configuration.iter().filter(|f| !f.hidden).collect()
        } else {
            Vec::new()
        };

        card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(x.name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::text_faint())
                                    .child(format!("v{} · {kind}", x.version)),
                            )
                            .child(badge(state, color)),
                    )
                    .child(div().flex().gap_2().child(toggle).child(uninstall)),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::text_faint())
                    .child(x.id.clone()),
            )
            .children((!x.description.is_empty()).then(|| {
                div()
                    .text_color(theme::text_dim())
                    .child(x.description.clone())
            }))
            .children(match &x.state {
                ExtState::Failed(msg) => {
                    Some(div().text_xs().text_color(theme::red()).child(msg.clone()))
                }
                _ => None,
            })
            .children(
                (!x.commands.is_empty() && enabled)
                    .then(|| Self::section("Commands").gap_2().children(commands)),
            )
            .children((!x.sign_ins.is_empty() && x.is_active()).then(|| {
                Self::section("Accounts")
                    .gap_3()
                    .children(x.sign_ins.iter().map(|s| Self::sign_in_rows(s, cx)))
            }))
            .children((!settings.is_empty()).then(|| {
                Self::section("Settings")
                    .gap_3()
                    .children(settings.into_iter().map(|f| self.setting_row(f, cx)))
            }))
    }

    /// Who is signed in to a service, and which extensions wait for someone to be.
    fn sign_in_rows(sign_in: &SignIn, cx: &Context<'_, Self>) -> Div {
        let row = |title: String, note: String| {
            div().flex().items_center().justify_between().gap_3().child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(div().child(title))
                    .children(
                        (!note.is_empty())
                            .then(|| div().text_xs().text_color(theme::text_faint()).child(note)),
                    ),
            )
        };
        let (provider, label) = (&sign_in.provider, &sign_in.label);
        let accounts = sign_in.accounts.iter().map(|account| {
            let sign_out = sign_in.can_sign_out.then(|| {
                let (provider, label, account) = (provider.clone(), label.clone(), account.clone());
                button(
                    format!("ext-signout-{provider}-{}", account.session),
                    "Sign out",
                    Kind::Subtle,
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let (provider, label, account) =
                        (provider.clone(), label.clone(), account.clone());
                    this.extensions
                        .update(cx, |e, cx| e.sign_out(provider, label, account, cx));
                }))
            });
            row(
                format!("{} · {label}", account.label),
                scopes_note(&account.scopes),
            )
            .children(sign_out)
        });
        let wanted = sign_in.wanted.iter().enumerate().map(|(i, wanted)| {
            let (provider, label, scopes) =
                (provider.clone(), label.clone(), wanted.scopes.clone());
            row(
                format!("{} wants you to sign in to {label}", wanted.extension),
                scopes_note(&wanted.scopes),
            )
            .child(
                button(
                    format!("ext-signin-{provider}-{i}"),
                    "Sign in",
                    Kind::Primary,
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let (provider, label, scopes) =
                        (provider.clone(), label.clone(), scopes.clone());
                    this.extensions
                        .update(cx, |e, cx| e.sign_in(provider, label, scopes, cx));
                })),
            )
        });
        let nobody = sign_in.accounts.is_empty() && sign_in.wanted.is_empty();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(accounts)
            .children(wanted)
            .children(sign_in.problem.as_ref().map(|problem| {
                div()
                    .text_xs()
                    .text_color(theme::red())
                    .child(format!("{label}: {problem}"))
            }))
            .children((nobody && sign_in.problem.is_none()).then(|| {
                div()
                    .text_color(theme::text_dim())
                    .child(format!("Nobody is signed in to {label}."))
            }))
    }

    fn section(title: &str) -> Div {
        div()
            .flex()
            .flex_col()
            .mt_2()
            .pt_2()
            .border_t_2()
            .border_color(theme::border())
            .child(
                div()
                    .mb_2()
                    .text_xs()
                    .text_color(theme::text_faint())
                    .child(title.to_uppercase()),
            )
    }

    fn setting_row(&self, f: &ConfigField, cx: &Context<'_, Self>) -> Div {
        let control: Div = if f.kind == ConfigKind::Boolean {
            let on = f.value.as_bool().unwrap_or(false);
            let key = f.key.clone();
            div().child(
                button(
                    format!("cfg-{}", f.key),
                    if on { "On" } else { "Off" },
                    if on { Kind::Primary } else { Kind::Subtle },
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let key = key.clone();
                    this.extensions
                        .update(cx, |e, cx| e.set_config(key, Value::Bool(!on), cx));
                })),
            )
        } else if !f.choices.is_empty() {
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(f.choices.iter().map(|choice| {
                    let selected = *choice == f.value;
                    let (key, value) = (f.key.clone(), choice.clone());
                    button(
                        format!("cfg-{}-{}", f.key, setting_text(choice)),
                        &setting_text(choice),
                        if selected {
                            Kind::Primary
                        } else {
                            Kind::Subtle
                        },
                        false,
                    )
                    .on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            let (key, value) = (key.clone(), value.clone());
                            this.extensions
                                .update(cx, |e, cx| e.set_config(key, value, cx));
                        },
                    ))
                }))
        } else if let Some(input) = self.ext_ui.inputs.get(&f.key) {
            div().w(px(260.)).child(Input::new(input).border_2())
        } else {
            div()
                .text_xs()
                .text_color(theme::text_dim())
                .child(setting_text(&f.value))
        };

        let reset: Option<Stateful<Div>> = f.modified.then(|| {
            let key = f.key.clone();
            button(format!("cfg-reset-{}", f.key), "Reset", Kind::Subtle, false).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let key = key.clone();
                    this.extensions
                        .update(cx, |e, cx| e.set_config(key, Value::Null, cx));
                }),
            )
        });

        div()
            .flex()
            .items_start()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(div().child(f.key.clone()))
                    .children((!f.description.is_empty()).then(|| {
                        div()
                            .text_xs()
                            .text_color(theme::text_dim())
                            .child(f.description.clone())
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(control)
                    .children(reset),
            )
    }

    // ---- contributions elsewhere in the UI ----

    /// Buttons for `contributes.menus` entries of `menu`. `arg` (the container or image the row
    /// shows, as JSON) is passed to the command; `id` makes the element ids unique per row.
    pub fn ext_menu(
        &self,
        menu: &str,
        arg: &Value,
        id: &str,
        cx: &Context<'_, Self>,
    ) -> Vec<Stateful<Div>> {
        let context = skie_extensions::when::menu_context(menu, arg);
        self.extensions
            .read(cx)
            .menu_items(menu, &context)
            .into_iter()
            .map(|(ext, item)| {
                let (cmd, arg) = (item.command.clone(), arg.clone());
                button(
                    format!("xm-{id}-{ext}-{}", item.command),
                    &item.title,
                    Kind::Subtle,
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let (ext, cmd, arg) = (ext.clone(), cmd.clone(), arg.clone());
                    this.extensions
                        .update(cx, |e, cx| e.run_command_with(ext, cmd, vec![arg], cx));
                }))
            })
            .collect()
    }

    /// Extra width an actions column needs for the extension buttons of `menu`: the widest row's
    /// entries, estimated from title length (the buttons are laid out after the column width is
    /// chosen, and a table cell clips what does not fit).
    #[expect(
        clippy::cast_precision_loss,
        reason = "a title has far fewer than 2^23 characters; this is only a width estimate"
    )]
    pub fn ext_menu_extra_width(&self, menu: &str, rows: &[Value], cx: &Context<'_, Self>) -> f32 {
        /// Average width of one character of a button title, and a button's padding plus gap.
        const CHAR_WIDTH: f32 = 7.;
        const BUTTON_CHROME: f32 = 32.;
        let extensions = self.extensions.read(cx);
        rows.iter()
            .map(|row| {
                let context = skie_extensions::when::menu_context(menu, row);
                extensions
                    .menu_items(menu, &context)
                    .iter()
                    .map(|(_, item)| {
                        (item.title.chars().count() as f32).mul_add(CHAR_WIDTH, BUTTON_CHROME)
                    })
                    .sum::<f32>()
            })
            .fold(0., f32::max)
    }

    /// Providers registered by extensions, for the Dashboard. `None` when there are none.
    pub fn providers_card(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let providers = self.extensions.read(cx).providers();
        if providers.is_empty() {
            return None;
        }
        let rows = providers.into_iter().map(|(ext, p)| {
            let color = match p.status.as_str() {
                "started" | "ready" => theme::green(),
                "starting" | "stopping" => theme::amber(),
                "error" | "not-installed" => theme::red(),
                _ => theme::gray(),
            };
            let control = p.can_control.then(|| {
                let running = matches!(p.status.as_str(), "started" | "starting");
                let (ext, id) = (ext.clone(), p.id.clone());
                let action = if running { "stop" } else { "start" };
                button(
                    format!("prov-{ext}-{}", p.id),
                    if running { "Stop" } else { "Start" },
                    Kind::Subtle,
                    matches!(p.status.as_str(), "starting" | "stopping"),
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let (ext, id) = (ext.clone(), id.clone());
                    this.extensions
                        .update(cx, |e, cx| e.provider_lifecycle(ext, id, action, cx));
                }))
            });
            div()
                .flex()
                .items_start()
                .justify_between()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(div().child(p.name.clone()))
                                .child(badge(p.status.clone(), color)),
                        )
                        .children(p.connections.iter().map(|c| {
                            div().text_xs().text_color(theme::text_dim()).child(format!(
                                "{} · {}{}",
                                c.name,
                                c.status,
                                if c.endpoint.is_empty() {
                                    String::new()
                                } else {
                                    format!(" · {}", c.endpoint)
                                }
                            ))
                        })),
                )
                .children(control)
        });
        Some(
            card()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Providers"))
                .gap_3()
                .children(rows),
        )
    }

    /// Status bar items created by extensions, for the sidebar footer. Items with a command are
    /// clickable. (GPUI 0.2 has no system tray API, so this in-window area stands in for one.)
    pub fn ext_status_area(&self, cx: &Context<'_, Self>) -> Div {
        let items = self
            .extensions
            .read(cx)
            .status_items
            .iter()
            .map(|((ext, id), item)| {
                let row = div()
                    .id(crate::ui::eid(format!("status-{ext}-{id}")))
                    .text_xs()
                    .text_color(theme::text_dim())
                    .child(item.text.clone());
                let tooltip = item.tooltip.clone();
                let row = if tooltip.is_empty() {
                    row
                } else {
                    row.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                    })
                };
                if item.command.is_empty() {
                    row
                } else {
                    let (ext, command) = (ext.clone(), item.command.clone());
                    row.clickable()
                        .hover(|s| s.text_color(theme::text()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let (ext, command) = (ext.clone(), command.clone());
                            this.extensions
                                .update(cx, |e, cx| e.run_command(ext, command, cx));
                        }))
                }
            });
        div().flex().flex_col().gap_1().children(items)
    }
}
