//! The Registries page: image search on Docker Hub / Quay with pull-from-results, plus the
//! credentials stored in the system keychain that authenticate pulls and pushes.

use crate::ui::Clickable as _;
use gpui::{ClickEvent, Context, Div, Entity, FontWeight, Window, div, prelude::*};
use gpui_component::{
    Icon, IconName,
    input::{Input, InputState},
};
use skie_extensions::{ExtensionHost, RegistryLogins, provided_logins, registry_providers};
use skie_podman::{
    Client,
    registry::{RegistryAuth, RegistryEntry, SearchRegistry, SearchResult, normalize_registry},
};

use crate::{
    app::Skie,
    engine::Engine,
    theme,
    ui::{Kind, W, button, cell, eid, empty, table, table_header, table_row, text_cell},
};

/// The login for the registry of `reference`: the one the user saved, else an extension's. A
/// keychain failure counts as none, which still works for public images.
pub fn login_for(reference: &str, logins: &RegistryLogins) -> Option<RegistryAuth> {
    crate::keychain::credentials()
        .auth_for_reference(reference)
        .ok()
        .flatten()
        .or_else(|| logins.auth_for_reference(reference))
}

/// Pulls `reference`, authenticating with the login for its registry if there is one.
pub fn pull_with_credentials(
    client: &Client,
    reference: &str,
    logins: &RegistryLogins,
) -> skie_podman::Result<()> {
    let auth = login_for(reference, logins);
    client.pull_image_with_auth(reference, auth.as_ref(), true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Search,
    Credentials,
}

pub enum SearchState {
    Idle,
    Loading,
    Done(Vec<SearchResult>),
    Failed(String),
}

pub enum Notice {
    Ok(String),
    Err(String),
}

pub struct Registries {
    pub tab: Tab,
    pub registry: SearchRegistry,
    pub search: Entity<InputState>,
    pub results: SearchState,
    pub entries: Vec<RegistryEntry>,
    pub host: Entity<InputState>,
    pub user: Entity<InputState>,
    pub pass: Entity<InputState>,
    /// The extension's provider that keeps a new login, instead of the system keychain.
    pub provider: Option<String>,
    pub notice: Option<Notice>,
    pub saving: bool,
}

impl Registries {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search for an image…"));
        let host =
            cx.new(|cx| InputState::new(window, cx).placeholder("e.g. quay.io or docker.io"));
        let user = cx.new(|cx| InputState::new(window, cx).placeholder("Username"));
        let pass = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Password or access token")
                .masked(true)
        });
        Self {
            tab: Tab::Search,
            registry: SearchRegistry::DockerHub,
            search,
            results: SearchState::Idle,
            // Reading the index is a plain file read; the keychain is only touched on use.
            entries: crate::keychain::credentials().list().unwrap_or_default(),
            host,
            user,
            pass,
            provider: None,
            notice: None,
            saving: false,
        }
    }

    pub fn run_search(
        &mut self,
        client: Option<Client>,
        logins: RegistryLogins,
        cx: &mut Context<'_, Self>,
    ) {
        let query = self.search.read(cx).value().trim().to_owned();
        if query.is_empty() {
            return;
        }
        let Some(client) = client else {
            self.results = SearchState::Failed("Podman is not connected".into());
            cx.notify();
            return;
        };
        let registry = self.registry;
        self.results = SearchState::Loading;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let auth = crate::keychain::credentials()
                        .auth_for(registry.host())
                        .ok()
                        .flatten()
                        .or_else(|| logins.auth_for(registry.host()));
                    client.search_images(registry, &query, 40, auth.as_ref())
                })
                .await;
            this.update(cx, |this, cx| {
                this.results = match result {
                    Ok(r) => SearchState::Done(r),
                    Err(e) => SearchState::Failed(e.to_string()),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Saves the login in the system keychain, or leaves it to the chosen extension.
    pub fn save_credential(
        &mut self,
        extensions: ExtensionHost,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.saving {
            return;
        }
        let read = |s: &Entity<InputState>| s.read(cx).value().to_string();
        let (host, user, pass) = (read(&self.host), read(&self.user), read(&self.pass));
        let provider = self.provider.clone();
        self.saving = true;
        self.notice = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { save(&extensions, provider, &host, &user, pass) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match result {
                    Ok(done) => {
                        this.notice = Some(Notice::Ok(done));
                        for input in [&this.host, &this.user, &this.pass] {
                            input.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        this.entries = crate::keychain::credentials().list().unwrap_or_default();
                    }
                    Err(e) => this.notice = Some(Notice::Err(e)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn remove_credential(registry: String, cx: &Context<'_, Self>) {
        cx.spawn(async move |this, cx| {
            let name = registry.clone();
            let result = cx
                .background_executor()
                .spawn(async move { crate::keychain::credentials().remove(&name) })
                .await;
            this.update(cx, |this, cx| {
                this.notice = Some(match result {
                    Ok(()) => Notice::Ok(format!("Removed credentials for {registry}.")),
                    Err(e) => Notice::Err(e.to_string()),
                });
                this.entries = crate::keychain::credentials().list().unwrap_or_default();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Keeps a login where the user wants it, and says where that is.
fn save(
    extensions: &ExtensionHost,
    provider: Option<String>,
    registry: &str,
    username: &str,
    password: String,
) -> Result<String, String> {
    let Some(provider) = provider else {
        return crate::keychain::credentials()
            .add(registry, username, &password)
            .map(|entry| {
                format!(
                    "Saved credentials for {} to the system keychain.",
                    entry.registry
                )
            })
            .map_err(|e| e.to_string());
    };
    let registry = normalize_registry(registry);
    let username = username.trim().to_owned();
    if registry.is_empty() || username.is_empty() || password.is_empty() {
        return Err("Enter a registry, a username and a password".to_owned());
    }
    let login = RegistryAuth {
        registry,
        username,
        password,
    };
    extensions.log_in(&provider, &login)?;
    Ok(format!(
        "{provider} keeps the login for {}.",
        login.registry
    ))
}

impl Skie {
    pub fn registries_page(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let r = self.registries.read(cx);
        let tab_button = |tab: Tab, label: &str| {
            let active = r.tab == tab;
            let selector = format!("reg-tab-{label}");
            div()
                .id(eid(format!("reg-tab-{label}")))
                .debug_selector(move || selector)
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .clickable()
                .text_color(if active {
                    theme::text()
                } else {
                    theme::text_dim()
                })
                .when(active, |d| d.bg(theme::surface_hover()))
                .hover(|s| s.bg(theme::surface_hover()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.registries.update(cx, |r, cx| {
                        r.tab = tab;
                        cx.notify();
                    });
                }))
                .child(label.to_owned())
        };
        let tabs = div()
            .flex()
            .gap_1()
            .child(tab_button(Tab::Search, "Search images"))
            .child(tab_button(Tab::Credentials, "Credentials"));
        let body = match r.tab {
            Tab::Search => self.search_tab(engine, cx),
            Tab::Credentials => self.credentials_tab(cx),
        };
        self.gated(
            engine,
            cx,
            "Registries",
            format!(
                "{} credential{} stored",
                r.entries.len(),
                if r.entries.len() == 1 { "" } else { "s" }
            ),
            div(),
            || {
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_3()
                    .child(tabs)
                    .child(body)
            },
        )
    }

    fn search_tab(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let r = self.registries.read(cx);
        let choice = |which: SearchRegistry, label: &str| {
            let active = r.registry == which;
            button(
                format!("reg-pick-{label}"),
                label,
                if active { Kind::Primary } else { Kind::Subtle },
                false,
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.registries.update(cx, |r, cx| {
                    r.registry = which;
                    cx.notify();
                });
            }))
        };
        let searching = matches!(r.results, SearchState::Loading);
        let bar = div()
            .flex()
            .items_center()
            .gap_2()
            .child(choice(SearchRegistry::DockerHub, "Docker Hub"))
            .child(choice(SearchRegistry::Quay, "Quay.io"))
            .child(
                // A flex column, or the input shrinks to nothing next to a long error.
                div().flex().flex_col().flex_1().min_w_0().child(
                    Input::new(&r.search)
                        .border_2()
                        .prefix(Icon::new(IconName::Search))
                        .cleanable(true),
                ),
            )
            .child(
                button(
                    "reg-search",
                    if searching { "Searching…" } else { "Search" },
                    Kind::Primary,
                    searching,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.search_registry(cx))),
            );

        let results = match &r.results {
            SearchState::Idle => empty(
                "Search a registry",
                "Find images on Docker Hub or Quay.io and pull them straight from the results.",
            ),
            SearchState::Loading => empty("Searching…", ""),
            SearchState::Failed(e) => empty("Search failed", e),
            SearchState::Done(found) if found.is_empty() => {
                empty("No results", "Try a different search term.")
            }
            SearchState::Done(found) => {
                let cols = [
                    ("Image", W::Flex),
                    ("Description", W::Flex),
                    ("Stars", W::Fixed(80.)),
                    ("Official", W::Fixed(80.)),
                    ("", W::Fixed(170.)),
                ];
                let rows = found
                    .iter()
                    .map(|s| {
                        let reference = s.pull_reference();
                        let key = format!("pull:{reference}");
                        let busy = engine.is_busy(&key);
                        let pulled = engine.snapshot.images.iter().any(|i| {
                            i.repo_tags.iter().chain(&i.names).any(|t| {
                                let t = t.rsplit_once(':').map_or(t.as_str(), |(r, _)| r);
                                t == s.name
                            })
                        });
                        let name = reference;
                        let tags_of = s.name.clone();
                        table_row()
                            .child(text_cell(cols[0].1, s.name.clone()))
                            .child(text_cell(cols[1].1, s.description.clone()))
                            .child(text_cell(cols[2].1, s.stars.to_string()))
                            .child(text_cell(
                                cols[3].1,
                                if s.is_official() { "Yes" } else { "" },
                            ))
                            .child(cell(
                                cols[4].1,
                                div()
                                    .flex()
                                    .gap_1p5()
                                    .child(
                                        button(
                                    format!("reg-pull-{}", s.name),
                                    if busy {
                                        "Pulling…"
                                    } else if pulled {
                                        "Pull again"
                                    } else {
                                        "Pull"
                                    },
                                    Kind::Primary,
                                    busy,
                                )
                                // The table cell clips, so a glow would show as a box.
                                .shadow(Vec::new())
                                .on_click(cx.listener(
                                    move |this, _: &ClickEvent, _, cx| {
                                        let (key, name) = (key.clone(), name.clone());
                                        let logins = this.extensions.read(cx).registry_logins();
                                        this.engine.update(cx, |e, cx| {
                                            e.run_op(key, cx, move |c| {
                                                pull_with_credentials(&c, &name, &logins)
                                            });
                                        });
                                    },
                                )),
                                    )
                                    .child(
                                        button(
                                            format!("reg-tags-{}", s.name),
                                            "Tags…",
                                            Kind::Subtle,
                                            false,
                                        )
                                        .shadow(Vec::new())
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                this.show_tags(&tags_of, window, cx);
                                            }),
                                        ),
                                    ),
                            ))
                    })
                    .collect();
                table("registry-results", table_header(&cols), rows)
            }
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(bar)
            .children(self.tags_card(cx))
            .children(self.pull_card(cx))
            .child(results)
    }

    /// The choice of who keeps a new login, if an extension can.
    fn keepers(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let chosen = &self.registries.read(cx).provider;
        let providers = registry_providers(&self.extensions.read(cx).list);
        if providers.is_empty() && chosen.is_none() {
            return None;
        }
        let choice = |id: String, label: &str, keeper: Option<String>| {
            let kind = if *chosen == keeper {
                Kind::Primary
            } else {
                Kind::Subtle
            };
            button(id, label, kind, false).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    let keeper = keeper.clone();
                    this.registries.update(cx, |r, cx| {
                        r.provider = keeper;
                        cx.notify();
                    });
                },
            ))
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(div().text_sm().child("Keep it in"))
                .child(choice("reg-keep-keychain".into(), "System keychain", None))
                .children(providers.iter().map(|p| {
                    choice(
                        format!("reg-keep-{}", p.name),
                        &format!("{} ({})", p.name, p.extension),
                        Some(p.name.clone()),
                    )
                })),
        )
    }

    fn credentials_tab(&self, cx: &Context<'_, Self>) -> Div {
        let r = self.registries.read(cx);
        let cols = [
            ("Registry", W::Flex),
            ("Username", W::Flex),
            ("Kept in", W::Flex),
            ("", W::Fixed(100.)),
        ];
        let extensions = &self.extensions.read(cx).list;
        let from_extensions = provided_logins(extensions).into_iter().map(|login| {
            table_row()
                .child(text_cell(cols[0].1, login.registry))
                .child(text_cell(cols[1].1, login.username))
                .child(text_cell(
                    cols[2].1,
                    format!("Extension {}", login.extension),
                ))
                .child(cell(cols[3].1, div()))
        });
        let rows: Vec<Div> = r
            .entries
            .iter()
            .map(|e| {
                let registry = e.registry.clone();
                table_row()
                    .child(text_cell(cols[0].1, e.registry.clone()))
                    .child(text_cell(cols[1].1, e.username.clone()))
                    .child(text_cell(cols[2].1, "System keychain"))
                    .child(cell(
                        cols[3].1,
                        button(
                            format!("reg-rm-{}", e.registry),
                            "Remove",
                            Kind::Danger,
                            false,
                        )
                        .on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                let registry = registry.clone();
                                this.registries.update(cx, |_, cx| {
                                    Registries::remove_credential(registry, cx);
                                });
                            },
                        )),
                    ))
            })
            .chain(from_extensions)
            .collect();
        let field = |label: &str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(label.to_owned()),
                )
                .child(Input::new(input).border_2())
        };
        let suggestions = self.extensions.read(cx).suggested_registries();
        let suggested = (!suggestions.is_empty()).then(|| {
            crate::ui::card()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Suggested by extensions"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .children(suggestions.into_iter().map(|s| {
                            let url = s.url.clone();
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    button(
                                        format!("reg-suggest-{}", s.url),
                                        &format!("{} ({})", s.name, s.url),
                                        Kind::Subtle,
                                        false,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            let url = url.clone();
                                            this.registries.update(cx, |r, cx| {
                                                r.host.update(cx, |input, cx| {
                                                    input.set_value(url, window, cx);
                                                });
                                            });
                                        },
                                    )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme::text_faint())
                                        .child(format!("from {}", s.extension)),
                                )
                        })),
                )
        });
        let notice = r.notice.as_ref().map(|n| {
            let (color, text) = match n {
                Notice::Ok(t) => (theme::green(), t.clone()),
                Notice::Err(t) => (theme::red(), t.clone()),
            };
            div()
                .px_3()
                .py_2()
                .rounded_md()
                .border_2()
                .border_color(color)
                .text_xs()
                .child(text)
        });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .child(
                crate::ui::card()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Add registry"),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .child(field("Registry", &r.host))
                            .child(field("Username", &r.user))
                            .child(field("Password / token", &r.pass))
                            .child(
                                div().flex().items_end().child(
                                    button(
                                        "reg-save",
                                        if r.saving { "Saving…" } else { "Save" },
                                        Kind::Primary,
                                        r.saving,
                                    )
                                    .on_click(cx.listener(
                                        |this, _: &ClickEvent, window, cx| {
                                            let host = this.extensions.read(cx).host();
                                            this.registries.update(cx, |r, cx| {
                                                r.save_credential(host, window, cx);
                                            });
                                        },
                                    )),
                                ),
                            ),
                    )
                    .children(self.keepers(cx))
                    .child(div().text_xs().text_color(theme::text_faint()).child(
                        if r.provider.is_some() {
                            "The extension gets the password and decides how it is kept. Skie \
                             sends it only to the matching registry when pulling or pushing."
                        } else {
                            "Passwords are stored in your system keychain, never on disk. \
                             They are sent only to the matching registry when pulling or pushing."
                        },
                    )),
            )
            .children(suggested)
            .children(notice)
            .child(if rows.is_empty() {
                empty(
                    "No stored credentials",
                    "Add a registry above to pull private images.",
                )
            } else {
                table("registry-creds", table_header(&cols), rows)
            })
    }

    /// Starts a search with the current engine connection.
    pub fn search_registry(&self, cx: &mut Context<'_, Self>) {
        let client = self.engine.read(cx).client();
        let logins = self.extensions.read(cx).registry_logins();
        self.registries
            .update(cx, |r, cx| r.run_search(client, logins, cx));
    }
}
