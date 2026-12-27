//! The Images page: the shared list behaviour plus pulling and removing images.
//!
//! Pure like [`crate::containers`]: key presses and an image list in, [`Command`]s out.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use skie_podman::models::Image;
use skie_podman::{Prune, repository};

use crate::cluster_worker::ClusterCommand;
use crate::detail::Tab;
use crate::engine::{Command, Resource};
use crate::forms::FormKind;
use crate::list::{ListKey, ListState, Mode, PageKey as KeyResult, Row, SortKey};
use crate::ops::Op;
use crate::picker::{Choice, Item, Picker};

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

    fn sort_columns() -> &'static [&'static str] {
        &["name", "newest", "largest"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        match column {
            1 => SortKey::Number(self.created.saturating_neg()),
            2 => SortKey::Number(self.size.saturating_neg()),
            _ => SortKey::Text(Row::label(self).to_lowercase()),
        }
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

    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// Handle one key press against the current image list.
    pub fn handle_key(&mut self, key: KeyEvent, all: &[Image]) -> KeyResult {
        let remove = |id, name| Command::RemoveImage { id, name };
        match self.list.handle_key(key, all) {
            ListKey::Handled | ListKey::Prune => KeyResult::Handled,
            ListKey::Refresh => KeyResult::Command(Command::Refresh),
            ListKey::Remove { id, name } => KeyResult::Command(remove(id, name)),
            ListKey::RemoveMarked(rows) => KeyResult::Commands(
                rows.into_iter()
                    .map(|(id, name)| remove(id, name))
                    .collect(),
            ),
            ListKey::Submitted(reference) => {
                KeyResult::Command(Command::Op(Op::Pull { reference }))
            }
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
            KeyCode::Char('f') => return KeyResult::Form(FormKind::Search),
            KeyCode::Char('T') => {
                let named = self.selected(all).filter(|image| has_name(image));
                return KeyResult::Form(FormKind::Tags {
                    repository: named.map(|image| repository(&reference(image))),
                });
            }
            KeyCode::Char('b') => return KeyResult::Form(FormKind::Build),
            KeyCode::Char('o') => return KeyResult::Form(FormKind::LoadImages),
            KeyCode::Char('I') => return KeyResult::Form(FormKind::ImportImage),
            KeyCode::Char('w') => {
                let references: Vec<String> =
                    self.list.targets(all).into_iter().map(reference).collect();
                if !references.is_empty() {
                    return KeyResult::Form(FormKind::SaveImages { references });
                }
            }
            KeyCode::Char('P') => return prune(all),
            code => {
                return self.selected(all).map_or(KeyResult::Ignored, |image| {
                    selected_key(code, image).unwrap_or(KeyResult::Ignored)
                });
            }
        }
        KeyResult::Handled
    }
}

/// What a key does to the image under the cursor, if anything.
fn selected_key(code: KeyCode, image: &Image) -> Option<KeyResult> {
    let open = |tab| KeyResult::Open {
        resource: Resource::Image,
        id: image.id.clone(),
        name: Row::label(image),
        tab,
    };
    Some(match code {
        KeyCode::Enter | KeyCode::Char('v') => open(Tab::Summary),
        KeyCode::Char('i') => open(Tab::Inspect),
        KeyCode::Char('y') => open(Tab::History),
        KeyCode::Char('r') => KeyResult::Form(FormKind::Run {
            image: reference(image),
        }),
        KeyCode::Char('t') => KeyResult::Form(FormKind::Tag {
            source: reference(image),
        }),
        KeyCode::Char('u') if has_name(image) => KeyResult::Form(FormKind::Push {
            source: reference(image),
        }),
        KeyCode::Char('u') => {
            KeyResult::Refused("Give the image a name first (t), so it can be pushed".to_owned())
        }
        KeyCode::Char('L') => KeyResult::Command(Command::Cluster(ClusterCommand::LoadImage {
            reference: reference(image),
        })),
        _ => return None,
    })
}

const fn has_name(image: &Image) -> bool {
    !(image.repo_tags.is_empty() && image.names.is_empty())
}

/// What to call an image by: its name, or its id when it is dangling.
fn reference(image: &Image) -> String {
    if has_name(image) {
        Row::label(image)
    } else {
        image.id.clone()
    }
}

/// Offer the two ways of removing images nothing uses.
fn prune(all: &[Image]) -> KeyResult {
    let unused = |image: &&Image| image.containers <= 0;
    let count = |named_too: bool| {
        all.iter()
            .filter(unused)
            .filter(|image| named_too || !has_name(image))
            .count()
    };
    let item = |what: Prune, label: &str, number: usize| {
        Item::new(
            label,
            crate::fmt::count(number, "image"),
            Choice::Ask {
                question: format!("Remove {}?", crate::fmt::count(number, "image")),
                command: Command::Op(Op::Prune(what)),
            },
        )
    };
    KeyResult::Pick(Picker::new(
        "Remove images",
        vec![
            item(Prune::UntaggedImages, "Without a name", count(false)),
            item(
                Prune::UnusedImages,
                "Every image no container uses",
                count(true),
            ),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::models::Image;

    use super::{ImagesView, KeyResult};
    use crate::engine::Command;
    use crate::forms::FormKind;
    use crate::list::Mode;
    use crate::ops::Op;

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
            KeyResult::Command(Command::Op(Op::Pull {
                reference: "redis:7".to_owned()
            })),
            "enter pulls what was typed"
        );
    }

    #[test]
    fn t_asks_which_images_tags_to_list_starting_with_the_selected_one() {
        let mut view = ImagesView::default();
        let asked = |repository: Option<&str>| {
            KeyResult::Form(FormKind::Tags {
                repository: repository.map(str::to_owned),
            })
        };
        let all = sample();
        assert_eq!(
            view.handle_key(key(KeyCode::Char('T')), &all),
            asked(None),
            "the first one has no name"
        );
        view.handle_key(key(KeyCode::Down), &all);
        assert_eq!(
            view.handle_key(key(KeyCode::Char('T')), &all),
            asked(Some("docker.io/library/alpine")),
            "without its tag"
        );
        assert_eq!(
            view.handle_key(key(KeyCode::Char('T')), &[]),
            asked(None),
            "any image can be named"
        );
    }

    #[test]
    fn container_keys_are_not_claimed() {
        let all = sample();
        let mut view = ImagesView::default();
        for code in ['s', 'x', 'z', 'K'] {
            assert_eq!(
                view.handle_key(key(KeyCode::Char(code)), &all),
                KeyResult::Ignored,
                "{code}"
            );
        }
        assert_eq!(
            view.handle_key(key(KeyCode::Char('d')), &[]),
            KeyResult::Handled,
            "d with nothing selected"
        );
    }

    #[test]
    fn r_opens_the_run_form_for_the_selected_image() {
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
        view.handle_key(key(KeyCode::Char('g')), &all);
        assert_eq!(
            view.handle_key(key(KeyCode::Char('r')), &all),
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

    #[test]
    fn an_image_needs_a_name_before_it_can_be_pushed() {
        let all = sample();
        let mut view = ImagesView::default();
        assert!(
            matches!(
                view.handle_key(key(KeyCode::Char('u')), &all),
                KeyResult::Refused(_)
            ),
            "the first has none"
        );
        view.handle_key(key(KeyCode::Char('j')), &all);
        assert_eq!(
            view.handle_key(key(KeyCode::Char('u')), &all),
            KeyResult::Form(FormKind::Push {
                source: "docker.io/library/alpine:3.20".to_owned()
            })
        );
    }

    #[test]
    fn cleaning_up_offers_unnamed_or_all_unused_images() {
        let mut all = sample();
        for image in all.iter_mut().take(1) {
            image.containers = 1;
        }
        let mut view = ImagesView::default();
        let KeyResult::Pick(picker) = view.handle_key(key(KeyCode::Char('P')), &all) else {
            panic!("a choice");
        };
        let notes: Vec<&str> = picker
            .visible()
            .iter()
            .map(|item| item.note.as_str())
            .collect();
        assert_eq!(notes, ["1 image", "2 images"], "nginx is in use");
    }
}
