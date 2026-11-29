//! Dev tool: `cargo run -p skie-podman --example events [-- SECONDS]` streams `/libpod/events`
//! from the local engine, reconnecting if the stream drops, then exits after SECONDS (default 15).

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::missing_assert_message,
    reason = "dev tool: prints its findings and aborts on failure"
)]
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use skie_podman::{Client, events, machine};

fn main() {
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(15);
    let machines = machine::list_machines().unwrap_or_default();
    let client = machine::socket_candidates(&machines)
        .into_iter()
        .map(Client::new)
        .find(|c| c.ping().is_ok())
        .expect("no reachable Podman socket");
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_secs(secs));
            stop.store(true, Ordering::Relaxed);
        });
        events::watch(
            || Some(client.clone()),
            &stop,
            |update| match update {
                events::Update::Event(e) => println!(
                    "{:?} {} {} ({})",
                    e.event_kind(),
                    e.action(),
                    e.name().unwrap_or(&e.actor.id),
                    e.affects_lists()
                ),
                other => println!("{other:?}"),
            },
        );
    });
}
