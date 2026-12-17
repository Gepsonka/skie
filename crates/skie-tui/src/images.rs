//! The Images page: the shared list behaviour plus pulling and removing images.
//!
//! Pure like [`crate::containers`]: key presses and an image list in, [`Command`]s out.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use skie_podman::models::Image;

use crate::cluster_worker::ClusterCommand;
use crate::engine::Command;
use crate::forms::FormKind;
use crate::list::{ListKey, ListState, Mode, PageKey as KeyResult, Row};

impl Row for Image {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.id)
    }

    fn label(&self) -> String {
        let (repository, tag) = self.primary_tag();
        format!("{repository}:{tag}")
    }

    fn matches(&self, needle: &str) -> bool {
        self.repo_tags
            .iter()
            .chain(&self.names)
            .map(String::as_str)
            .chain([self.short_id()])
            .any(|field| field.to_lowercase().contains(needle))
    }
}

/// Selection, filter and prompt state for the image list.
#[derive(Debug, Default)]
pub struct ImagesView {
    list: ListState,
}

impl ImagesView {
    /// The current prompt state.
    #[must_use]
    pub const fn mode(&self) -> &Mode {
        self.list.mode()
    }

    /// The filter text, empty when none is set.
    #[must_use]
    pub fn filter(&self) -> &str {
        self.list.filter()
    }

    /// The images matching the filter, sorted by name.
    #[must_use]
    pub fn visible<'a>(&self, all: &'a [Image]) -> Vec<&'a Image> {
        self.list.visible(all)
    }

    /// The row to highlight in `rows`, if there are any.
    #[must_use]
    pub fn selected_index(&self, rows: &[&Image]) -> Option<usize> {
        self.list.selected_index(rows)
    }

    /// The image under the cursor.
    #[must_use]
    pub fn selected<'a>(&self, all: &'a [Image]) -> Option<&'a Image> {
        self.list.selected(all)
    }

    /// Handle one key press against the current image list.
    pub fn handle_key(&mut self, key: KeyEvent, all: &[Image]) -> KeyResult {
        match self.list.handle_key(key, all) {
            ListKey::Handled | ListKey::Prune => KeyResult::Handled,
            ListKey::Refresh => KeyResult::Command(Command::Refresh),
            ListKey::Remove { id, name } => KeyResult::Command(Command::RemoveImage { id, name }),
            ListKey::Submitted(reference) => KeyResult::Command(Command::PullImage { reference }),
            ListKey::Unhandled => self.browsing_key(key, all),
        }
    }

    fn browsing_key(&mut self, key: KeyEvent, all: &[Image]) -> KeyResult {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return KeyResult::Ignored;
        }
        match key.code {
            KeyCode::Char('p') => self.list.start_prompt(),
            KeyCode::Char('d') => self.list.ask_remove(all),
            KeyCode::Char('L') => {
                return self.selected(all).map_or(KeyResult::Handled, |image| {
                    // Podman can save an image by id too, so a dangling one works.
                    let reference = if image.repo_tags.is_empty() && image.names.is_empty() {
                        image.id.clone()
                    } else {
                        Row::label(image)
                    };
                    KeyResult::Command(Command::Cluster(ClusterCommand::LoadImage { reference }))
                });
            }
            KeyCode::Char('r') | KeyCode::Enter => {
                return self.selected(all).map_or(KeyResult::Handled, |image| {
                    // A dangling image has no name to run by, only its id.
                    let reference = if image.repo_tags.is_empty() && image.names.is_empty() {
                        image.id.clone()
                    } else {
                        Row::label(image)
                    };
                    KeyResult::Form(FormKind::Run { image: reference })
                });
            }
            _ => return KeyResult::Ignored,
        }
        KeyResult::Handled
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::models::Image;

    use super::{ImagesView, KeyResult};
    use crate::engine::Command;
    use crate::forms::FormKind;
    use crate::list::Mode;

    fn image(id: &str, tags: &[&str]) -> Image {
        Image {
            id: format!("sha256:{id}"),
            repo_tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            ..Image::default()
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn sample() -> Vec<Image> {
        vec![
            image("bbb111222333", &["docker.io/library/nginx:latest"]),
            image(
                "aaa111222333",
                &["docker.io/library/alpine:3.20", "alpine:edge"],
            ),
            image("ccc111222333", &[]),
        ]
    }

    #[test]
    fn images_sort_by_name_and_untagged_ones_are_listed() {
        let all = sample();
        let view = ImagesView::default();
        let labels: Vec<String> = view
            .visible(&all)
            .iter()
            .map(|row| crate::list::Row::label(*row))
            .collect();
        assert_eq!(
            labels,
            [
                "<none>:<none>",
                "docker.io/library/alpine:3.20",
                "docker.io/library/nginx:latest"
            ],
            "sorted, with the dangling image first"
        );
    }

    #[test]
    fn the_filter_matches_any_tag_and_the_id() {
        let all = sample();
        let mut view = ImagesView::default();
        view.handle_key(key(KeyCode::Char('/')), &all);
        for typed in "edge".chars() {
            view.handle_key(key(KeyCode::Char(typed)), &all);
        }
        assert_eq!(view.visible(&all).len(), 1, "a secondary tag matches");

        view.handle_key(key(KeyCode::Esc), &all);
        view.handle_key(key(KeyCode::Char('/')), &all);
        for typed in "ccc1".chars() {
            view.handle_key(key(KeyCode::Char(typed)), &all);
        }
        assert_eq!(view.visible(&all).len(), 1, "the short id matches");
    }

    #[test]
    fn d_then_y_removes_the_selected_image() {
        let all = sample();
        let mut view = ImagesView::default();
        view.handle_key(key(KeyCode::Char('j')), &all);
        view.handle_key(key(KeyCode::Char('d')), &all);
        assert!(
            matches!(view.mode(), Mode::ConfirmRemove { .. }),
            "asks first"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Char('y')), &all),
            KeyResult::Command(Command::RemoveImage {
                id: "sha256:aaa111222333".to_owned(),
                name: "docker.io/library/alpine:3.20".to_owned(),
            }),
            "y confirms"
        );
    }

    #[test]
    fn p_prompts_for_a_reference_and_enter_pulls_it() {
        let all = sample();
        let mut view = ImagesView::default();
        assert_eq!(
            view.handle_key(key(KeyCode::Char('p')), &all),
            KeyResult::Handled,
            "opens"
        );
        for typed in "redis:7".chars() {
            view.handle_key(key(KeyCode::Char(typed)), &all);
        }
        assert_eq!(
            view.handle_key(key(KeyCode::Enter), &all),
            KeyResult::Command(Command::PullImage {
                reference: "redis:7".to_owned()
            }),
            "enter pulls what was typed"
        );
    }

    #[test]
    fn container_keys_are_not_claimed() {
        let all = sample();
        let mut view = ImagesView::default();
        for code in ['s', 'x', 'i', 'o'] {
            assert_eq!(
                view.handle_key(key(KeyCode::Char(code)), &all),
                KeyResult::Ignored,
                "{code}"
            );
        }
        assert_eq!(
            view.handle_key(key(KeyCode::Enter), &[]),
            KeyResult::Handled,
            "enter with nothing selected"
        );
    }

    #[test]
    fn r_and_enter_open_the_run_form_for_the_selected_image() {
        let all = sample();
        let mut view = ImagesView::default();
        view.handle_key(key(KeyCode::Char('j')), &all);
        let run = |image: &str| {
            KeyResult::Form(FormKind::Run {
                image: image.to_owned(),
            })
        };
        assert_eq!(
            view.handle_key(key(KeyCode::Char('r')), &all),
            run("docker.io/library/alpine:3.20"),
            "r"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Enter), &all),
            run("docker.io/library/alpine:3.20"),
            "enter"
        );
        view.handle_key(key(KeyCode::Char('g')), &all);
        assert_eq!(
            view.handle_key(key(KeyCode::Enter), &all),
            run("sha256:ccc111222333"),
            "an untagged image is run by id"
        );
    }

    #[test]
    fn removing_from_an_empty_list_does_nothing() {
        let mut view = ImagesView::default();
        view.handle_key(key(KeyCode::Char('d')), &[]);
        assert_eq!(*view.mode(), Mode::Browsing, "no prompt without an image");
    }
}
