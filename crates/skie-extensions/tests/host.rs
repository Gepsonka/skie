#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]
use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use skie_extensions::{ExtState, ExtensionHost, HostEvent, Level};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn start(dir: PathBuf) -> (ExtensionHost, std::sync::mpsc::Receiver<HostEvent>) {
    ExtensionHost::start(dir, Arc::new(|| None))
}

fn next_message(rx: &std::sync::mpsc::Receiver<HostEvent>) -> Option<(Level, String)> {
    while let Ok(ev) = rx.recv_timeout(Duration::from_secs(2)) {
        if let HostEvent::Message { level, text, .. } = ev {
            return Some((level, text));
        }
    }
    None
}

#[test]
fn loads_and_activates_the_hello_extension() {
    let (host, _events) = start(fixtures());
    let exts = host.list();
    assert_eq!(exts.len(), 1);
    let hello = &exts[0];
    assert_eq!(hello.id, "skie.hello");
    assert_eq!(hello.name, "Hello Extension");
    assert_eq!(hello.state, ExtState::Active);
    assert_eq!(hello.commands.len(), 2);
    assert!(
        hello.commands.iter().all(|c| c.registered),
        "{:?}",
        hello.commands
    );
}

#[test]
fn executing_a_command_emits_a_message() {
    let (host, events) = start(fixtures());
    host.execute("skie.hello", "hello.say").unwrap();
    assert_eq!(
        next_message(&events),
        Some((Level::Info, "Hello from the extension!".into()))
    );
}

#[test]
fn async_command_rejections_are_reported() {
    // hello.count calls containerEngine.listContainers(), which fails without an engine.
    let (host, _events) = start(fixtures());
    let err = host.execute("skie.hello", "hello.count").unwrap_err();
    assert!(err.contains("Podman is not connected"), "{err}");
}

#[test]
fn unknown_commands_and_extensions_are_errors() {
    let (host, _events) = start(fixtures());
    assert!(host.execute("skie.hello", "nope").is_err());
    assert!(host.execute("nobody.nothing", "hello.say").is_err());
}

#[test]
fn broken_extensions_are_isolated_and_reported() {
    let dir = std::env::temp_dir().join(format!("skie-ext-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for (name, main, src) in [
        (
            "throws",
            "main.js",
            "exports.activate = () => { throw new Error('boom'); };",
        ),
        (
            "requires",
            "main.js",
            "require('fs'); exports.activate = () => {};",
        ),
        (
            "good",
            "main.js",
            "const a = require('@podman-desktop/api'); exports.activate = () => { a.commands.registerCommand('good.cmd', () => {}); };",
        ),
    ] {
        let d = dir.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("package.json"),
            format!(r#"{{"name":"{name}","version":"1.0.0","main":"{main}"}}"#),
        )
        .unwrap();
        fs::write(d.join(main), src).unwrap();
    }
    // A folder with a package.json but no usable manifest fields.
    fs::create_dir_all(dir.join("bad")).unwrap();
    fs::write(dir.join("bad/package.json"), "{ not json").unwrap();

    let (host, _events) = start(dir.clone());
    let exts = host.list();
    let by_name = |n: &str| {
        exts.iter()
            .find(|e| e.name == n)
            .unwrap_or_else(|| panic!("missing {n}: {exts:?}"))
    };
    assert!(matches!(&by_name("throws").state, ExtState::Failed(m) if m.contains("boom")));
    assert!(
        matches!(&by_name("requires").state, ExtState::Failed(m) if m.contains("'fs' is not available"))
    );
    assert_eq!(by_name("good").state, ExtState::Active);
    assert!(
        by_name("good")
            .commands
            .iter()
            .any(|c| c.id == "good.cmd" && c.registered)
    );
    assert!(matches!(by_name("bad").state, ExtState::Failed(_)));
    let _ = fs::remove_dir_all(dir);
}
