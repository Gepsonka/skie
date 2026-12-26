//! Secrets: list, create, replace, delete. Values go in, but are never shown again.

use std::path::PathBuf;

use gpui::{ClickEvent, Context, Div, Entity, FontWeight, Window, div, prelude::*};
use gpui_component::input::{Input, InputState};
use skie_podman::{MAX_SECRET_SIZE, Secret};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    fmt,
    pages::{matches_filter, run},
    resources::{form_card, form_field, input},
    ui::{Kind, W, button, cell, empty, page, table, table_header, table_row, text_cell},
};

pub struct SecretForm {
    pub name: Entity<InputState>,
    pub value: Entity<InputState>,
    /// A file to take the value from instead.
    pub file: Entity<InputState>,
}

impl SecretForm {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Skie>) -> Self {
        Self {
            name: input(window, cx, "e.g. db-password"),
            value: cx.new(|cx| InputState::new(window, cx).masked(true)),
            file: input(window, cx, "e.g. /Users/me/server.key"),
        }
    }
}

/// Where the value of a new secret comes from. No `Debug`: it must not end up in a log.
enum Source {
    Value(String),
    File(PathBuf),
}

impl Source {
    fn new(value: String, file: &str) -> Result<Self, String> {
        match (value.is_empty(), file.is_empty()) {
            (true, true) => Err("Enter a value, or choose a file with it".into()),
            (false, false) => Err("Enter a value or choose a file, not both".into()),
            (false, true) => Ok(Self::Value(value)),
            (true, false) => Ok(Self::File(file.into())),
        }
    }

    fn read(self) -> Result<Vec<u8>, String> {
        let path = match self {
            Self::Value(value) => return Ok(value.into_bytes()),
            Self::File(path) => path,
        };
        let error = |e: std::io::Error| format!("could not read {}: {e}", path.display());
        // Checked before reading, so that a wrong choice does not load a huge file.
        let size = std::fs::metadata(&path).map_err(error)?.len();
        if size == 0 || size > MAX_SECRET_SIZE as u64 {
            return Err(format!(
                "{} has {}; a secret has 1 to {MAX_SECRET_SIZE} bytes",
                path.display(),
                fmt::bytes(size)
            ));
        }
        std::fs::read(&path).map_err(error)
    }
}

impl Skie {
    pub fn secrets(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let secrets = &engine.snapshot.secrets;
        let q = self.query(cx);
        let actions = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.search_box())
            .child(
                button("create-secret", "Create secret", Kind::Primary, false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.go(Route::SecretCreate(None), window, cx);
                    }),
                ),
            );
        self.gated(
            engine,
            cx,
            "Secrets",
            if secrets.is_empty() {
                fmt::count(0, "secret")
            } else {
                format!(
                    "{}. Containers with a secret in a variable cannot start once it is deleted.",
                    fmt::count(secrets.len(), "secret")
                )
            },
            actions,
            || {
                if secrets.is_empty() {
                    return empty(
                        "No secrets",
                        "Store passwords, tokens and keys here instead of in environment variables, then name them in the run form.",
                    );
                }
                let cols = [
                    ("Name", W::Flex),
                    ("Driver", W::Fixed(90.)),
                    ("Created", W::Fixed(110.)),
                    ("Updated", W::Fixed(110.)),
                    ("", W::Fixed(170.)),
                ];
                let rows = secrets
                    .iter()
                    .filter(|s| matches_filter(&q, &[&s.name]))
                    .map(|s| Self::secret_row(s, &cols, engine, cx))
                    .collect();
                table("secrets-table", table_header(&cols), rows)
            },
        )
    }

    fn secret_row(
        secret: &Secret,
        cols: &[(&str, W); 5],
        engine: &Engine,
        cx: &Context<'_, Self>,
    ) -> Div {
        let name = secret.name.clone();
        let key = format!("secret:{name}");
        let busy = engine.is_busy(&key);
        let replace = {
            let name = name.clone();
            button(format!("replace-{name}"), "Replace…", Kind::Subtle, busy).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| {
                    this.go(Route::SecretCreate(Some(name.clone())), window, cx);
                },
            ))
        };
        let delete = button(format!("rm-secret-{name}"), "Delete", Kind::Danger, busy).on_click(
            run(cx, format!("Remove secret {name}"), key, move |c| {
                c.remove_secret(&name)
            }),
        );
        table_row()
            .child(text_cell(cols[0].1, secret.name.clone()))
            .child(text_cell(cols[1].1, secret.driver.clone()))
            .child(text_cell(cols[2].1, fmt::date(&secret.created_at)))
            .child(text_cell(cols[3].1, fmt::date(&secret.updated_at)))
            .child(cell(
                cols[4].1,
                div().flex().gap_2().child(replace).child(delete),
            ))
    }

    /// The form for a new secret, or for a new value of an existing one.
    pub fn secret_create(&self, replacing: Option<&str>, cx: &Context<'_, Self>) -> Div {
        let Some(form) = &self.res.secret_form else {
            return page("Create secret", None, div(), empty("Nothing to create", ""));
        };
        let (title, go_label) = replacing.map_or(("Create secret", "Create secret"), |_| {
            ("Replace secret", "Replace value")
        });
        let actions = div()
            .flex()
            .gap_2()
            .child(
                button("secret-cancel", "Cancel", Kind::Subtle, false).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.go(Route::Page(Page::Secrets), window, cx);
                    },
                )),
            )
            .child(
                button(
                    "secret-go",
                    go_label,
                    Kind::Primary,
                    self.engine.read(cx).is_busy("secret:create"),
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.submit_secret(window, cx);
                })),
            );
        let file = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Or a file"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&form.file).border_2()),
                    )
                    .child(
                        button("secret-choose", "Choose file…", Kind::Subtle, false).on_click(
                            cx.listener(|_, _: &ClickEvent, window, cx| {
                                Self::pick_files(false, window, cx, |this, paths, window, cx| {
                                    if let (Some(form), Some(path)) =
                                        (&this.res.secret_form, paths.first())
                                    {
                                        form.file.update(cx, |s, cx| {
                                            s.set_value(path.display().to_string(), window, cx);
                                        });
                                    }
                                });
                            }),
                        ),
                    ),
            );
        page(
            title,
            Some(replacing.map_or_else(
                || "A value containers can read, kept out of images and settings".into(),
                |name| {
                    format!("New value for {name}. Existing containers keep the old one in files, and get the new one in variables when they next start.")
                },
            )),
            actions,
            form_card()
                .when(replacing.is_none(), |card| {
                    card.child(form_field(
                        "Name",
                        "What the run form and podman run --secret call it.",
                        &form.name,
                    ))
                })
                .child(form_field(
                    "Value",
                    "It cannot be shown again after saving.",
                    &form.value,
                ))
                .child(file),
        )
    }

    pub fn submit_secret(&self, window: &Window, cx: &mut Context<'_, Self>) {
        let (Some(form), Route::SecretCreate(replacing)) = (&self.res.secret_form, &self.route)
        else {
            return;
        };
        let name = replacing
            .clone()
            .unwrap_or_else(|| form.name.read(cx).value().trim().to_owned());
        if name.is_empty() {
            return self.toast_error("Enter a name for the secret", cx);
        }
        let replace = replacing.is_some();
        // The value is taken as typed: spaces can be part of a password.
        let source = Source::new(
            form.value.read(cx).value().to_string(),
            form.file.read(cx).value().trim(),
        );
        let source = match source {
            Ok(source) => source,
            Err(e) => return self.toast_error(e, cx),
        };
        self.res_op(
            "secret:create",
            window,
            cx,
            move |c| {
                let value = source.read()?;
                c.create_secret(&name, &value, replace)
                    .map_err(|e| e.to_string())
            },
            |this, (), window, cx| this.go(Route::Page(Page::Secrets), window, cx),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_comes_from_exactly_one_place() {
        assert!(Source::new(String::new(), "").is_err());
        assert!(Source::new("x".into(), "/tmp/key").is_err());
        let source = Source::new(" x ".into(), "").unwrap_or(Source::Value(String::new()));
        assert_eq!(source.read().unwrap(), b" x ", "spaces are kept");
    }

    #[test]
    fn files_are_read_as_they_are_unless_too_large() {
        let dir = std::env::temp_dir().join(format!("skie-secret-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str, content: &[u8]| {
            let path = dir.join(name);
            std::fs::write(&path, content).unwrap();
            Source::File(path).read()
        };
        assert_eq!(file("key", b"a\0b\n").unwrap(), b"a\0b\n");
        assert!(file("empty", b"").unwrap_err().contains("0 B"));
        assert!(file("large", &vec![0; MAX_SECRET_SIZE + 1]).is_err());
        assert!(Source::File(dir.join("none")).read().is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
