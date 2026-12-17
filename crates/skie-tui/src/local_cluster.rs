//! State of Skie's own local Kubernetes cluster, shown above the kubeconfig's contexts.
//!
//! Pure like the other pages: key presses and [`ClusterReport`]s go in, [`Command`]s and notices
//! come out. Nothing here touches the machine; [`crate::cluster_worker`] does.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use skie_kube::cluster::State;

use crate::cluster_worker::{ClusterCommand, ClusterOutcome, ClusterReport};
use crate::engine::Command;
use crate::kube_worker::KubeCommand;
use crate::list::PageKey;

/// What the user must agree to before the next step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confirm {
    /// The machine needs a config change and a restart, which stops its containers.
    Restart,
    /// Delete the cluster, its data and its kubeconfig context.
    Delete,
}

/// What a report changes outside this state.
#[derive(Debug, Default, PartialEq)]
pub struct Applied {
    /// A notice to show: `Ok` for news, `Err` for a failure.
    pub notice: Option<Result<String, String>>,
    /// Something the engine should do next.
    pub command: Option<Command>,
}

/// The local cluster as the Kubernetes page knows it.
#[derive(Debug, Default)]
pub struct LocalCluster {
    /// `None` until first read.
    state: Option<Result<State, String>>,
    /// What the running operation is doing; `Some` while one is in flight.
    step: Option<String>,
    confirm: Option<Confirm>,
    /// Why the last operation failed.
    error: Option<String>,
}

impl LocalCluster {
    /// The cluster's state, the reason it could not be read, or `None` before the first read.
    #[must_use]
    pub const fn state(&self) -> Option<&Result<State, String>> {
        self.state.as_ref()
    }

    /// What the running operation is doing, if one is.
    #[must_use]
    pub fn step(&self) -> Option<&str> {
        self.step.as_deref()
    }

    /// What is waiting for the user's yes, if anything.
    #[must_use]
    pub const fn confirm(&self) -> Option<Confirm> {
        self.confirm
    }

    /// Why the last operation failed.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether the cluster is up, so images can be loaded into it.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self.state, Some(Ok(State::Running)))
    }

    /// Called whenever the Kubernetes page is shown: reads the state the first time.
    #[must_use]
    pub const fn on_show(&self) -> Option<Command> {
        if self.state.is_none() && self.step.is_none() {
            Some(Command::Cluster(ClusterCommand::Refresh))
        } else {
            None
        }
    }

    /// Mark an operation as started, so keys are ignored until it reports back.
    pub fn begin(&mut self, step: &str) {
        step.clone_into(self.step.get_or_insert_with(String::new));
        self.confirm = None;
        self.error = None;
    }

    /// Handle a key on the contexts screen, or `None` if it is not for the cluster.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<PageKey> {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            return None;
        }
        if let Some(confirm) = self.confirm.take() {
            // Only a plain y says yes; anything else, Esc included, backs out.
            return Some(if key.code == KeyCode::Char('y') {
                match confirm {
                    Confirm::Restart => self.start(ClusterCommand::Enable {
                        restart_approved: true,
                    }),
                    Confirm::Delete => self.start(ClusterCommand::Delete),
                }
            } else {
                PageKey::Handled
            });
        }
        let KeyCode::Char(letter @ ('e' | 'x' | 'D')) = key.code else {
            return None;
        };
        if self.step.is_some() {
            return Some(PageKey::Handled);
        }
        let state = self.state.as_ref().and_then(|state| state.as_ref().ok());
        Some(match (letter, state) {
            ('e', Some(State::Missing | State::Stopped | State::Starting)) => {
                self.start(ClusterCommand::Enable {
                    restart_approved: false,
                })
            }
            ('x', Some(State::Running | State::Starting)) => self.start(ClusterCommand::Stop),
            ('D', Some(State::Stopped | State::Starting | State::Running)) => {
                self.confirm = Some(Confirm::Delete);
                PageKey::Handled
            }
            _ => PageKey::Handled,
        })
    }

    fn start(&mut self, command: ClusterCommand) -> PageKey {
        self.begin(match command {
            ClusterCommand::Enable { .. } => "Starting Kubernetes…",
            ClusterCommand::Stop => "Stopping Kubernetes…",
            ClusterCommand::Delete => "Deleting the cluster…",
            ClusterCommand::Refresh | ClusterCommand::LoadImage { .. } => "Working…",
        });
        PageKey::Command(Command::Cluster(command))
    }

    /// Fold in a report from the worker.
    pub fn apply(&mut self, report: ClusterReport) -> Applied {
        match report {
            ClusterReport::State(state) => {
                self.state = Some(state);
                Applied::default()
            }
            ClusterReport::Progress(text) => {
                self.step = Some(text);
                Applied::default()
            }
            ClusterReport::Finished(Err(error)) => {
                self.step = None;
                self.error = Some(error.clone());
                Applied {
                    notice: Some(Err(error)),
                    command: None,
                }
            }
            ClusterReport::Finished(Ok(outcome)) => {
                self.step = None;
                self.error = None;
                let reload = Some(Command::Kube(KubeCommand::LoadConfig));
                match outcome {
                    ClusterOutcome::NeedsRestart => {
                        self.confirm = Some(Confirm::Restart);
                        Applied::default()
                    }
                    ClusterOutcome::Enabled => Applied {
                        notice: Some(Ok(
                            "Kubernetes is running; press Enter on the skie context to open it"
                                .to_owned(),
                        )),
                        command: reload,
                    },
                    ClusterOutcome::Stopped => Applied {
                        notice: Some(Ok("Kubernetes stopped".to_owned())),
                        command: None,
                    },
                    ClusterOutcome::Deleted => Applied {
                        notice: Some(Ok("Kubernetes cluster deleted".to_owned())),
                        command: reload,
                    },
                    ClusterOutcome::Loaded(reference) => Applied {
                        notice: Some(Ok(format!("Loaded {reference} into Kubernetes"))),
                        command: None,
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use skie_kube::cluster::State;

    use super::{Confirm, LocalCluster};
    use crate::cluster_worker::{ClusterCommand, ClusterOutcome, ClusterReport};
    use crate::engine::Command;
    use crate::kube_worker::KubeCommand;
    use crate::list::PageKey;

    fn key(letter: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE)
    }

    fn cluster(state: State) -> LocalCluster {
        let mut local = LocalCluster::default();
        local.apply(ClusterReport::State(Ok(state)));
        local
    }

    #[test]
    fn the_state_is_read_once_when_the_page_is_first_shown() {
        let mut local = LocalCluster::default();
        assert_eq!(
            local.on_show(),
            Some(Command::Cluster(ClusterCommand::Refresh)),
            "first time"
        );
        local.apply(ClusterReport::State(Ok(State::Missing)));
        assert_eq!(local.on_show(), None, "already known");
    }

    #[test]
    fn e_enables_a_missing_or_stopped_cluster_and_does_nothing_to_a_running_one() {
        for state in [State::Missing, State::Stopped] {
            assert_eq!(
                cluster(state).handle_key(key('e')),
                Some(PageKey::Command(Command::Cluster(ClusterCommand::Enable {
                    restart_approved: false
                }))),
                "e enables"
            );
        }
        assert_eq!(
            cluster(State::Running).handle_key(key('e')),
            Some(PageKey::Handled),
            "already running"
        );
    }

    #[test]
    fn keys_are_blocked_while_an_operation_runs_and_before_the_state_is_known() {
        let mut busy = cluster(State::Missing);
        assert!(busy.handle_key(key('e')).is_some_and(|_| true));
        assert_eq!(busy.step(), Some("Starting Kubernetes…"), "marked as busy");
        assert_eq!(
            busy.handle_key(key('e')),
            Some(PageKey::Handled),
            "a second e is swallowed"
        );
        assert_eq!(
            LocalCluster::default().handle_key(key('e')),
            Some(PageKey::Handled),
            "the state is not known yet"
        );
    }

    #[test]
    fn other_keys_are_not_ours() {
        let mut local = cluster(State::Running);
        for letter in ['j', 'q', '/', 'R', 'y'] {
            assert_eq!(local.handle_key(key(letter)), None, "{letter}");
        }
        assert_eq!(
            local.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)),
            None,
            "Ctrl combinations are never ours"
        );
    }

    #[test]
    fn x_stops_only_a_running_cluster() {
        assert_eq!(
            cluster(State::Running).handle_key(key('x')),
            Some(PageKey::Command(Command::Cluster(ClusterCommand::Stop)))
        );
        assert_eq!(
            cluster(State::Stopped).handle_key(key('x')),
            Some(PageKey::Handled),
            "nothing to stop"
        );
    }

    #[test]
    fn deleting_asks_first_and_only_y_confirms() {
        let mut local = cluster(State::Running);
        assert_eq!(local.handle_key(key('D')), Some(PageKey::Handled), "asks");
        assert_eq!(local.confirm(), Some(Confirm::Delete));
        assert_eq!(
            local.handle_key(key('n')),
            Some(PageKey::Handled),
            "any other key cancels"
        );
        assert_eq!(local.confirm(), None, "cancelled");
        local.handle_key(key('D'));
        assert_eq!(
            local.handle_key(key('y')),
            Some(PageKey::Command(Command::Cluster(ClusterCommand::Delete))),
            "y deletes"
        );
        assert_eq!(
            cluster(State::Missing).handle_key(key('D')),
            Some(PageKey::Handled),
            "nothing to delete"
        );
        assert_eq!(cluster(State::Missing).confirm(), None, "and nothing asked");
    }

    #[test]
    fn a_restart_request_is_confirmed_before_it_is_retried_with_approval() {
        let mut local = cluster(State::Missing);
        local.handle_key(key('e'));
        let applied = local.apply(ClusterReport::Finished(Ok(ClusterOutcome::NeedsRestart)));
        assert_eq!(applied.notice, None, "no notice, a question instead");
        assert_eq!(local.confirm(), Some(Confirm::Restart));
        assert_eq!(local.step(), None, "no longer busy");
        assert_eq!(
            local.handle_key(key('y')),
            Some(PageKey::Command(Command::Cluster(ClusterCommand::Enable {
                restart_approved: true
            }))),
            "y approves the restart"
        );
    }

    #[test]
    fn finishing_reports_news_and_reloads_the_kubeconfig_when_contexts_changed() {
        let mut local = cluster(State::Missing);
        let reload = Some(Command::Kube(KubeCommand::LoadConfig));
        let enabled = local.apply(ClusterReport::Finished(Ok(ClusterOutcome::Enabled)));
        assert!(matches!(enabled.notice, Some(Ok(_))), "{enabled:?}");
        assert_eq!(enabled.command, reload, "the new context must show up");
        let deleted = local.apply(ClusterReport::Finished(Ok(ClusterOutcome::Deleted)));
        assert_eq!(deleted.command, reload, "and the removed one disappear");
        let stopped = local.apply(ClusterReport::Finished(Ok(ClusterOutcome::Stopped)));
        assert_eq!(stopped.command, None, "stopping changes no contexts");
        let loaded = local.apply(ClusterReport::Finished(Ok(ClusterOutcome::Loaded(
            "web:1".to_owned(),
        ))));
        assert_eq!(
            loaded.notice,
            Some(Ok("Loaded web:1 into Kubernetes".to_owned()))
        );
    }

    #[test]
    fn a_failure_is_kept_for_the_card_until_the_next_attempt() {
        let mut local = cluster(State::Missing);
        local.handle_key(key('e'));
        let applied = local.apply(ClusterReport::Finished(Err("pull failed".to_owned())));
        assert_eq!(applied.notice, Some(Err("pull failed".to_owned())));
        assert_eq!(local.error(), Some("pull failed"));
        assert_eq!(local.step(), None);
        local.handle_key(key('e'));
        assert_eq!(local.error(), None, "a new attempt clears it");
    }

    #[test]
    fn progress_replaces_the_step_text() {
        let mut local = cluster(State::Missing);
        local.handle_key(key('e'));
        local.apply(ClusterReport::Progress("Creating the cluster…".to_owned()));
        assert_eq!(local.step(), Some("Creating the cluster…"));
        assert!(!local.is_running());
    }
}
