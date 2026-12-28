//! The Pods page: the shared list behaviour plus starting, stopping and removing pods.

use std::borrow::Cow;

use ratatui::crossterm::event::{KeyCode, KeyEvent};
use skie_podman::Prune;
use skie_podman::models::{Pod, parse_rfc3339};

use crate::detail::Tab;
use crate::engine::{Command, PodAction, Resource};
use crate::forms::FormKind;
use crate::list::{ListState, PageKey, Row, SortKey, dispatch, each};
use crate::ops::Op;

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

    fn sort_columns() -> &'static [&'static str] {
        &["name", "status", "newest"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        match column {
            1 => SortKey::Text(format!("{}{}", u8::from(!is_running(self)), self.status)),
            2 => SortKey::Number(parse_rfc3339(&self.created).unwrap_or(0).saturating_neg()),
            _ => SortKey::Text(self.name.to_lowercase()),
        }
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
        Some(Command::Op(Op::Prune(Prune::Pods))),
        own_key,
    )
}

fn own_key(list: &mut ListState, key: KeyEvent, all: &[Pod]) -> PageKey {
    match key.code {
        KeyCode::Char('s') => act(list, all, PodAction::Start),
        KeyCode::Char('x') => act(list, all, PodAction::Stop),
        KeyCode::Char('r') => each(
            list,
            all,
            |_| true,
            "",
            |pod| {
                Command::Op(Op::RestartPod {
                    id: pod.id.clone(),
                    name: pod.name.clone(),
                })
            },
        ),
        KeyCode::Char('n') => PageKey::Form(FormKind::Pod {
            containers: Vec::new(),
        }),
        KeyCode::Char('Y') => PageKey::Form(FormKind::PlayKube),
        KeyCode::Char('D') => list.selected(all).map_or(PageKey::Handled, |pod| {
            PageKey::Form(FormKind::Deploy {
                id: pod.id.clone(),
                name: pod.name.clone(),
            })
        }),
        KeyCode::Char('P') => {
            list.ask_prune();
            PageKey::Handled
        }
        KeyCode::Char('d') => {
            list.ask_remove(all);
            PageKey::Handled
        }
        KeyCode::Enter | KeyCode::Char('v') => open(list, all, Tab::Summary),
        KeyCode::Char('y') => open(list, all, Tab::Kube),
        KeyCode::Char('i') => open(list, all, Tab::Inspect),
        _ => PageKey::Ignored,
    }
}

fn open(list: &ListState, all: &[Pod], tab: Tab) -> PageKey {
    list.selected(all)
        .map_or(PageKey::Handled, |pod| PageKey::Open {
            resource: Resource::Pod,
            id: pod.id.clone(),
            name: pod.name.clone(),
            tab,
        })
}

/// Start or stop the marked pods (or the selected one), where it makes sense for their state.
fn act(list: &ListState, all: &[Pod], action: PodAction) -> PageKey {
    let (applies, refusal): (fn(&Pod) -> bool, _) = match action {
        PodAction::Start => (|pod| !is_running(pod), "is already running"),
        // A degraded pod has some containers up, which are what stopping would stop.
        PodAction::Stop => (
            |pod| is_running(pod) || pod.status.eq_ignore_ascii_case("degraded"),
            "is not running",
        ),
        PodAction::Remove => (|_| true, ""),
    };
    each(list, all, applies, refusal, |pod| Command::Pod {
        action,
        id: pod.id.clone(),
        name: pod.name.clone(),
    })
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
        assert!(
            matches!(
                handle_key(&mut list, key(KeyCode::Char('s')), &all),
                PageKey::Refused(_)
            ),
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
        assert!(
            matches!(
                handle_key(&mut list, key(KeyCode::Char('x')), &all),
                PageKey::Refused(_)
            ),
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
        for code in ['p', 'z', 'b'] {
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
