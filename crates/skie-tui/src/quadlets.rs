//! The Quadlets page: containers, pods, volumes and more, run as systemd services.
//!
//! Quadlets are small files that Podman's generator turns into units, so this page works with
//! the machine's systemd, not the Podman API: it works while the engine is down, as long as
//! there is somewhere to run `systemctl` (this computer on Linux, else a running machine).

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_quadlet::manager::UnitAction;
use skie_quadlet::model::Quadlet;

use crate::engine::Command;
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, dispatch};
use crate::quadlet_worker::{QuadletCommand, QuadletList, QuadletView, unit_of};

impl Row for Quadlet {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.name)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        [
            self.name.as_str(),
            self.status.as_str(),
            self.app.as_str(),
            self.kind().map_or("", skie_quadlet::Kind::label),
        ]
        .iter()
        .any(|field| field.to_lowercase().contains(needle))
    }
}

/// The page's state: the list, and the last answer to a listing request.
#[derive(Debug, Default)]
pub struct QuadletsState {
    list: ListState,
    /// `None` until the first answer.
    loaded: Option<Result<QuadletList, String>>,
}

impl QuadletsState {
    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// The quadlets, the reason they could not be listed, or `None` while waiting.
    #[must_use]
    pub const fn loaded(&self) -> Option<&Result<QuadletList, String>> {
        self.loaded.as_ref()
    }

    /// A listing arrived.
    pub fn apply(&mut self, result: Result<QuadletList, String>) {
        self.loaded = Some(result);
    }

    /// The command that lists the quadlets; sent whenever the page is shown.
    #[must_use]
    pub const fn on_show() -> Command {
        Command::Quadlet(QuadletCommand::List)
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageKey {
        let Some(Ok(found)) = &self.loaded else {
            // Nothing to act on yet (or nowhere to run them): only a retry makes sense.
            return match key.code {
                KeyCode::Char('R') | KeyCode::F(5) => PageKey::Command(Self::on_show()),
                _ => PageKey::Ignored,
            };
        };
        match dispatch(
            &mut self.list,
            key,
            &found.quadlets,
            |name, _| Command::Quadlet(QuadletCommand::Remove { name }),
            None,
            own_key,
        ) {
            // Refreshing here means listing the quadlets, not the containers.
            PageKey::Command(Command::Refresh) => PageKey::Command(Self::on_show()),
            other => other,
        }
    }
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Quadlet]) -> PageKey {
    match key.code {
        KeyCode::Char('n') => PageKey::Form(FormKind::Quadlet),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Char('s') => act(list, all, UnitAction::Start),
        KeyCode::Char('x') => act(list, all, UnitAction::Stop),
        KeyCode::Char('r') => act(list, all, UnitAction::Restart),
        KeyCode::Char('e') => list.selected(all).map_or(PageKey::Handled, |quadlet| {
            PageKey::Command(Command::Quadlet(QuadletCommand::Read {
                name: quadlet.name.clone(),
            }))
        }),
        KeyCode::Enter | KeyCode::Char('i') => view(list, all, QuadletView::Definition),
        KeyCode::Char('u') => view(list, all, QuadletView::Generated),
        KeyCode::Char('t') => view(list, all, QuadletView::Status),
        KeyCode::Char('o') => view(list, all, QuadletView::Logs),
        _ => PageKey::Ignored,
    }
}

/// Start, stop or restart the selected quadlet's unit.
fn act(list: &ListState, all: &[Quadlet], action: UnitAction) -> PageKey {
    list.selected(all).map_or(PageKey::Handled, |quadlet| {
        PageKey::Command(Command::Quadlet(QuadletCommand::Unit {
            action,
            name: quadlet.name.clone(),
            unit: unit_of(quadlet),
        }))
    })
}

/// Open a viewer on one aspect of the selected quadlet.
fn view(list: &ListState, all: &[Quadlet], view: QuadletView) -> PageKey {
    list.selected(all)
        .map_or(PageKey::Handled, |quadlet| PageKey::Text {
            id: format!("quadlet-{}:{}", view.label(), quadlet.name),
            name: quadlet.name.clone(),
            label: view.label(),
            command: Command::Quadlet(QuadletCommand::Text {
                key: format!("quadlet-{}:{}", view.label(), quadlet.name),
                name: quadlet.name.clone(),
                unit: unit_of(quadlet),
                view,
            }),
        })
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_quadlet::manager::UnitAction;
    use skie_quadlet::model::Quadlet;

    use super::QuadletsState;
    use crate::engine::Command;
    use crate::forms::FormKind;
    use crate::list::{Mode, PageKey};
    use crate::quadlet_worker::{QuadletCommand, QuadletList, QuadletView};

    fn quadlet(name: &str, status: &str) -> Quadlet {
        Quadlet {
            name: name.to_owned(),
            unit_name: String::new(),
            path: String::new(),
            status: status.to_owned(),
            app: String::new(),
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn with(quadlets: Vec<Quadlet>) -> QuadletsState {
        let mut state = QuadletsState::default();
        state.apply(Ok(QuadletList {
            quadlets,
            place: "this computer".to_owned(),
        }));
        state
    }

    fn command(command: QuadletCommand) -> PageKey {
        PageKey::Command(Command::Quadlet(command))
    }

    #[test]
    fn before_a_listing_only_a_retry_is_possible() {
        let mut state = QuadletsState::default();
        assert_eq!(
            state.handle_key(key(KeyCode::Char('R'))),
            PageKey::Command(QuadletsState::on_show()),
            "R lists again"
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('s'))),
            PageKey::Ignored,
            "nothing to start"
        );
        state.apply(Err("no machine".to_owned()));
        assert_eq!(
            state.handle_key(key(KeyCode::Char('d'))),
            PageKey::Ignored,
            "an error leaves nothing to act on"
        );
    }

    #[test]
    fn s_x_and_r_act_on_the_selected_quadlets_unit() {
        let mut state = with(vec![quadlet("web.container", "active/running")]);
        for (code, action) in [
            ('s', UnitAction::Start),
            ('x', UnitAction::Stop),
            ('r', UnitAction::Restart),
        ] {
            assert_eq!(
                state.handle_key(key(KeyCode::Char(code))),
                command(QuadletCommand::Unit {
                    action,
                    name: "web.container".to_owned(),
                    unit: "web.service".to_owned(),
                }),
                "{code}"
            );
        }
    }

    #[test]
    fn a_reported_unit_name_wins_over_the_naming_rule() {
        let mut named = quadlet("data.volume", "inactive/dead");
        "my-data.service".clone_into(&mut named.unit_name);
        let mut state = with(vec![named]);
        assert_eq!(
            state.handle_key(key(KeyCode::Char('s'))),
            command(QuadletCommand::Unit {
                action: UnitAction::Start,
                name: "data.volume".to_owned(),
                unit: "my-data.service".to_owned(),
            }),
            "the listing's unit is used"
        );
    }

    #[test]
    fn the_view_keys_open_text_viewers_with_distinct_ids() {
        let mut state = with(vec![quadlet("web.container", "")]);
        let mut ids = Vec::new();
        for (code, wanted) in [
            (KeyCode::Enter, QuadletView::Definition),
            (KeyCode::Char('u'), QuadletView::Generated),
            (KeyCode::Char('t'), QuadletView::Status),
            (KeyCode::Char('o'), QuadletView::Logs),
        ] {
            let PageKey::Text {
                id,
                label,
                command:
                    Command::Quadlet(QuadletCommand::Text {
                        key, view, unit, ..
                    }),
                ..
            } = state.handle_key(key(code))
            else {
                panic!("{code:?} should open a viewer");
            };
            assert_eq!(view, wanted, "{code:?}");
            assert_eq!(label, wanted.label(), "the tab is named after the view");
            assert_eq!(id, key, "the viewer waits for the id the reply carries");
            assert_eq!(unit, "web.service", "the unit is passed along");
            ids.push(id);
        }
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 4, "each view has its own id");
    }

    #[test]
    fn e_reads_the_file_so_it_can_be_edited_and_n_opens_the_form() {
        let mut state = with(vec![quadlet("web.container", "")]);
        assert_eq!(
            state.handle_key(key(KeyCode::Char('e'))),
            command(QuadletCommand::Read {
                name: "web.container".to_owned()
            }),
            "e reads"
        );
        assert_eq!(
            state.handle_key(key(KeyCode::Char('n'))),
            PageKey::Form(FormKind::Quadlet),
            "n creates"
        );
    }

    #[test]
    fn removing_asks_first_and_then_removes_by_file_name() {
        let mut state = with(vec![quadlet("web.container", "")]);
        assert_eq!(
            state.handle_key(key(KeyCode::Char('d'))),
            PageKey::Handled,
            "d only asks"
        );
        assert!(matches!(
            state.list().mode(),
            Mode::ConfirmRemove { name, .. } if name == "web.container"
        ));
        assert_eq!(
            state.handle_key(key(KeyCode::Char('y'))),
            command(QuadletCommand::Remove {
                name: "web.container".to_owned()
            }),
            "y removes"
        );
    }

    #[test]
    fn the_filter_matches_name_state_and_kind() {
        let mut state = with(vec![
            quadlet("web.container", "active/running"),
            quadlet("data.volume", "inactive/dead"),
        ]);
        state.handle_key(key(KeyCode::Char('/')));
        for letter in "volume".chars() {
            state.handle_key(key(KeyCode::Char(letter)));
        }
        let Some(Ok(found)) = state.loaded() else {
            panic!("loaded");
        };
        let shown = state.list().visible(&found.quadlets);
        assert_eq!(shown.len(), 1, "only the volume matches");
        assert_eq!(
            shown.first().map(|found| found.name.as_str()),
            Some("data.volume")
        );
    }

    #[test]
    fn refresh_lists_quadlets_not_containers() {
        let mut state = with(vec![quadlet("web.container", "")]);
        assert_eq!(
            state.handle_key(key(KeyCode::Char('R'))),
            PageKey::Command(QuadletsState::on_show()),
            "R"
        );
    }
}
