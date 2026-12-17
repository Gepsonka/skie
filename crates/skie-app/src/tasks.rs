//! Bookkeeping for long-running engine operations (pull, start, remove, bulk actions…).
//!
//! The [`TaskLog`] is plain data owned by the `Engine`; the Tasks page and the toast stack render
//! from it. Nothing here touches GPUI, so it is unit-tested directly.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Finished tasks beyond this many are forgotten, oldest first.
const MAX_TASKS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskState {
    Running,
    Succeeded,
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct TaskRecord {
    pub id: u64,
    pub title: String,
    pub state: TaskState,
    pub started: Instant,
    pub finished: Option<Instant>,
    /// A dismissed failure no longer pops up as a toast (it stays listed on the Tasks page).
    pub dismissed: bool,
}

impl TaskRecord {
    pub fn is_running(&self) -> bool {
        self.state == TaskState::Running
    }

    pub fn elapsed(&self) -> Duration {
        self.finished
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(self.started)
    }
}

#[derive(Default)]
pub struct TaskLog {
    /// Oldest first.
    items: VecDeque<TaskRecord>,
    next_id: u64,
}

impl TaskLog {
    /// Registers a running task and returns its id.
    pub fn start(&mut self, title: impl Into<String>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        self.items.push_back(TaskRecord {
            id,
            title: title.into(),
            state: TaskState::Running,
            started: Instant::now(),
            finished: None,
            dismissed: false,
        });
        self.trim();
        id
    }

    /// Marks a task finished. Unknown ids (already trimmed away) are ignored.
    pub fn finish(&mut self, id: u64, result: Result<(), String>) {
        if let Some(t) = self.items.iter_mut().find(|t| t.id == id) {
            t.finished = Some(Instant::now());
            t.state = match result {
                Ok(()) => TaskState::Succeeded,
                Err(e) => TaskState::Failed(e),
            };
        }
    }

    pub fn dismiss(&mut self, id: u64) {
        if let Some(t) = self.items.iter_mut().find(|t| t.id == id) {
            t.dismissed = true;
        }
    }

    /// Drops every finished task, keeping the ones still running.
    pub fn clear_finished(&mut self) {
        self.items.retain(TaskRecord::is_running);
    }

    /// Newest first, the order the Tasks page shows.
    pub fn newest_first(&self) -> impl Iterator<Item = &TaskRecord> {
        self.items.iter().rev()
    }

    pub fn running(&self) -> usize {
        self.items.iter().filter(|t| t.is_running()).count()
    }

    pub fn failed(&self) -> usize {
        self.items
            .iter()
            .filter(|t| matches!(t.state, TaskState::Failed(_)))
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Failures the user has not dismissed yet: these surface as toasts.
    pub fn undismissed_failures(&self) -> impl Iterator<Item = &TaskRecord> {
        self.items
            .iter()
            .filter(|t| matches!(t.state, TaskState::Failed(_)) && !t.dismissed)
    }

    fn trim(&mut self) {
        while self.items.len() > MAX_TASKS {
            // Never forget a task that is still running.
            match self.items.iter().position(|t| !t.is_running()) {
                Some(i) => {
                    self.items.remove(i);
                }
                None => break,
            }
        }
    }
}

/// "850 ms", "4.2 s", "3 min 05 s".
pub fn format_duration(d: Duration) -> String {
    let ms = d.as_millis();
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!(
            "{:.1} s",
            f64::from(u32::try_from(ms).unwrap_or(u32::MAX)) / 1000.0
        )
    } else {
        let s = d.as_secs();
        format!("{} min {:02} s", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_state_transitions() {
        let mut log = TaskLog::default();
        let a = log.start("Pull nginx");
        let b = log.start("Remove web");
        assert_eq!(log.running(), 2);

        log.finish(a, Ok(()));
        log.finish(b, Err("no such container".into()));
        assert_eq!(log.running(), 0);
        assert_eq!(log.failed(), 1);

        let titles: Vec<_> = log.newest_first().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["Remove web", "Pull nginx"]);
        let first = log.newest_first().last().unwrap();
        assert_eq!(first.state, TaskState::Succeeded);
        assert!(first.finished.is_some());
    }

    #[test]
    fn failures_toast_until_dismissed() {
        let mut log = TaskLog::default();
        let id = log.start("Stop web");
        assert_eq!(log.undismissed_failures().count(), 0);
        log.finish(id, Err("timeout".into()));
        assert_eq!(log.undismissed_failures().count(), 1);
        log.dismiss(id);
        assert_eq!(log.undismissed_failures().count(), 0);
        // Still listed on the page.
        assert_eq!(log.failed(), 1);
    }

    #[test]
    fn clear_finished_keeps_running_tasks() {
        let mut log = TaskLog::default();
        let done = log.start("done");
        log.start("still going");
        log.finish(done, Ok(()));
        log.clear_finished();
        let titles: Vec<_> = log.newest_first().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["still going"]);
        // Finishing a task that was cleared is harmless.
        log.finish(done, Ok(()));
    }

    #[test]
    fn history_is_capped_but_running_tasks_survive() {
        let mut log = TaskLog::default();
        let first = log.start("long-runner");
        for i in 0..MAX_TASKS + 20 {
            let id = log.start(format!("t{i}"));
            log.finish(id, Ok(()));
        }
        assert_eq!(log.newest_first().count(), MAX_TASKS);
        assert!(log.newest_first().any(|t| t.id == first && t.is_running()));
        // The oldest finished tasks were the ones forgotten.
        assert!(!log.newest_first().any(|t| t.title == "t0"));
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(Duration::from_millis(850)), "850 ms");
        assert_eq!(format_duration(Duration::from_millis(4200)), "4.2 s");
        assert_eq!(format_duration(Duration::from_secs(185)), "3 min 05 s");
    }
}
