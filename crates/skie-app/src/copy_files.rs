//! On a container's page: copying files out of it and into it.

use std::path::PathBuf;

use gpui::{ClickEvent, Context, Div, Entity, PathPromptOptions, Window, div, prelude::*, px};
use gpui_component::input::{Input, InputState};
use skie_podman::{Client, Copied};

use crate::{
    app::{Route, Skie},
    resources::{check, input},
    theme,
    ui::{Kind, button, card},
};

/// The questions that are open above the container's page.
pub struct CopyForm {
    /// What to copy out of the container.
    pub from: Entity<InputState>,
    /// The folder in the container to copy into.
    pub into: Entity<InputState>,
    /// Replace files that are in the container already.
    pub replace: bool,
}

/// What to choose on this computer.
#[derive(Clone, Copy)]
enum Pick {
    File,
    Folder,
}

impl Skie {
    pub fn copy_button(busy: bool, cx: &Context<'_, Self>) -> gpui::Stateful<Div> {
        button("d-copy", "Copy files…", Kind::Subtle, busy).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| {
                this.res.copy_form = if this.res.copy_form.is_some() {
                    None
                } else {
                    this.res.name_form = None;
                    this.res.limits_form = None;
                    Some(CopyForm {
                        from: input(window, cx, "a file or folder, e.g. /etc/nginx"),
                        into: input(window, cx, "a folder that is there, e.g. /srv"),
                        replace: false,
                    })
                };
                this.res.notice = None;
                cx.notify();
            },
        ))
    }

    /// The questions themselves, while they are open.
    pub fn copy_bar(&self, busy: bool, cx: &Context<'_, Self>) -> Option<Div> {
        let form = self.res.copy_form.as_ref()?;
        let row = |label: &'static str, field: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().w(px(150.)).flex_none().text_sm().child(label))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(field).border_2()),
                )
        };
        let pick = |id: &'static str, label: &'static str, what: Pick, out: bool| {
            button(id, label, Kind::Primary, busy).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    if this.copy_path(out, cx).is_some() {
                        Self::pick_one(what, window, cx, move |this, path, window, cx| {
                            if out {
                                this.copy_out(path, window, cx);
                            } else {
                                this.copy_in(path, window, cx);
                            }
                        });
                    }
                },
            ))
        };
        Some(
            card()
                .flex_none()
                .child(row("Out of the container", &form.from).child(pick(
                    "copy-out",
                    "Copy to a folder…",
                    Pick::Folder,
                    true,
                )))
                .child(
                    row("Into the container", &form.into)
                        .child(pick("copy-in-file", "Choose a file…", Pick::File, false))
                        .child(pick(
                            "copy-in-folder",
                            "Choose a folder…",
                            Pick::Folder,
                            false,
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            check(
                                "copy-replace",
                                "Replace files that are in the container already",
                                form.replace,
                            )
                            .on_click(cx.listener(
                                |this, _: &ClickEvent, _, cx| {
                                    if let Some(form) = &mut this.res.copy_form {
                                        form.replace = !form.replace;
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                        .child(
                            button("copy-close", "Close", Kind::Subtle, false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.res.copy_form = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_faint())
                        .child("Works while the container is stopped, too. Files copied in belong to the container's user."),
                ),
        )
    }

    /// The typed path in the container; says so if there is none.
    fn copy_path(&self, out: bool, cx: &mut Context<'_, Self>) -> Option<String> {
        let form = self.res.copy_form.as_ref()?;
        let field = if out { &form.from } else { &form.into };
        let path = field.read(cx).value().trim().to_owned();
        if path.starts_with('/') {
            return Some(path);
        }
        self.toast_error(
            if out {
                "Enter the file or folder in the container, starting with /"
            } else {
                "Enter the folder in the container to copy into, starting with /"
            },
            cx,
        );
        None
    }

    fn pick_one(
        what: Pick,
        window: &Window,
        cx: &Context<'_, Self>,
        done: impl FnOnce(&Self, PathBuf, &Window, &mut Context<'_, Self>) + 'static,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: matches!(what, Pick::File),
            directories: matches!(what, Pick::Folder),
            multiple: false,
            prompt: Some("Copy".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(path) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| done(this, path, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Copies what is typed in the form to `folder` on this computer.
    pub fn copy_out(&self, folder: PathBuf, window: &Window, cx: &mut Context<'_, Self>) {
        if let Some(path) = self.copy_path(true, cx) {
            self.copy(window, cx, move |c, id| c.copy_out(id, &path, &folder));
        }
    }

    /// Copies `local` into the folder that is typed in the form.
    pub fn copy_in(&self, local: PathBuf, window: &Window, cx: &mut Context<'_, Self>) {
        let replace = self.res.copy_form.as_ref().is_some_and(|f| f.replace);
        if let Some(folder) = self.copy_path(false, cx) {
            self.copy(window, cx, move |c, id| {
                c.copy_in(id, &local, &folder, replace)
            });
        }
    }

    fn copy(
        &self,
        window: &Window,
        cx: &mut Context<'_, Self>,
        work: impl FnOnce(&Client, &str) -> skie_podman::Result<Copied> + Send + 'static,
    ) {
        let Route::Container(id) = &self.route else {
            return;
        };
        let (id, route) = (id.clone(), self.route.clone());
        self.res_op(
            format!("container:{id}"),
            window,
            cx,
            move |c| work(&c, &id),
            move |this, copied, _, cx| {
                // Copying can take a while; another page may be open by now.
                if this.route == route {
                    this.res.notice = Some(format!("{copied}."));
                }
                cx.notify();
            },
        );
    }
}
