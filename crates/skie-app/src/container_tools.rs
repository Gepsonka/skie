//! On a container's page: rename it, save it as an image, and its Processes tab.

use std::time::Duration;

use gpui::{ClickEvent, Context, Div, Entity, Window, div, prelude::*};
use gpui_component::input::{Input, InputEvent, InputState};
use skie_podman::{Processes, models::Container, split_image_name};

use crate::{
    app::{Route, Skie},
    engine::Engine,
    resources::input,
    theme,
    ui::{Kind, W, button, empty, table, table_header, table_row, text_cell},
};

const REFRESH: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NameFor {
    /// A new name for the container.
    Container,
    /// The image to save it as.
    Image,
}

/// The question for a name that is open above the container's page.
pub struct NameForm {
    pub what: NameFor,
    pub name: Entity<InputState>,
}

/// `1h2m3.4567s` without the part nobody can read.
fn whole_seconds(elapsed: &str) -> String {
    let Some((whole, fraction)) = elapsed.split_once('.') else {
        return elapsed.to_owned();
    };
    let unit = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
    format!("{whole}{unit}")
}

impl Skie {
    /// Rename, save as image and export: what is not about the container's state.
    pub fn container_tools(
        container: &Container,
        busy: bool,
        cx: &Context<'_, Self>,
    ) -> [gpui::Stateful<Div>; 3] {
        let ask = |id: &'static str, label: &str, what: NameFor| {
            let name = container.name().to_owned();
            button(id, label, Kind::Subtle, busy).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| this.ask_name(what, &name, window, cx),
            ))
        };
        [
            ask("d-rename", "Rename…", NameFor::Container),
            ask("d-commit", "Save as image…", NameFor::Image),
            Self::export_button(container, busy, cx),
        ]
    }

    fn ask_name(
        &mut self,
        what: NameFor,
        container: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.res.name_form.as_ref().is_some_and(|f| f.what == what) {
            self.res.name_form = None;
            return cx.notify();
        }
        let name = match what {
            NameFor::Container => {
                let name = input(window, cx, "e.g. web");
                name.update(cx, |s, cx| s.set_value(container.to_owned(), window, cx));
                name
            }
            NameFor::Image => input(window, cx, "e.g. localhost/myapp:1.0"),
        };
        cx.subscribe_in(&name, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_name(window, cx);
            }
        })
        .detach();
        name.update(cx, |s, cx| s.focus(window, cx));
        self.res.notice = None;
        self.res.name_form = Some(NameForm { what, name });
        cx.notify();
    }

    /// The question itself, while it is open.
    pub fn name_bar(&self, busy: bool, cx: &Context<'_, Self>) -> Option<Div> {
        let form = self.res.name_form.as_ref()?;
        let (go, hint) = match form.what {
            NameFor::Container => (
                "Rename",
                "Letters, digits, _ . and -, starting with a letter or digit.",
            ),
            NameFor::Image => (
                "Save as image",
                "Holds the container's files and settings, but not its volumes. A running container is paused meanwhile. If an image has this name, the name moves to the new one.",
            ),
        };
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .px_4()
                .py_2()
                .rounded_lg()
                .bg(theme::surface())
                .border_2()
                .border_color(theme::border())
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
                                .child(Input::new(&form.name).border_2()),
                        )
                        .child(
                            button("name-go", go, Kind::Primary, busy).on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| {
                                    this.submit_name(window, cx);
                                },
                            )),
                        )
                        .child(
                            button("name-cancel", "Cancel", Kind::Subtle, false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.res.name_form = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(div().text_xs().text_color(theme::text_faint()).child(hint)),
        )
    }

    fn submit_name(&self, window: &Window, cx: &mut Context<'_, Self>) {
        let (Some(form), Route::Container(id)) = (&self.res.name_form, &self.route) else {
            return;
        };
        let name = form.name.read(cx).value().trim().to_owned();
        let what = form.what;
        let valid = match what {
            NameFor::Container => check_container_name(&name, id, self.engine.read(cx)),
            NameFor::Image => split_image_name(&name).map(|_| ()),
        };
        if let Err(e) = valid {
            return self.toast_error(e, cx);
        }
        let (key, route) = (format!("container:{id}"), self.route.clone());
        let (id, wanted) = (id.clone(), name.clone());
        self.res_op(
            key,
            window,
            cx,
            move |c| match what {
                NameFor::Container => c.rename_container(&id, &wanted),
                NameFor::Image => c.commit_container(&id, &wanted),
            },
            move |this, (), _, cx| {
                // Saving can take a while; don't touch what is open on some other page.
                if this.route == route {
                    this.res.name_form = None;
                    this.res.notice = Some(match what {
                        NameFor::Container => format!("Renamed to {name}."),
                        NameFor::Image => format!("Saved as the image {name}."),
                    });
                }
                cx.notify();
            },
        );
    }

    /// Keeps the list up to date while the tab is open.
    pub fn watch_processes(&mut self, cx: &Context<'_, Self>) {
        let Route::Container(id) = self.route.clone() else {
            return;
        };
        self.detail.processes = None;
        self.detail.processes_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let client = this.update(cx, |this, cx| {
                    let engine = this.engine.read(cx);
                    let mut containers = engine.snapshot.containers.iter();
                    let running = containers.any(|c| c.id == id && c.is_running());
                    engine.client().filter(|_| running)
                });
                let Ok(client) = client else { return };
                let listed = match client {
                    None => None,
                    Some(client) => {
                        let id = id.clone();
                        let work = async move { client.processes(&id) };
                        Some(cx.background_executor().spawn(work).await)
                    }
                };
                let shown = this.update(cx, |this, cx| {
                    this.detail.processes = listed.map(|r| r.map_err(|e| e.to_string()));
                    cx.notify();
                });
                if shown.is_err() {
                    return;
                }
                cx.background_executor().timer(REFRESH).await;
            }
        }));
    }

    pub fn processes_tab(&self, running: bool) -> Div {
        if !running {
            return empty(
                "This container is not running",
                "Its processes are listed here while it runs.",
            );
        }
        match &self.detail.processes {
            None => empty("Loading processes…", ""),
            Some(Err(e)) => empty("Couldn't list the processes", e),
            Some(Ok(list)) => process_table(list),
        }
    }
}

fn process_table(found: &Processes) -> Div {
    let last = found.titles.len().saturating_sub(1);
    let columns: Vec<(&str, W)> = found
        .titles
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let width = if i == last { W::Flex } else { W::Fixed(90.) };
            (title.as_str(), width)
        })
        .collect();
    let rows = found
        .processes
        .iter()
        .map(|process| {
            let cells = columns.iter().zip(process).map(|(&(title, width), value)| {
                let value = match title {
                    "ELAPSED" | "TIME" => whole_seconds(value),
                    _ => value.clone(),
                };
                text_cell(width, value)
            });
            table_row().children(cells)
        })
        .collect();
    table("processes-table", table_header(&columns), rows)
}

fn check_container_name(name: &str, id: &str, engine: &Engine) -> Result<(), String> {
    if name.is_empty() {
        return Err("Enter a name for the container".into());
    }
    let mut containers = engine.snapshot.containers.iter();
    if containers.any(|c| c.id != id && c.names.iter().any(|n| n == name)) {
        return Err(format!("There already is a container called {name}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_times_are_cut_to_whole_units() {
        for (from, to) in [
            ("460.795618ms", "460ms"),
            ("1h2m3.4567s", "1h2m3s"),
            ("0s", "0s"),
        ] {
            assert_eq!(whole_seconds(from), to);
        }
    }
}
