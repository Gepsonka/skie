//! The Tasks page: what is running, and what was run since the app started.

use std::borrow::Cow;
use std::collections::VecDeque;

use ratatui::crossterm::event::{KeyCode, KeyEvent};

use crate::detail::Tab;
use crate::engine::{Command, Resource};
use crate::list::{ListKey, ListState, PageKey, Row, SortKey};
use crate::ops::Progress;

/// Finished tasks kept; older ones are forgotten.
const MAX_TASKS: usize = 100;
/// Pieces of output kept for one task.
const MAX_OUTPUT: usize = 5_000;

/// How a task stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskState {
    /// Still going; carries how far it is, if it said so.
    Running(String),
    /// Done, and what came of it.
    Done(String),
    /// Failed, and why.
    Failed(String),
}

/// News about one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskEvent {
    /// It started.
    Started {
        /// What is happening: `Pulling alpine`.
        title: String,
        /// What nothing else may be done to meanwhile, if anything: see [`crate::ops::Op::target`].
        target: Option<String>,
        /// Usually over in seconds: it only stays on the page if it fails.
        brief: bool,
    },
    /// It got further.
    Progress(Progress),
    /// It ended, with one line about how.
    Finished(Result<String, String>),
}

/// One operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// Its number, as text: the row's identity.
    id: String,
    number: u64,
    /// What is happening.
    pub title: String,
    /// How it stands.
    pub state: TaskState,
    /// When it started (unix seconds).
    pub started: i64,
    target: Option<String>,
    brief: bool,
    output: VecDeque<String>,
}

impl Task {
    /// Everything it said so far, or how it ended when it said nothing.
    #[must_use]
    pub fn output(&self) -> String {
        self.output.iter().map(String::as_str).collect()
    }

    /// Whether it is a long one, whose end the user would mind.
    #[must_use]
    pub const fn is_long(&self) -> bool {
        !self.brief
    }

    /// Whether it is still going.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        matches!(self.state, TaskState::Running(_))
    }
}

impl Row for Task {
    fn id(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.id)
    }

    fn label(&self) -> String {
        self.title.clone()
    }

    fn matches(&self, needle: &str) -> bool {
        self.title.to_lowercase().contains(needle)
    }

    fn sort_columns() -> &'static [&'static str] {
        &["newest", "name"]
    }

    fn sort_key(&self, column: usize) -> SortKey {
        if column == 0 {
            SortKey::Number(
                i64::try_from(self.number)
                    .unwrap_or(i64::MAX)
                    .saturating_neg(),
            )
        } else {
            SortKey::Text(self.title.to_lowercase())
        }
    }
}

/// The page's state.
#[derive(Debug, Default)]
pub struct Tasks {
    list: ListState,
    items: Vec<Task>,
}

impl Tasks {
    /// Selection and filter state.
    #[must_use]
    pub const fn list(&self) -> &ListState {
        &self.list
    }

    /// Selection and filter state, for pasting into the filter.
    pub const fn list_mut(&mut self) -> &mut ListState {
        &mut self.list
    }

    /// Every task, oldest first.
    #[must_use]
    pub fn items(&self) -> &[Task] {
        &self.items
    }

    /// The tasks still going, oldest first.
    pub fn running(&self) -> impl Iterator<Item = &Task> {
        self.items.iter().filter(|task| task.is_running())
    }

    /// The running task that keeps `target` busy.
    #[must_use]
    pub fn busy_with(&self, target: &str) -> Option<&Task> {
        self.running()
            .find(|task| task.target.as_deref() == Some(target))
    }

    /// The task with this id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Task> {
        self.items.iter().find(|task| task.id == id)
    }

    /// Take in news about task `number` at the time `now`.
    pub fn apply(&mut self, number: u64, event: &TaskEvent, now: i64) {
        if let TaskEvent::Started {
            title,
            target,
            brief,
        } = event
        {
            self.items.push(Task {
                id: number.to_string(),
                number,
                title: title.clone(),
                state: TaskState::Running(String::new()),
                started: now,
                target: target.clone(),
                brief: *brief,
                output: VecDeque::new(),
            });
            if self.items.len() > MAX_TASKS
                && let Some(oldest) = self.items.iter().position(|task| !task.is_running())
            {
                self.items.remove(oldest);
            }
            return;
        }
        let Some(task) = self.items.iter_mut().find(|task| task.number == number) else {
            return;
        };
        match event {
            TaskEvent::Started { .. } => {}
            TaskEvent::Progress(Progress::Status(text)) => {
                task.state = TaskState::Running(text.clone());
            }
            TaskEvent::Progress(Progress::Output(text)) => {
                task.output.push_back(text.clone());
                if task.output.len() > MAX_OUTPUT {
                    task.output.pop_front();
                }
            }
            TaskEvent::Finished(Ok(_)) if task.brief => {
                self.items.retain(|task| task.number != number);
            }
            TaskEvent::Finished(Ok(text)) => task.state = TaskState::Done(text.clone()),
            TaskEvent::Finished(Err(error)) => task.state = TaskState::Failed(error.clone()),
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageKey {
        match self.list.handle_key(key, &self.items) {
            ListKey::Unhandled => {}
            ListKey::Refresh => return PageKey::Command(Command::Refresh),
            _ => return PageKey::Handled,
        }
        match key.code {
            KeyCode::Enter | KeyCode::Char('o') => {
                self.list
                    .selected(&self.items)
                    .map_or(PageKey::Handled, |task| PageKey::Open {
                        resource: Resource::Task,
                        id: task.id.clone(),
                        name: task.title.clone(),
                        tab: Tab::Logs,
                    })
            }
            KeyCode::Char('d') => {
                self.items.retain(Task::is_running);
                PageKey::Handled
            }
            _ => PageKey::Ignored,
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::{TaskEvent, TaskState, Tasks};
    use crate::list::{PageKey, Row as _};
    use crate::ops::Progress;

    fn started(tasks: &mut Tasks, number: u64, title: &str) {
        tasks.apply(
            number,
            &TaskEvent::Started {
                title: title.to_owned(),
                target: Some(title.to_owned()),
                brief: false,
            },
            100,
        );
    }

    #[test]
    fn a_task_goes_from_running_to_its_result() {
        let mut tasks = Tasks::default();
        started(&mut tasks, 1, "Pulling alpine");
        assert_eq!(tasks.running().count(), 1);
        let status = TaskEvent::Progress(Progress::Status("45%".to_owned()));
        tasks.apply(1, &status, 101);
        assert_eq!(
            tasks.items().first().map(|task| task.state.clone()),
            Some(TaskState::Running("45%".to_owned()))
        );
        tasks.apply(1, &TaskEvent::Finished(Err("no route".to_owned())), 102);
        assert_eq!(tasks.running().count(), 0);
        assert_eq!(
            tasks.items().first().map(|task| task.state.clone()),
            Some(TaskState::Failed("no route".to_owned()))
        );
    }

    #[test]
    fn newest_first_and_clearing_keeps_what_runs() {
        let mut tasks = Tasks::default();
        started(&mut tasks, 1, "A");
        started(&mut tasks, 2, "B");
        tasks.apply(2, &TaskEvent::Finished(Ok("done".to_owned())), 1);
        let shown: Vec<String> = tasks
            .list()
            .visible(tasks.items())
            .iter()
            .map(|task| task.label())
            .collect();
        assert_eq!(shown, ["B", "A"]);
        let key = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
        assert_eq!(tasks.handle_key(key), PageKey::Handled);
        assert_eq!(tasks.items().len(), 1, "the running one stays");
    }

    #[test]
    fn old_finished_tasks_are_forgotten_and_running_ones_are_not() {
        let mut tasks = Tasks::default();
        started(&mut tasks, 0, "long");
        for number in 1..200 {
            started(&mut tasks, number, "short");
            tasks.apply(number, &TaskEvent::Finished(Ok(String::new())), 1);
        }
        assert_eq!(tasks.items().len(), 100);
        assert!(tasks.get("0").is_some(), "still running");
    }

    #[test]
    fn a_brief_task_only_stays_when_it_fails() {
        let mut tasks = Tasks::default();
        for number in [1, 2] {
            let started = TaskEvent::Started {
                title: format!("Stopping {number}"),
                target: Some(format!("container {number}")),
                brief: true,
            };
            tasks.apply(number, &started, 100);
        }
        assert!(tasks.busy_with("container 1").is_some());
        tasks.apply(1, &TaskEvent::Finished(Ok("Stopped 1".to_owned())), 101);
        tasks.apply(2, &TaskEvent::Finished(Err("no".to_owned())), 101);
        assert!(tasks.busy_with("container 2").is_none(), "it is over");
        let left: Vec<&str> = tasks
            .items()
            .iter()
            .map(|task| task.title.as_str())
            .collect();
        assert_eq!(left, ["Stopping 2"]);
    }
}
