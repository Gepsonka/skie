//! The single stream of things the UI loop reacts to.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event};

use crate::engine::Msg;
use crate::update::UpdateReport;

/// How long the reader waits for input before checking whether it should step aside.
const POLL: Duration = Duration::from_millis(25);
/// How long [`ReaderPause::pause`] waits for the reader to step aside.
const PAUSE_WAIT: Duration = Duration::from_secs(1);

/// Something the main loop must react to.
#[derive(Debug)]
pub enum AppEvent {
    /// Keyboard, mouse or resize input, or the failure to read it.
    Terminal(io::Result<Event>),
    /// A report from the engine threads.
    Engine(Msg),
    /// A report from the update thread.
    Update(UpdateReport),
}

/// Lets the main loop take the keyboard away from the reader thread, for example while an
/// external editor owns the terminal. Two readers on one terminal would each swallow keys.
#[derive(Debug, Clone, Default)]
pub struct ReaderPause {
    paused: Arc<AtomicBool>,
    /// Set by the reader once it has seen `paused` and is not reading.
    parked: Arc<AtomicBool>,
}

impl ReaderPause {
    /// Stop the reader reading, and wait (briefly) until it has actually stopped.
    pub fn pause(&self) {
        self.paused.store(true, Ordering::Release);
        let started = Instant::now();
        while !self.parked.load(Ordering::Acquire) && started.elapsed() < PAUSE_WAIT {
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Let the reader read again.
    pub fn resume(&self) {
        self.paused.store(false, Ordering::Release);
    }
}

/// Forward terminal input to `events` on a background thread, so the main loop can block on one
/// channel that also carries engine reports.
///
/// The thread ends when the receiver is gone or reading fails (after reporting the failure).
/// The returned handle suspends and resumes it.
#[must_use]
pub fn spawn_terminal_reader(events: Sender<AppEvent>) -> ReaderPause {
    let pause = ReaderPause::default();
    let control = pause.clone();
    thread::spawn(move || {
        loop {
            if control.paused.load(Ordering::Acquire) {
                control.parked.store(true, Ordering::Release);
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            control.parked.store(false, Ordering::Release);
            match event::poll(POLL) {
                Ok(false) => {}
                Ok(true) => {
                    let read = event::read();
                    let failed = read.is_err();
                    if events.send(AppEvent::Terminal(read)).is_err() || failed {
                        return;
                    }
                }
                Err(error) => {
                    drop(events.send(AppEvent::Terminal(Err(error))));
                    return;
                }
            }
        }
    });
    pause
}

#[cfg(test)]
mod tests {
    use super::ReaderPause;

    #[test]
    fn pausing_without_a_reader_gives_up_instead_of_hanging() {
        let pause = ReaderPause::default();
        let started = std::time::Instant::now();
        pause.pause();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "bounded wait"
        );
        pause.resume();
    }
}
