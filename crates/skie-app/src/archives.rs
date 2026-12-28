//! Moving images and containers in and out as files: save and load images, export a container's
//! filesystem, and turn such an export into an image again.
//!
//! The work itself runs as tracked tasks, so it carries on when the user leaves the page.

use std::path::{Path, PathBuf};

use gpui::{
    ClickEvent, Context, Div, Entity, FontWeight, PathPromptOptions, Window, div, prelude::*,
};
use gpui_component::input::{Input, InputState};
use skie_podman::{
    Client,
    models::{Container, Image},
    split_image_name,
};

use crate::{
    app::{Page, Route, Skie},
    engine::Engine,
    resources::{form_card, form_field, input},
    theme,
    ui::{Kind, button, card, page},
};

pub struct ImportForm {
    pub file: Entity<InputState>,
    pub name: Entity<InputState>,
}

impl ImportForm {
    pub fn new(window: &mut Window, cx: &mut Context<'_, Skie>) -> Self {
        Self {
            file: input(window, cx, "/path/to/filesystem.tar"),
            name: input(window, cx, "e.g. localhost/web-copy:1.0"),
        }
    }
}

/// The names of an image. Empty for an untagged one, which only has an id.
pub fn image_references(image: &Image) -> Vec<String> {
    let tags = image.repo_tags.iter();
    tags.filter(|t| !t.starts_with("<none>")).cloned().collect()
}

/// A file name (without extension) for an image reference: `docker.io/library/nginx:1` becomes
/// `nginx-1`.
pub fn file_stem(reference: &str) -> String {
    let name = reference.strip_prefix("sha256:").unwrap_or(reference);
    let name = name.rsplit('/').next().unwrap_or(name);
    let stem: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let stem = stem.trim_matches(['-', '.']);
    if stem.is_empty() {
        "image".into()
    } else {
        stem.to_owned()
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| path.display(), |n| Path::new(n).display())
        .to_string()
}

/// Podman answers a tar of plain files with a list of every format it tried.
fn explain_load_error(path: &Path, error: &str) -> String {
    if error.contains("does not match any of the supported image formats") {
        format!(
            "{} is not an image archive. To make an image from a tar of files, use Import a filesystem.",
            file_name(path)
        )
    } else {
        error.to_owned()
    }
}

impl Skie {
    /// Asks where to save these images (by id), then writes them to one archive.
    pub fn save_images(&self, ids: &[String], cx: &mut Context<'_, Self>) {
        let engine = self.engine.read(cx);
        let images = engine.snapshot.images.iter();
        let images: Vec<&Image> = images.filter(|i| ids.contains(&i.id)).collect();
        if let Some(list) = images.iter().find(|i| i.is_manifest_list) {
            // Podman would write the image for this machine's platform and say nothing.
            let name = image_references(list).into_iter().next();
            let name = name.unwrap_or_else(|| list.short_id().to_owned());
            return self.toast_error(
                format!("{name} is for several platforms, which an archive cannot hold. Push it to a registry instead."),
                cx,
            );
        }
        // All names go in, so that loading the archive brings all of them back.
        let references: Vec<String> = images
            .iter()
            .flat_map(|i| {
                let names = image_references(i);
                if names.is_empty() {
                    vec![i.id.clone()]
                } else {
                    names
                }
            })
            .collect();
        let (what, stem) = match (images.as_slice(), references.first()) {
            ([], _) | (_, None) => return,
            ([_], Some(name)) => (format!("image {name}"), file_stem(name)),
            (many, _) => (format!("{} images", many.len()), "images".to_owned()),
        };
        let keys = images.iter().map(|i| format!("image:{}", i.id)).collect();
        Self::save_as(&stem, format!("Save {what}"), keys, cx, move |c, path| {
            c.save_images_to(&references, path)
        });
    }

    pub fn export_button(
        container: &Container,
        busy: bool,
        cx: &Context<'_, Self>,
    ) -> gpui::Stateful<Div> {
        let (id, name) = (container.id.clone(), container.name().to_owned());
        button("d-export", "Export…", Kind::Subtle, busy).on_click(cx.listener(
            move |_, _: &ClickEvent, _, cx| {
                let cid = id.clone();
                Self::save_as(
                    &file_stem(&name),
                    format!("Export container {name}"),
                    vec![format!("container:{id}")],
                    cx,
                    move |c, path| c.export_container_to(&cid, path),
                );
            },
        ))
    }

    /// Asks where to save a volume's files, then writes them there.
    pub fn export_volume(name: String, cx: &Context<'_, Self>) {
        Self::save_as(
            &file_stem(&name),
            format!("Export volume {name}"),
            vec![format!("volume:{name}")],
            cx,
            move |c, path| c.export_volume_to(&name, path),
        );
    }

    /// Unpacks the picked archive into the volume, now that the user has confirmed it.
    pub fn import_volume(&mut self, name: String, cx: &mut Context<'_, Self>) {
        let Some(path) = self.res.volume_import.take() else {
            return;
        };
        self.engine.update(cx, |e, cx| {
            let title = format!("Import {} into volume {name}", file_name(&path));
            let key = format!("volume:{name}");
            e.run_task(title, vec![key], cx, move |c| {
                c.import_volume_from(&name, &path)
            });
        });
        cx.notify();
    }

    /// Asks before unpacking an archive over what a volume holds.
    pub fn volume_import_question(
        &self,
        name: &str,
        busy: bool,
        cx: &Context<'_, Self>,
    ) -> Option<Div> {
        let path = self.res.volume_import.as_ref()?;
        let volume = name.to_owned();
        Some(
            card()
                .flex_none()
                .child(div().text_sm().child(format!(
                    "Unpack {} into {name}? Files in the volume with the same names are replaced. This cannot be undone.",
                    file_name(path)
                )))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("vd-import-go", "Import", Kind::Primary, busy).on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.import_volume(volume.clone(), cx);
                                }),
                            ),
                        )
                        .child(
                            button("vd-import-cancel", "Cancel", Kind::Subtle, false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.res.volume_import = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                ),
        )
    }

    /// Asks for a file, then runs `write` with it as a task.
    fn save_as(
        stem: &str,
        title: String,
        keys: Vec<String>,
        cx: &Context<'_, Self>,
        write: impl FnOnce(&Client, &Path) -> skie_podman::Result<u64> + Send + 'static,
    ) {
        let dir = skie_podman::home_dir().unwrap_or_else(std::env::temp_dir);
        let picked = cx.prompt_for_new_path(&dir, Some(&format!("{stem}.tar")));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = picked.await else {
                return;
            };
            this.update(cx, |this, cx| {
                let title = format!("{title} to {}", file_name(&path));
                // Something else may have started while the dialog was open.
                if keys.iter().any(|k| this.engine.read(cx).is_busy(k)) {
                    let error = "Nothing was saved: something else is still being done with it. Try again in a moment.";
                    return this.toast_error(error, cx);
                }
                this.engine.update(cx, |e, cx| {
                    e.run_task(title, keys, cx, move |c| write(&c, &path).map(|_| ()));
                });
            })
            .ok();
        })
        .detach();
    }

    /// Loads image archives, one task each, and shows the image list they end up in.
    pub fn load_archives(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        for path in paths {
            self.engine.update(cx, |e, cx| {
                let title = format!("Load images from {}", file_name(&path));
                let key = format!("load:{}", path.display());
                e.run_task(title, vec![key], cx, move |c| {
                    c.load_images_from(&path)
                        .map(|_| ())
                        .map_err(|e| explain_load_error(&path, &e.to_string()))
                });
            });
        }
        self.go(Route::Page(Page::Images), window, cx);
    }

    pub fn submit_import(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(form) = &self.res.import_form else {
            return;
        };
        let read = |s: &Entity<InputState>| s.read(cx).value().trim().to_owned();
        let path = PathBuf::from(read(&form.file));
        let name = split_image_name(&read(&form.name));
        let (repo, tag) = match name {
            _ if path.as_os_str().is_empty() => {
                return self.toast_error("Choose a tar file to import", cx);
            }
            _ if !path.is_file() => {
                return self.toast_error(format!("{} is not a file", path.display()), cx);
            }
            Err(e) => return self.toast_error(e, cx),
            Ok(name) => name,
        };
        let reference = format!("{repo}:{tag}");
        self.engine.update(cx, |e, cx| {
            let title = format!("Import {} as {reference}", file_name(&path));
            let key = format!("import:{reference}");
            e.run_task(title, vec![key], cx, move |c| {
                c.import_image_from(&path, &reference).map(|_| ())
            });
        });
        self.go(Route::Page(Page::Images), window, cx);
    }

    /// Opens the native file chooser and hands over what was picked, if anything.
    pub fn pick_files(
        multiple: bool,
        window: &Window,
        cx: &Context<'_, Self>,
        done: impl FnOnce(&mut Self, Vec<PathBuf>, &mut Window, &mut Context<'_, Self>) + 'static,
    ) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple,
            prompt: Some("Choose".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await {
                this.update_in(cx, |this, window, cx| done(this, paths, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub fn image_load(&self, engine: &Engine, cx: &Context<'_, Self>) -> Div {
        let back = button("load-back", "← Images", Kind::Subtle, false).on_click(cx.listener(
            |this, _: &ClickEvent, window, cx| this.go(Route::Page(Page::Images), window, cx),
        ));
        if !engine.is_running() {
            return page("Load or import", None, back, self.offline(engine, cx));
        }
        let heading = |title: &str, text: &str| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::text_dim())
                        .child(text.to_owned()),
                )
        };
        let load = form_card()
            .flex_none()
            .child(heading(
                "Load images",
                "From archives made with Save, podman save or docker save. Names, layers and settings are kept.",
            ))
            .child(
                div().flex().child(
                    button("load-choose", "Choose archives…", Kind::Primary, false).on_click(
                        cx.listener(|_, _: &ClickEvent, window, cx| {
                            Self::pick_files(true, window, cx, Self::load_archives);
                        }),
                    ),
                ),
            );
        let import = self.res.import_form.as_ref().map(|form| {
            form_card()
                .flex_none()
                .child(heading(
                    "Import a filesystem",
                    "Makes a one-layer image from a tar of files, such as an exported container. It has no command, so give one when you run it.",
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .child("Tar file"),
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
                                    button("import-choose", "Choose file…", Kind::Subtle, false)
                                        .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                                            Self::pick_files(
                                                false,
                                                window,
                                                cx,
                                                Self::set_import_file,
                                            );
                                        })),
                                ),
                        ),
                )
                .child(form_field(
                    "Image name",
                    "name:tag for the new image.",
                    &form.name,
                ))
                .child(div().flex().child(
                    button("import-go", "Import", Kind::Primary, false).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| this.submit_import(window, cx),
                    )),
                ))
        });
        page(
            "Load or import",
            Some("Images from files on this computer".into()),
            back,
            div()
                .id("load-scroll")
                .flex()
                .flex_col()
                .gap_4()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(load)
                .children(import),
        )
    }

    /// Fills in the picked file, and a name from it when none was typed yet.
    pub fn set_import_file(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (Some(form), Some(path)) = (&self.res.import_form, paths.into_iter().next()) else {
            return;
        };
        if form.name.read(cx).value().trim().is_empty() {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let name = format!("localhost/{}:latest", file_stem(&stem).to_lowercase());
            form.name.update(cx, |s, cx| s.set_value(name, window, cx));
        }
        form.file.update(cx, |s, cx| {
            s.set_value(path.display().to_string(), window, cx);
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_stems_come_from_the_last_part_of_the_name() {
        assert_eq!(
            file_stem("docker.io/library/nginx:1.27-alpine"),
            "nginx-1.27-alpine"
        );
        assert_eq!(file_stem("localhost:5000/team/app:2"), "app-2");
        assert_eq!(file_stem("sha256:0123abcd"), "0123abcd");
        assert_eq!(file_stem("../..:"), "image");
        assert_eq!(file_stem("my web"), "my-web");
    }

    #[test]
    fn loading_a_plain_tar_points_to_import() {
        let podman = "Podman returned HTTP 500: unable to load image: payload does not match any of the supported image formats:\n * oci: open index.json";
        let shown = explain_load_error(Path::new("/x/web.tar"), podman);
        assert!(
            shown.starts_with("web.tar is not an image archive."),
            "{shown}"
        );
        assert_eq!(
            explain_load_error(Path::new("/x/web.tar"), "no space"),
            "no space"
        );
    }

    #[test]
    fn untagged_images_have_no_references() {
        let image = Image {
            repo_tags: vec!["<none>:<none>".into(), "localhost/a:1".into()],
            ..Image::default()
        };
        assert_eq!(image_references(&image), ["localhost/a:1"]);
        assert!(image_references(&Image::default()).is_empty());
    }
}
