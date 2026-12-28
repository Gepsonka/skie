//! Choosing which tag of an image to pull, from the ones its registry has.

use gpui::{ClickEvent, Context, Div, Entity, FontWeight, Window, div, prelude::*, px};
use gpui_component::{
    Icon, IconName,
    input::{Input, InputState},
};
use skie_extensions::RegistryLogins;
use skie_podman::{Client, repository};

use crate::{
    app::Skie,
    registries::login_for,
    theme,
    ui::{Kind, button, card},
};

/// Buttons shown at once; popular images have thousands of tags. The filter finds the others.
const SHOWN: usize = 120;

struct Asked {
    repository: String,
    /// `None` while loading.
    tags: Option<Result<Vec<String>, String>>,
}

pub struct Tags {
    pub(crate) filter: Entity<InputState>,
    asked: Option<Asked>,
}

impl Tags {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter, e.g. alpine"));
        cx.observe(&filter, |_, _, cx| cx.notify()).detach();
        Self {
            filter,
            asked: None,
        }
    }

    pub fn close(&mut self, cx: &mut Context<'_, Self>) {
        if self.asked.take().is_some() {
            cx.notify();
        }
    }

    fn ask(
        &mut self,
        client: Option<Client>,
        reference: &str,
        logins: RegistryLogins,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let repository = repository(reference);
        self.filter.update(cx, |s, cx| s.set_value("", window, cx));
        self.asked = Some(Asked {
            repository: repository.clone(),
            tags: client
                .is_none()
                .then(|| Err("Podman is not connected".to_owned())),
        });
        cx.notify();
        let Some(client) = client else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let wanted = repository.clone();
            let found = cx
                .background_executor()
                .spawn(async move {
                    let auth = login_for(&repository, &logins);
                    client
                        .image_tags(&repository, auth.as_ref())
                        .map_err(|e| e.to_string())
                })
                .await;
            this.update(cx, |this, cx| {
                // The user may have asked about another image meanwhile.
                if let Some(asked) = &mut this.asked
                    && asked.repository == wanted
                {
                    asked.tags = Some(found);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

impl Skie {
    /// Shows the tags of the image that `reference` names.
    pub fn show_tags(&self, reference: &str, window: &mut Window, cx: &mut Context<'_, Self>) {
        if reference.trim().is_empty() {
            self.pull.update(cx, |s, cx| s.focus(window, cx));
            return;
        }
        let client = self.engine.read(cx).client();
        let logins = self.extensions.read(cx).registry_logins();
        self.tags
            .update(cx, |t, cx| t.ask(client, reference, logins, window, cx));
    }

    fn pull_tag(&self, reference: String, cx: &mut Context<'_, Self>) {
        let engine = self.engine.clone();
        let logins = self.extensions.read(cx).registry_logins();
        self.tags.update(cx, Tags::close);
        self.transfers
            .update(cx, |t, cx| t.start_pull(&engine, reference, logins, cx));
    }

    /// The card with the tags to choose from, while it is open.
    pub fn tags_card(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let state = self.tags.read(cx);
        let asked = state.asked.as_ref()?;
        let pulling = self.transfers.read(cx).pulling();
        let faint = |text: String| div().text_xs().text_color(theme::text_faint()).child(text);
        let needle = state.filter.read(cx).value().trim().to_lowercase();
        let body = match &asked.tags {
            None => div().child(faint("Asking the registry…".to_owned())),
            Some(Err(e)) => div().text_sm().text_color(theme::red()).child(e.clone()),
            Some(Ok(all)) => {
                let matching: Vec<&String> = all
                    .iter()
                    .filter(|tag| tag.to_lowercase().contains(&needle))
                    .collect();
                let hidden = matching.len().saturating_sub(SHOWN);
                let chips = matching.iter().take(SHOWN).map(|tag| {
                    let reference = format!("{}:{tag}", asked.repository);
                    button(format!("tag-{tag}"), tag, Kind::Subtle, pulling).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.pull_tag(reference.clone(), cx);
                        },
                    ))
                });
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        Input::new(&state.filter)
                            .border_2()
                            .prefix(Icon::new(IconName::Search))
                            .cleanable(true),
                    )
                    .child(if matching.is_empty() {
                        div().child(faint("No tag matches".to_owned()))
                    } else {
                        div().child(
                            div()
                                .id("tags-list")
                                .max_h(px(180.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_wrap()
                                .gap_1p5()
                                .children(chips),
                        )
                    })
                    .children((hidden > 0).then(|| {
                        faint(format!(
                            "{hidden} more: type a part of the tag to find them"
                        ))
                    }))
            }
        };
        Some(
            card()
                .flex_none()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .min_w_0()
                                .truncate()
                                .child(format!("Pull a tag of {}", asked.repository)),
                        )
                        .child(button("tags-close", "Close", Kind::Subtle, false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.tags.update(cx, Tags::close);
                            }),
                        )),
                )
                .child(body),
        )
    }
}
