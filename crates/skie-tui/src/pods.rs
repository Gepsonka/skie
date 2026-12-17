//! The Pods page: the shared list behaviour plus starting, stopping and removing pods.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::models::Pod;

use crate::engine::{Command, PodAction, Resource};
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, dispatch};

impl Row for Pod {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.id)
    }

    fn label(&self) -> String {
        self.name.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        [self.name.as_str(), self.short_id(), self.status.as_str()]
            .iter()
            .any(|field| field.to_lowercase().contains(needle))
    }
}

/// Whether the pod is up, as far as starting and stopping are concerned.
#[must_use]
pub fn is_running(pod: &Pod) -> bool {
    pod.status.eq_ignore_ascii_case("running")
}

/// Handle one key press against the current pod list.
pub fn handle_key(list: &mut ListState, key: KeyEvent, all: &[Pod]) -> PageKey {
    dispatch(
        list,
        key,
        all,
        |id, name| Command::Pod {
            action: PodAction::Remove,
            id,
            name,
        },
        None,
        own_key,
    )
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Pod]) -> PageKey {
    match key.code {
        KeyCode::Char('s') => act(list, all, PodAction::Start),
        KeyCode::Char('x') => act(list, all, PodAction::Stop),
        KeyCode::Char('n') => PageKey::Form(FormKind::Pod),
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Enter | KeyCode::Char('i') => {
            list.selected(all)
                .map_or(PageKey::Handled, |pod| PageKey::Open {
                    resource: Resource::Pod,
                    id: pod.id.clone(),
                    name: pod.name.clone(),
                })
        }
        _ => PageKey::Ignored,
    }
}

/// Turn `action` into a command for the selected pod, if it makes sense for its state.
fn act(list: &ListState, all: &[Pod], action: PodAction) -> PageKey {
    let Some(pod) = list.selected(all) else {
        return PageKey::Handled;
    };
    let applicable = match action {
        PodAction::Start => !is_running(pod),
        // A degraded pod has some containers up, which are what stopping would stop.
        PodAction::Stop => is_running(pod) || pod.status.eq_ignore_ascii_case("degraded"),
        PodAction::Remove => true,
    };
    if applicable {
        PageKey::Command(Command::Pod {
            action,
            id: pod.id.clone(),
            name: pod.name.clone(),
        })
    } else {
        PageKey::Handled
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_podman::models::Pod;

    use super::handle_key;
    use crate::engine::{Command, PodAction};
    use crate::list::{ListState, Mode, PageKey};

    fn pod(id: &str, name: &str, status: &str) -> Pod {
        Pod {
            id: id.to_owned(),
            name: name.to_owned(),
            status: status.to_owned(),
            ..Pod::default()
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn sample() -> Vec<Pod> {
        vec![
            pod("p2", "worker", "Exited"),
            pod("p1", "api", "Running"),
            pod("p3", "cache", "Degraded"),
        ]
    }

    fn command(action: PodAction, id: &str, name: &str) -> PageKey {
        PageKey::Command(Command::Pod {
            action,
            id: id.to_owned(),
            name: name.to_owned(),
        })
    }

    #[test]
    fn start_applies_to_pods_that_are_not_running() {
        let all = sample();
        let mut list = ListState::default();
        // Sorted: api (Running), cache (Degraded), worker (Exited).
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('s')), &all),
            PageKey::Handled,
            "running"
        );
        handle_key(&mut list, key(KeyCode::Char('j')), &all);
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('s')), &all),
            command(PodAction::Start, "p3", "cache"),
            "degraded pods can be started"
        );
        handle_key(&mut list, key(KeyCode::Char('j')), &all);
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('s')), &all),
            command(PodAction::Start, "p2", "worker"),
            "exited pods can be started"
        );
    }

    #[test]
    fn stop_applies_to_running_and_degraded_pods_only() {
        let all = sample();
        let mut list = ListState::default();
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('x')), &all),
            command(PodAction::Stop, "p1", "api"),
            "running"
        );
        handle_key(&mut list, key(KeyCode::Char('j')), &all);
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('x')), &all),
            command(PodAction::Stop, "p3", "cache"),
            "degraded"
        );
        handle_key(&mut list, key(KeyCode::Char('j')), &all);
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('x')), &all),
            PageKey::Handled,
            "exited"
        );
    }

    #[test]
    fn removing_asks_first_and_names_the_pod() {
        let all = sample();
        let mut list = ListState::default();
        handle_key(&mut list, key(KeyCode::Char('d')), &all);
        assert!(
            matches!(list.mode(), Mode::ConfirmRemove { name, .. } if name == "api"),
            "asks about the selected pod"
        );
        assert_eq!(
            handle_key(&mut list, key(KeyCode::Char('y')), &all),
            command(PodAction::Remove, "p1", "api"),
            "y confirms"
        );
    }

    #[test]
    fn filter_matches_name_id_and_status() {
        let all = sample();
        let mut list = ListState::default();
        handle_key(&mut list, key(KeyCode::Char('/')), &all);
        for typed in "degr".chars() {
            handle_key(&mut list, key(KeyCode::Char(typed)), &all);
        }
        assert_eq!(list.visible(&all).len(), 1, "status matches");
    }

    #[test]
    fn unrelated_keys_fall_through_and_empty_lists_are_safe() {
        let all = sample();
        let mut list = ListState::default();
        for code in ['p', 'r', 'o'] {
            assert_eq!(
                handle_key(&mut list, key(KeyCode::Char(code)), &all),
                PageKey::Ignored,
                "{code}"
            );
        }
        for code in ['s', 'x', 'd'] {
            assert_eq!(
                handle_key(&mut list, key(KeyCode::Char(code)), &[]),
                PageKey::Handled,
                "{code}"
            );
        }
        assert_eq!(*list.mode(), Mode::Browsing, "no prompt without a pod");
    }
}
