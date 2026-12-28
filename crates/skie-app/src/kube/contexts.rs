//! Changing the kubeconfig's contexts: another name or default namespace, a copy, or none.
//!
//! These are the user's own settings, shared by every Kubernetes tool, so nothing is changed
//! before a button says exactly what it does, and deleting needs a second click.

use gpui::{ClickEvent, Context, Div, Entity, FontWeight, Window, div, prelude::*};
use gpui_component::input::{Input, InputState};
use skie_kube::{KubeContext, Kubectl};

use super::{KubeView, manage::DynRunner};
use crate::{
    theme,
    ui::{Kind, button, card},
};

/// The form above the contexts, open while `context` is set.
pub struct ContextEdit {
    context: Option<KubeContext>,
    pub(crate) name: Entity<InputState>,
    pub(crate) namespace: Entity<InputState>,
    /// The first click on Delete arms it.
    armed: bool,
    saving: bool,
    error: Option<String>,
}

impl ContextEdit {
    pub fn new(window: &mut Window, cx: &mut Context<'_, KubeView>) -> Self {
        Self {
            context: None,
            name: cx.new(|cx| InputState::new(window, cx).placeholder("Name")),
            namespace: cx.new(|cx| InputState::new(window, cx).placeholder("Empty for none")),
            armed: false,
            saving: false,
            error: None,
        }
    }
}

impl KubeView {
    #[cfg(test)]
    pub fn notice_text(&self) -> String {
        match &self.notice {
            Some(Ok(text) | Err(text)) => text.clone(),
            None => String::new(),
        }
    }

    #[cfg(test)]
    pub const fn editing_context(&self) -> bool {
        self.context_edit.context.is_some()
    }

    #[cfg(test)]
    pub const fn context_form(&self) -> &ContextEdit {
        &self.context_edit
    }

    pub(super) fn edit_context(
        &mut self,
        context: KubeContext,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let edit = &mut self.context_edit;
        let namespace = context.namespace.clone().unwrap_or_default();
        let name = context.name.clone();
        edit.name.update(cx, |s, cx| s.set_value(name, window, cx));
        edit.namespace
            .update(cx, |s, cx| s.set_value(namespace, window, cx));
        edit.context = Some(context);
        edit.armed = false;
        edit.error = None;
        self.notice = None;
        cx.notify();
    }

    fn close_context_form(&mut self, cx: &mut Context<'_, Self>) {
        self.context_edit.context = None;
        cx.notify();
    }

    fn save_context(&mut self, copy: bool, cx: &mut Context<'_, Self>) {
        let Some(context) = self.context_edit.context.clone() else {
            return;
        };
        let name = self.context_edit.name.read(cx).value().trim().to_owned();
        let namespace = self.context_edit.namespace.read(cx).value().to_string();
        let (old, new) = (context.name.clone(), name.clone());
        self.change_context(
            cx,
            move |k| {
                if copy {
                    k.copy_context(&context, &name, &namespace)
                } else {
                    k.edit_context(&context, &name, &namespace)
                }
            },
            move |this, cx| {
                // Stay connected to a context that only has another name now.
                let connected = this.context.as_deref() == Some(old.as_str());
                this.reload_config(cx);
                if connected && !copy && old != new {
                    this.select_context(new.clone(), cx);
                }
                if copy {
                    format!("Copied {old} to {new}.")
                } else {
                    format!("Saved {new}.")
                }
            },
        );
    }

    fn delete_context(&mut self, cx: &mut Context<'_, Self>) {
        let Some(name) = self.context_edit.context.as_ref().map(|c| c.name.clone()) else {
            return;
        };
        if !std::mem::replace(&mut self.context_edit.armed, true) {
            cx.notify();
            return;
        }
        let deleted = name.clone();
        self.change_context(
            cx,
            move |k| k.delete_context(&name),
            move |this, cx| {
                this.reload_config(cx);
                format!("Deleted {deleted}. Its cluster and user are still in the kubeconfig.")
            },
        );
    }

    /// Runs `work`, then closes the form with the notice `done` gives, or shows what went wrong
    /// in it. Unlike cluster work it also counts when another context was chosen meanwhile.
    fn change_context(
        &mut self,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(Kubectl<DynRunner>) -> skie_kube::Result<()> + Send + 'static,
        done: impl FnOnce(&mut Self, &mut Context<'_, Self>) -> String + 'static,
    ) {
        if self.context_edit.saving {
            return;
        }
        self.context_edit.saving = true;
        self.context_edit.error = None;
        cx.notify();
        let runner = Self::runner(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { work(Kubectl::with_runner(runner)) })
                .await;
            this.update(cx, |this, cx| {
                this.context_edit.saving = false;
                this.context_edit.armed = false;
                match result {
                    Ok(()) => {
                        this.context_edit.context = None;
                        let notice = done(this, cx);
                        this.notice = Some(Ok(notice));
                    }
                    Err(e) => this.context_edit.error = Some(e.to_string()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn context_editor(&self, cx: &Context<'_, Self>) -> Option<Div> {
        let edit = &self.context_edit;
        let context = edit.context.as_ref()?;
        let saving = edit.saving;
        let save = |id: &'static str, label: &str, kind, copy: bool| {
            button(id, label, kind, saving).on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.save_context(copy, cx)),
            )
        };
        let field = |label: &'static str, input| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .gap_1()
                .child(div().text_xs().text_color(theme::text_dim()).child(label))
                .child(Input::new(input).border_2())
        };
        let inputs = div()
            .flex()
            .gap_2()
            .child(field("Name", &edit.name))
            .child(field("Default namespace", &edit.namespace));
        let buttons = div()
            .flex()
            .gap_2()
            .child(save("ctx-save", "Save", Kind::Primary, false))
            .child(save("ctx-copy", "Save as a copy", Kind::Subtle, true))
            .child(
                button(
                    "ctx-delete",
                    if edit.armed { "Sure?" } else { "Delete" },
                    Kind::Danger,
                    saving,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.delete_context(cx))),
            )
            .child(
                button("ctx-cancel", "Cancel", Kind::Subtle, saving).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.close_context_form(cx)),
                ),
            );
        Some(
            card()
                .flex_none()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Edit the context {}", context.name)),
                )
                .child(inputs)
                .child(buttons)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child(format!(
                            "Cluster {}, user {}. This changes your kubeconfig, which kubectl and \
                             other tools use too.",
                            context.cluster, context.user
                        )),
                )
                .children(
                    edit.error
                        .as_ref()
                        .map(|e| div().text_xs().text_color(theme::red()).child(e.clone())),
                ),
        )
    }
}
