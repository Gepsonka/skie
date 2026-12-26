//! Tests against a real Podman. They create throwaway containers prefixed `skie-live-` and remove
//! them afterwards. Run with: `cargo test -p skie-terminal --test live -- --ignored`

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]

use std::{
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

use futures::channel::mpsc::UnboundedReceiver;
use skie_podman::{Client, machine};
use skie_terminal::session::{Session, SessionEvent};

fn podman(args: &[&str]) -> String {
    let out = Command::new(machine::find_podman().expect("podman"))
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Collects what arrives until `done` accepts it, or fails after a few seconds.
fn until(
    events: &mut UnboundedReceiver<SessionEvent>,
    what: &str,
    done: impl Fn(&str, &str, Option<Option<i32>>) -> bool,
) {
    let (mut replay, mut live, mut closed) = (String::new(), String::new(), None);
    let started = Instant::now();
    while !done(&replay, &live, closed) {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{what}: replay {replay:?}, live {live:?}, closed {closed:?}"
        );
        match events.try_recv() {
            Ok(SessionEvent::Replay(bytes)) => replay += &String::from_utf8_lossy(&bytes),
            Ok(SessionEvent::Output(bytes)) => live += &String::from_utf8_lossy(&bytes),
            Ok(SessionEvent::Closed(code)) => closed = Some(code),
            Err(_) => sleep(Duration::from_millis(20)),
        }
    }
}

/// Removes the container however the test ends.
struct Throwaway(String);

impl Drop for Throwaway {
    fn drop(&mut self) {
        podman(&["rm", "-f", "-t", "0", &self.0]);
    }
}

#[test]
#[ignore = "needs a running Podman"]
fn a_main_process_can_be_left_and_joined_again() {
    let machines = machine::list_machines().unwrap_or_default();
    let client = machine::socket_candidates(&machines)
        .into_iter()
        .map(Client::new)
        .find(|client| client.ping().is_ok())
        .expect("a reachable Podman socket (is the machine running?)");
    let container = Throwaway(format!("skie-live-attach-{}", std::process::id()));
    podman(&[
        "run",
        "-dit",
        "--name",
        &container.0,
        "docker.io/library/alpine",
        "sh",
    ]);

    let (session, mut events) = Session::attach(&client, &container.0, 91, 33).unwrap();
    session.write(b"kept=yes; stty size; echo first-$((40+2))\r".to_vec());
    until(&mut events, "the first time", |_, live, _| {
        live.contains("33 91") && live.contains("first-42")
    });
    drop((session, events));
    sleep(Duration::from_millis(500));

    // The same shell is still there, and what it wrote before is shown.
    let (session, mut events) = Session::attach(&client, &container.0, 80, 24).unwrap();
    session.write(b"echo again-$kept\r".to_vec());
    until(&mut events, "the second time", |replay, live, _| {
        replay.contains("first-42") && live.contains("again-yes")
    });
    session.write(b"exit 3\r".to_vec());
    until(&mut events, "the end", |_, _, closed| {
        closed == Some(Some(3))
    });
}
