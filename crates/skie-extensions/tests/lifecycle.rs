//! Enable/disable, install/uninstall, configuration, menus, providers and WASM extensions,
//! exercised end to end through `ExtensionHost`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]

use std::{
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, mpsc::Receiver},
    thread,
};

use serde_json::json;
use skie_extensions::{ConfigKind, ExtState, ExtensionHost, ExtensionInfo, HostEvent, Kind, Level};
use skie_podman::Client;

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("skie-life-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

const DEMO_MANIFEST: &str = r#"{
  "name": "demo", "publisher": "acme", "displayName": "Demo", "version": "1.2.3",
  "main": "./main.js",
  "contributes": {
    "commands": [{ "command": "demo.greet", "title": "Demo: Greet" }],
    "menus": {
      "dashboard/container": [{ "command": "demo.greet", "title": "Greet container" }],
      "dashboard/image": [{ "command": "demo.missing" }]
    },
    "configuration": {
      "title": "Demo",
      "properties": {
        "demo.greeting": { "type": "string", "default": "hello", "description": "What to say" },
        "demo.times": { "type": "integer", "default": 1, "minimum": 1, "maximum": 5 },
        "demo.loud": { "type": "boolean", "default": false },
        "demo.mode": { "type": "string", "enum": ["a", "b"], "default": "a" },
        "demo.secret": { "type": "string", "hidden": true }
      }
    }
  }
}"#;

const DEMO_SOURCE: &str = "
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  const cfg = () => api.configuration.getConfiguration('demo');
  ctx.subscriptions.push(
    api.commands.registerCommand('demo.greet', (arg) => {
      api.window.showInformationMessage(cfg().get('greeting', 'none') + (arg ? ':' + arg.Id : ''));
    }),
    api.configuration.onDidChangeConfiguration((e) => {
      if (e.affectsConfiguration('demo')) api.window.showInformationMessage('changed');
    }),
  );
  const p = api.provider.createProvider({ name: 'Demo Engine', id: 'demo', status: 'stopped' });
  p.registerLifecycle({
    start: async () => { p.updateStatus('started'); },
    stop: async () => { p.updateStatus('stopped'); },
  });
  p.registerContainerProviderConnection({
    name: 'demo-machine', status: () => 'started', endpoint: { socketPath: '/tmp/demo.sock' },
  });
  ctx.subscriptions.push(p);
};
";

fn write_demo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("package.json"), DEMO_MANIFEST).unwrap();
    fs::write(dir.join("main.js"), DEMO_SOURCE).unwrap();
}

fn start(dir: &Path) -> (ExtensionHost, Receiver<HostEvent>) {
    ExtensionHost::start(dir.to_path_buf(), Arc::new(|| None))
}

fn messages(rx: &Receiver<HostEvent>) -> Vec<String> {
    rx.try_iter()
        .filter_map(|e| match e {
            HostEvent::Message { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

fn find(host: &ExtensionHost, id: &str) -> ExtensionInfo {
    host.list()
        .into_iter()
        .find(|e| e.id == id)
        .unwrap_or_else(|| panic!("{id} not listed"))
}

#[test]
fn install_from_folder_then_uninstall() {
    let root = tmp("install");
    let (src, exts) = (root.join("src"), root.join("exts"));
    write_demo(&src);
    let (host, events) = start(&exts);
    assert!(host.list().is_empty());

    let id = host.install_folder(&src).unwrap();
    assert_eq!(id, "acme.demo");
    assert!(exts.join("acme.demo/main.js").is_file());
    let info = find(&host, "acme.demo");
    assert_eq!(info.state, ExtState::Active);
    assert_eq!(info.kind, Kind::JavaScript);
    host.execute("acme.demo", "demo.greet").unwrap();
    assert_eq!(messages(&events), vec!["hello"]);

    // Installing again upgrades in place; a missing folder is a clean error.
    host.install_folder(&src).unwrap();
    assert_eq!(host.list().len(), 1);
    assert!(host.install_folder(&root.join("nope")).is_err());

    host.uninstall("acme.demo").unwrap();
    assert!(host.list().is_empty());
    assert!(!exts.join("acme.demo").exists());
    assert!(host.uninstall("acme.demo").is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_second_folder_with_the_same_id_is_refused() {
    let root = tmp("dupe");
    let exts = root.join("exts");
    write_demo(&exts.join("manually-copied"));
    let (host, _events) = start(&exts);
    let src = root.join("src");
    write_demo(&src);
    let err = host.install_folder(&src).unwrap_err();
    assert!(err.contains("already installed"), "{err}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn disabling_is_persisted_and_stops_the_extension() {
    let root = tmp("disable");
    let exts = root.join("exts");
    write_demo(&exts.join("demo"));
    let (host, events) = start(&exts);
    assert_eq!(find(&host, "acme.demo").state, ExtState::Active);
    assert_eq!(find(&host, "acme.demo").providers.len(), 1);

    host.set_enabled("acme.demo", false).unwrap();
    let info = find(&host, "acme.demo");
    assert_eq!(info.state, ExtState::Disabled);
    assert!(
        info.providers.is_empty(),
        "providers go away with the extension"
    );
    assert!(info.commands.iter().all(|c| !c.registered));
    assert!(
        events
            .try_iter()
            .any(|e| matches!(e, HostEvent::Stopped { extension } if extension == "acme.demo"))
    );
    let err = host.execute("acme.demo", "demo.greet").unwrap_err();
    assert!(err.contains("disabled"), "{err}");
    assert!(host.set_enabled("nobody.nothing", true).is_err());

    // A fresh host (an app restart) still sees it disabled…
    let (again, _events) = start(&exts);
    assert_eq!(find(&again, "acme.demo").state, ExtState::Disabled);
    // …and enabling brings it back.
    again.set_enabled("acme.demo", true).unwrap();
    let info = find(&again, "acme.demo");
    assert_eq!(info.state, ExtState::Active);
    assert!(info.commands[0].registered);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn configuration_schema_values_and_change_events() {
    let root = tmp("config");
    let exts = root.join("exts");
    write_demo(&exts.join("demo"));
    let (host, events) = start(&exts);

    let info = find(&host, "acme.demo");
    let field = |key: &str| {
        info.configuration
            .iter()
            .find(|f| f.key == key)
            .unwrap_or_else(|| panic!("{key}"))
            .clone()
    };
    assert_eq!(info.configuration.len(), 5);
    assert_eq!(field("demo.greeting").kind, ConfigKind::String);
    assert_eq!(field("demo.greeting").value, json!("hello"));
    assert!(!field("demo.greeting").modified);
    assert_eq!(field("demo.times").kind, ConfigKind::Integer);
    assert_eq!(field("demo.times").maximum, Some(5.0));
    assert_eq!(field("demo.loud").kind, ConfigKind::Boolean);
    assert_eq!(field("demo.mode").choices, vec![json!("a"), json!("b")]);
    assert!(field("demo.secret").hidden);

    // The extension reads what the user saved, and is told about the change.
    host.set_config("demo.greeting", json!("howdy")).unwrap();
    assert_eq!(messages(&events), vec!["changed"]);
    host.execute("acme.demo", "demo.greet").unwrap();
    assert_eq!(messages(&events), vec!["howdy"]);
    let info = find(&host, "acme.demo");
    let greeting = info
        .configuration
        .iter()
        .find(|f| f.key == "demo.greeting")
        .unwrap();
    assert!(greeting.modified);
    assert_eq!(greeting.value, json!("howdy"));

    // Bad values are rejected and leave the old value alone.
    assert!(host.set_config("demo.times", json!(9)).is_err());
    assert!(host.set_config("demo.times", json!("two")).is_err());
    assert!(host.set_config("demo.mode", json!("c")).is_err());
    assert!(host.set_config("demo.loud", json!(1)).is_err());
    host.set_config("demo.times", json!(3)).unwrap();
    let _ = messages(&events);

    // Persisted across a restart.
    let (again, events) = start(&exts);
    let info = find(&again, "acme.demo");
    let value = |key: &str| {
        info.configuration
            .iter()
            .find(|f| f.key == key)
            .unwrap()
            .value
            .clone()
    };
    assert_eq!(value("demo.greeting"), json!("howdy"));
    assert_eq!(value("demo.times"), json!(3));
    again.execute("acme.demo", "demo.greet").unwrap();
    assert_eq!(messages(&events), vec!["howdy"]);

    // Null resets to the default.
    again.set_config("demo.greeting", json!(null)).unwrap();
    again.execute("acme.demo", "demo.greet").unwrap();
    assert_eq!(messages(&events).last().map(String::as_str), Some("hello"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn menus_are_listed_with_titles_and_registration() {
    let root = tmp("menus");
    let exts = root.join("exts");
    write_demo(&exts.join("demo"));
    let (host, events) = start(&exts);
    let info = find(&host, "acme.demo");
    let container = info
        .menus
        .iter()
        .find(|m| m.menu == "dashboard/container")
        .unwrap();
    assert_eq!(container.title, "Greet container");
    assert!(container.registered);
    let image = info
        .menus
        .iter()
        .find(|m| m.menu == "dashboard/image")
        .unwrap();
    assert_eq!(image.title, "demo.missing", "falls back to the command id");
    assert!(!image.registered, "the extension never registered it");

    // Menu commands receive the row they were invoked on.
    host.execute_with("acme.demo", "demo.greet", vec![json!({ "Id": "abc" })])
        .unwrap();
    assert_eq!(messages(&events), vec!["hello:abc"]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn menu_entries_honour_their_when_clauses() {
    let root = tmp("when");
    let exts = root.join("exts");
    let dir = exts.join("demo");
    fs::create_dir_all(&dir).unwrap();
    let manifest = DEMO_MANIFEST.replace(
        r#"[{ "command": "demo.greet", "title": "Greet container" }]"#,
        r#"[
          { "command": "demo.greet", "title": "Always" },
          { "command": "demo.greet", "title": "Running only", "when": "containerState == 'running'" },
          { "command": "demo.greet", "title": "Stopped only", "when": "!containerRunning && containerImage != ''" },
          { "command": "demo.greet", "title": "Broken", "when": "containerState ==" }
        ]"#,
    );
    fs::write(dir.join("package.json"), manifest).unwrap();
    fs::write(dir.join("main.js"), DEMO_SOURCE).unwrap();
    let (host, _events) = start(&exts);
    let info = find(&host, "acme.demo");
    let entries: Vec<_> = info
        .menus
        .iter()
        .filter(|m| m.menu == "dashboard/container")
        .collect();
    assert_eq!(entries.len(), 4);
    let broken = entries.iter().find(|m| m.title == "Broken").unwrap();
    assert!(broken.when.is_none());
    assert!(
        broken
            .when_error
            .as_deref()
            .is_some_and(|e| e.contains("position")),
        "a rejected clause says why: {:?}",
        broken.when_error
    );

    let titles = |row: serde_json::Value| -> Vec<String> {
        let context = skie_extensions::when::menu_context("dashboard/container", &row);
        entries
            .iter()
            .filter(|m| m.is_visible(&context))
            .map(|m| m.title.clone())
            .collect()
    };
    assert_eq!(
        titles(json!({ "State": "running", "Image": "nginx" })),
        vec!["Always", "Running only"]
    );
    assert_eq!(
        titles(json!({ "State": "exited", "Image": "nginx" })),
        vec!["Always", "Stopped only"]
    );
    // The broken entry is never shown, whatever the row.
    assert!(!titles(json!({})).contains(&"Broken".to_owned()));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn registry_suggestions_are_listed_validated_and_withdrawn() {
    let root = tmp("registries");
    let exts = root.join("exts");
    let dir = exts.join("demo");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("package.json"), DEMO_MANIFEST).unwrap();
    fs::write(
        dir.join("main.js"),
        "
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  ctx.subscriptions.push(api.commands.registerCommand('demo.greet', () => {}));
  api.registry.suggestRegistry({ name: 'Acme', url: 'registry.acme.test' });
  // Same host again: replaces the entry instead of duplicating it.
  api.registry.suggestRegistry({ name: 'Acme Corp', url: 'registry.acme.test' });
  api.registry.suggestRegistry({ url: 'ghcr.test:5000' });
  const gone = api.registry.suggestRegistry({ name: 'Temp', url: 'temp.test' });
  gone.dispose();
  try { api.registry.suggestRegistry({ name: 'Bad', url: 'https://bad.test/path' }); }
  catch (e) { api.commands.registerCommand('demo.rejected', () => {}); }
};
",
    )
    .unwrap();
    let (host, _events) = start(&exts);
    let info = find(&host, "acme.demo");
    assert_eq!(info.state, ExtState::Active, "{:?}", info.state);
    let seen: Vec<_> = info
        .registries
        .iter()
        .map(|r| (r.name.as_str(), r.url.as_str()))
        .collect();
    assert_eq!(
        seen,
        vec![
            ("Acme Corp", "registry.acme.test"),
            // No name: the host stands in for it.
            ("ghcr.test:5000", "ghcr.test:5000"),
        ]
    );
    // The URL with a scheme was rejected, which the extension saw as an exception.
    assert!(
        find(&host, "acme.demo")
            .commands
            .iter()
            .any(|c| c.id == "demo.rejected")
    );

    // Disabling the extension withdraws everything it suggested.
    host.set_enabled("acme.demo", false).unwrap();
    assert!(find(&host, "acme.demo").registries.is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn tray_menu_items_are_announced_updated_and_removed() {
    let root = tmp("tray");
    let exts = root.join("exts");
    let dir = exts.join("demo");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("package.json"), DEMO_MANIFEST).unwrap();
    fs::write(
        dir.join("main.js"),
        "
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  ctx.subscriptions.push(api.commands.registerCommand('demo.greet', () => {}));
  const item = api.tray.registerMenuItem({ id: 'toggle', label: 'Toggle', checked: false, command: 'demo.greet' });
  item.update({ label: 'Toggle!', checked: true, enabled: false });
  const gone = api.tray.registerMenuItem({ id: 'temp', label: 'Temp' });
  gone.dispose();
  ctx.subscriptions.push(item);
};
",
    )
    .unwrap();
    let (host, events) = start(&exts);
    assert_eq!(find(&host, "acme.demo").state, ExtState::Active);

    // (id, label, enabled, checked, command, visible), in the order the extension did things.
    let seen: Vec<_> = events
        .try_iter()
        .filter_map(|e| match e {
            HostEvent::TrayItem {
                extension,
                id,
                label,
                enabled,
                checked,
                command,
                visible,
            } if extension == "acme.demo" => Some((id, label, enabled, checked, command, visible)),
            _ => None,
        })
        .collect();
    let item = |id: &str, label: &str, enabled, checked, command: &str, visible| {
        (
            id.to_owned(),
            label.to_owned(),
            enabled,
            checked,
            command.to_owned(),
            visible,
        )
    };
    assert_eq!(
        seen,
        vec![
            item("toggle", "Toggle", true, Some(false), "demo.greet", true),
            item("toggle", "Toggle!", false, Some(true), "demo.greet", true),
            // No `command` given: the item's id is the command.
            item("temp", "Temp", true, None, "temp", true),
            item("temp", "Temp", true, None, "temp", false),
        ]
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn providers_expose_status_connections_and_lifecycle() {
    let root = tmp("providers");
    let exts = root.join("exts");
    write_demo(&exts.join("demo"));
    let (host, _events) = start(&exts);
    let provider = find(&host, "acme.demo").providers[0].clone();
    assert_eq!(provider.id, "demo");
    assert_eq!(provider.name, "Demo Engine");
    assert_eq!(provider.status, "stopped");
    assert!(provider.can_control);
    assert_eq!(provider.connections.len(), 1);
    assert_eq!(provider.connections[0].name, "demo-machine");
    assert_eq!(provider.connections[0].endpoint, "/tmp/demo.sock");

    host.provider_lifecycle("acme.demo", "demo", "start")
        .unwrap();
    assert_eq!(find(&host, "acme.demo").providers[0].status, "started");
    host.provider_lifecycle("acme.demo", "demo", "stop")
        .unwrap();
    assert_eq!(find(&host, "acme.demo").providers[0].status, "stopped");
    assert!(
        host.provider_lifecycle("acme.demo", "demo", "explode")
            .is_err()
    );
    assert!(
        host.provider_lifecycle("acme.demo", "nope", "start")
            .is_err()
    );
    let _ = fs::remove_dir_all(root);
}

// ---- WASM ----

fn wasm_fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../skie-wasm/tests/fixtures/hello-wasm")
}

/// Copies just the manifest and the built component (not the guest crate's `target/`).
fn stage_wasm(dest: &Path) {
    fs::create_dir_all(dest).unwrap();
    for file in ["package.json", "hello.wasm"] {
        fs::copy(wasm_fixture().join(file), dest.join(file)).unwrap();
    }
}

#[test]
fn wasm_extensions_run_next_to_js_ones() {
    let root = tmp("wasm");
    let (src, exts) = (root.join("src"), root.join("exts"));
    stage_wasm(&src);
    write_demo(&exts.join("demo"));
    let (host, events) = start(&exts);

    let id = host.install_folder(&src).unwrap();
    assert_eq!(id, "skie.hello-wasm");
    let info = find(&host, &id);
    assert_eq!(info.kind, Kind::Wasm);
    assert_eq!(info.state, ExtState::Active, "{:?}", info.state);
    assert!(info.commands.iter().all(|c| c.registered));
    assert_eq!(info.providers[0].name, "Hello WASM");
    assert_eq!(info.providers[0].status, "ready");
    assert_eq!(find(&host, "acme.demo").kind, Kind::JavaScript);

    // activate() put an item in the status bar.
    let status = events.try_iter().find_map(|e| match e {
        HostEvent::StatusBar {
            extension,
            text,
            command,
            visible,
            ..
        } if extension == id => Some((text, command, visible)),
        _ => None,
    });
    assert_eq!(
        status,
        Some(("Hello from WASM".into(), "hello-wasm.say".into(), true))
    );

    // Commands use the shared configuration store.
    host.execute(&id, "hello-wasm.say").unwrap();
    assert_eq!(messages(&events), vec!["Hello from WASM!"]);
    host.set_config("hello-wasm.greeting", json!("Bonjour"))
        .unwrap();
    host.execute(&id, "hello-wasm.say").unwrap();
    assert_eq!(messages(&events), vec!["Bonjour"]);

    // Engine calls fail cleanly without Podman; guest errors surface as command errors.
    let err = host.execute(&id, "hello-wasm.count").unwrap_err();
    assert!(err.contains("Podman is not connected"), "{err}");

    // Provider lifecycle goes through the guest.
    host.provider_lifecycle(&id, "hello-wasm", "start").unwrap();
    assert_eq!(find(&host, &id).providers[0].status, "started");

    // Disabling deactivates it (the guest disposes its provider) and clears its status item.
    host.set_enabled(&id, false).unwrap();
    assert_eq!(find(&host, &id).state, ExtState::Disabled);
    assert!(find(&host, &id).providers.is_empty());
    assert!(
        events
            .try_iter()
            .any(|e| matches!(e, HostEvent::Stopped { extension } if extension == id))
    );
    host.set_enabled(&id, true).unwrap();
    assert_eq!(find(&host, &id).state, ExtState::Active);
    host.uninstall(&id).unwrap();
    assert_eq!(host.list().len(), 1);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn wasm_extensions_can_add_tray_items_and_follow_configuration() {
    let root = tmp("wasmtray");
    let (src, exts) = (root.join("src"), root.join("exts"));
    stage_wasm(&src);
    let (host, events) = start(&exts);
    let id = host.install_folder(&src).unwrap();
    assert_eq!(find(&host, &id).state, ExtState::Active);

    // (id, label, checked, command, visible)
    let tray = |events: &Receiver<HostEvent>| -> Vec<(String, String, Option<bool>, String, bool)> {
        events
            .try_iter()
            .filter_map(|e| match e {
                HostEvent::TrayItem {
                    extension,
                    id,
                    label,
                    checked,
                    command,
                    visible,
                    ..
                } if extension == "skie.hello-wasm" => Some((id, label, checked, command, visible)),
                _ => None,
            })
            .collect()
    };
    let item = |id: &str, label: &str, checked, command: &str| {
        (
            id.to_owned(),
            label.to_owned(),
            checked,
            command.to_owned(),
            true,
        )
    };
    assert_eq!(
        tray(&events),
        vec![
            // An empty command in the guest means "the id".
            item("hello-wasm.say", "Say hello (WASM)", None, "hello-wasm.say"),
            item(
                "hello-wasm.loud",
                "Loud greetings",
                Some(false),
                "hello-wasm.loud"
            ),
        ]
    );

    // Running a tray item's command lets the guest update the item.
    host.execute(&id, "hello-wasm.loud").unwrap();
    assert_eq!(
        tray(&events),
        vec![item(
            "hello-wasm.loud",
            "Loud greetings",
            Some(true),
            "hello-wasm.loud"
        )]
    );

    // A configuration change reaches the guest, which reads the new value and rewrites its status item.
    host.set_config("hello-wasm.greeting", json!("Salut"))
        .unwrap();
    let status: Vec<_> = events
        .try_iter()
        .filter_map(|e| match e {
            HostEvent::StatusBar {
                extension, text, ..
            } if extension == id => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(status, vec!["Salut".to_owned()]);

    // The guest suggested a registry on activation.
    let info = find(&host, &id);
    assert_eq!(info.registries.len(), 1);
    assert_eq!(info.registries[0].name, "Hello Registry");
    assert_eq!(info.registries[0].url, "registry.hello.example:5000");

    // Other keys are ignored by this guest.
    host.set_config("something.else", json!(1)).ok();
    assert!(
        !events
            .try_iter()
            .any(|e| matches!(e, HostEvent::StatusBar { .. }))
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_corrupt_wasm_file_fails_only_that_extension() {
    let root = tmp("badwasm");
    let exts = root.join("exts");
    let bad = exts.join("bad");
    fs::create_dir_all(&bad).unwrap();
    fs::write(
        bad.join("package.json"),
        r#"{"name":"bad","wasm":"./x.wasm"}"#,
    )
    .unwrap();
    fs::write(bad.join("x.wasm"), b"not a component").unwrap();
    write_demo(&exts.join("demo"));
    let (host, _events) = start(&exts);
    assert!(matches!(find(&host, "bad").state, ExtState::Failed(_)));
    assert_eq!(find(&host, "acme.demo").state, ExtState::Active);
    let _ = fs::remove_dir_all(root);
}

// ---- OCI ----

fn tar_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (path, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, path, *data).unwrap();
    }
    b.into_inner().unwrap()
}

/// A fake Podman API serving this many image pulls and `save`s, returning the request lines it saw.
fn fake_podman(sock: &Path, archive: Vec<u8>, requests: usize) -> thread::JoinHandle<Vec<String>> {
    let _ = fs::remove_file(sock);
    let listener = skie_podman::transport::Listener::bind(sock).unwrap();
    thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..requests {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 4096];
            let n = conn.read(&mut buf).unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).into_owned();
            let line = request.lines().next().unwrap_or_default().to_owned();
            let body: &[u8] = if line.contains("/images/pull") {
                br#"{"id":"abc","images":["abc"]}"#
            } else {
                &archive
            };
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            conn.write_all(head.as_bytes()).unwrap();
            conn.write_all(body).unwrap();
            seen.push(line);
        }
        seen
    })
}

#[test]
fn install_from_an_oci_image() {
    let root = tmp("oci");
    let exts = root.join("exts");
    let sock = skie_podman::transport::test_endpoint("oci");

    let layer = tar_of(&[
        ("bin/sh", b"noise"),
        ("extension/package.json", DEMO_MANIFEST.as_bytes()),
        ("extension/main.js", DEMO_SOURCE.as_bytes()),
    ]);
    let archive = tar_of(&[
        ("manifest.json", br#"[{"Layers":["abc/layer.tar"]}]"#),
        ("abc/layer.tar", &layer),
    ]);
    let server = fake_podman(&sock, archive, 2);

    let client_sock = sock.clone();
    let (host, events) = ExtensionHost::start(
        exts.clone(),
        Arc::new(move || Some(Client::new(client_sock.clone()))),
    );
    let id = host.install_oci("ghcr.io/acme/demo-ext:1.0").unwrap();
    assert_eq!(id, "acme.demo");
    assert_eq!(find(&host, &id).state, ExtState::Active);
    host.execute(&id, "demo.greet").unwrap();
    assert_eq!(messages(&events), vec!["hello"]);

    let seen = server.join().unwrap();
    assert!(
        seen[0].starts_with("POST /v5.0.0/libpod/images/pull?reference=ghcr.io/acme/demo-ext:1.0"),
        "{seen:?}"
    );
    assert!(
        seen[1].starts_with("GET /v5.0.0/libpod/images/ghcr.io/acme/demo-ext:1.0/get"),
        "{seen:?}"
    );
    // No staging leftovers next to the installed extension.
    let leftovers: Vec<_> = fs::read_dir(&exts)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".staging"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let _ = fs::remove_file(sock);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn an_image_built_here_is_not_pulled() {
    let root = tmp("oci-local");
    let sock = skie_podman::transport::test_endpoint("oci-local");
    let layer = tar_of(&[
        ("extension/package.json", DEMO_MANIFEST.as_bytes()),
        ("extension/main.js", DEMO_SOURCE.as_bytes()),
    ]);
    let archive = tar_of(&[
        ("manifest.json", br#"[{"Layers":["abc/layer.tar"]}]"#),
        ("abc/layer.tar", &layer),
    ]);
    let server = fake_podman(&sock, archive, 1);
    let client_sock = sock.clone();
    let (host, _events) = ExtensionHost::start(
        root.join("exts"),
        Arc::new(move || Some(Client::new(client_sock.clone()))),
    );
    assert_eq!(
        host.install_oci("localhost/demo-ext:1"),
        Ok("acme.demo".to_owned())
    );
    let seen = server.join().unwrap();
    assert!(
        seen[0].starts_with("GET /v5.0.0/libpod/images/localhost/demo-ext:1/get"),
        "{seen:?}"
    );
    let _ = fs::remove_file(sock);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn oci_install_needs_podman() {
    let root = tmp("oci-offline");
    let (host, _events) = start(&root.join("exts"));
    let err = host.install_oci("x/y:1").unwrap_err();
    assert!(err.contains("Podman is not connected"), "{err}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn level_is_reexported_for_ui_code() {
    // Keeps the public API surface the app depends on compiling.
    assert_ne!(Level::Info, Level::Error);
}
