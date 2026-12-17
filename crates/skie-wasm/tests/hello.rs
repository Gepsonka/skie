//! Loads the prebuilt sample component (`tests/fixtures/hello-wasm/hello.wasm`, see its Cargo.toml
//! for the build step) and drives it through a recording host.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use skie_wasm::{Error, HostApi, WasmRuntime};

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

struct Recorder {
    calls: Calls,
}

impl HostApi for Recorder {
    fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        self.calls.lock().unwrap().push((name.to_owned(), args));
        match name {
            "getConfiguration" => Ok(json!("Configured greeting")),
            "listContainers" => Ok(json!([{ "Id": "a" }, { "Id": "b" }])),
            _ => Ok(Value::Null),
        }
    }
}

fn wasm_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hello-wasm/hello.wasm")
}

fn load() -> (skie_wasm::WasmExtension, Calls) {
    let calls: Calls = Arc::default();
    let ext = WasmRuntime::new()
        .unwrap()
        .load(
            &wasm_path(),
            Box::new(Recorder {
                calls: Arc::clone(&calls),
            }),
        )
        .expect("load hello.wasm");
    (ext, calls)
}

fn names(calls: &Calls) -> Vec<String> {
    calls
        .lock()
        .unwrap()
        .iter()
        .map(|(n, _)| n.clone())
        .collect()
}

#[test]
fn activate_registers_commands_status_and_provider() {
    let (mut ext, calls) = load();
    ext.activate().unwrap();
    let names = names(&calls);
    for expected in [
        "log",
        "registerCommand",
        "statusBar",
        "registerProvider",
        "registerLifecycle",
        "trayItem",
        "suggestRegistry",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} in {names:?}"
        );
    }
    let calls = calls.lock().unwrap().clone();
    assert!(
        calls
            .iter()
            .any(|(n, a)| n == "registerCommand" && a["id"] == "hello-wasm.say")
    );
    let status = calls.iter().find(|(n, _)| n == "statusBar").unwrap();
    assert_eq!(status.1["text"], "Hello from WASM");
    assert_eq!(status.1["visible"], true);
}

#[test]
fn commands_call_back_into_the_host() {
    let (mut ext, calls) = load();
    ext.activate().unwrap();
    calls.lock().unwrap().clear();

    ext.execute_command("hello-wasm.say", "[]").unwrap();
    let say = calls.lock().unwrap().clone();
    let message = say.iter().find(|(n, _)| n == "message").expect("message");
    assert_eq!(message.1["level"], "info");
    assert_eq!(message.1["text"], "Configured greeting");

    calls.lock().unwrap().clear();
    ext.execute_command("hello-wasm.count", "[]").unwrap();
    let count = calls.lock().unwrap().clone();
    let message = count.iter().find(|(n, _)| n == "message").expect("message");
    assert_eq!(message.1["text"], "2 containers");
}

#[test]
fn lifecycle_and_deactivate_reach_the_host() {
    let (mut ext, calls) = load();
    ext.activate().unwrap();
    calls.lock().unwrap().clear();
    ext.provider_lifecycle("hello-wasm", "start").unwrap();
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|(n, a)| n == "updateProviderStatus" && a["status"] == "started")
    );
    ext.deactivate();
    assert!(names(&calls).contains(&"disposeProvider".to_owned()));
}

#[test]
fn guest_errors_are_returned() {
    let (mut ext, _calls) = load();
    ext.activate().unwrap();
    let err = ext.execute_command("nope", "[]").unwrap_err();
    assert!(
        matches!(&err, Error::Guest(m) if m.contains("unknown command nope")),
        "{err}"
    );
}

#[test]
fn runaway_guests_run_out_of_fuel_instead_of_hanging() {
    let (mut ext, _calls) = load();
    ext.activate().unwrap();
    let err = ext.execute_command("hello-wasm.spin", "[]").unwrap_err();
    assert!(matches!(err, Error::Runtime(_)), "{err}");
    // The extension is still usable (a trap leaves the instance poisoned, but the host survives).
}

#[test]
fn invalid_components_fail_to_load() {
    let err = WasmRuntime::new()
        .unwrap()
        .load_bytes(
            b"not wasm",
            Box::new(Recorder {
                calls: Arc::default(),
            }),
        )
        .err()
        .expect("must fail");
    assert!(matches!(err, Error::Runtime(_)));
}

#[test]
fn tray_items_reach_the_host_with_the_id_as_default_command() {
    let (mut ext, calls) = load();
    ext.activate().unwrap();
    let calls = calls.lock().unwrap().clone();
    let tray: Vec<_> = calls.iter().filter(|(n, _)| n == "trayItem").collect();
    assert_eq!(tray.len(), 2);
    assert_eq!(tray[0].1["id"], "hello-wasm.say");
    assert_eq!(tray[0].1["command"], "hello-wasm.say");
    assert_eq!(tray[0].1["checked"], Value::Null);
    assert_eq!(tray[1].1["checked"], false);
    assert_eq!(tray[1].1["enabled"], true);
}

#[test]
fn configuration_changes_are_delivered_to_the_guest() {
    let (mut ext, calls) = load();
    ext.activate().unwrap();
    calls.lock().unwrap().clear();
    ext.configuration_changed("unrelated.key").unwrap();
    assert!(calls.lock().unwrap().is_empty());
    ext.configuration_changed("hello-wasm.greeting").unwrap();
    let calls = calls.lock().unwrap().clone();
    assert!(
        calls
            .iter()
            .any(|(n, a)| n == "getConfiguration" && a["key"] == "hello-wasm.greeting")
    );
    let status = calls
        .iter()
        .find(|(n, _)| n == "statusBar")
        .expect("status bar updated");
    assert_eq!(status.1["text"], "Configured greeting");
}
