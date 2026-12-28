//! Registry providers and credential-bearing registry registrations.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::needless_raw_strings,
    clippy::needless_raw_string_hashes,
    reason = "integration tests: raw JavaScript fixtures and failed assertions are the failure report"
)]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, mpsc::Receiver},
};

use serde_json::{Value, json};
use skie_extensions::{
    ExtensionHost, HostEvent, ProvidedLogin, RegistryProvider, provided_logins, registry_providers,
};
use skie_podman::registry::RegistryAuth;

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("skie-registry-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_extension(root: &Path, folder: &str, name: &str, source: &str) {
    let dir = root.join(folder);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("package.json"),
        format!(r#"{{"name":"{name}","publisher":"acme","version":"1.0.0","main":"main.js"}}"#),
    )
    .unwrap();
    fs::write(dir.join("main.js"), source).unwrap();
}

fn start(dir: &Path) -> (ExtensionHost, Receiver<HostEvent>) {
    ExtensionHost::start(dir.to_path_buf(), Arc::new(|| None))
}

fn messages(rx: &Receiver<HostEvent>) -> Vec<String> {
    rx.try_iter()
        .filter_map(|event| match event {
            HostEvent::Message { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

const PROVIDER: &str = r#"
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  ctx.subscriptions.push(api.registry.registerRegistryProvider({
    name: 'quay',
    async create(options) {
      if (options.username === 'reject') throw new Error('registry rejected');
      if (options.username === 'invalid') return { source: 'quay' };
      return {
        source: 'quay',
        serverUrl: options.serverUrl,
        username: options.username,
        secret: options.secret,
        name: 'Quay extension',
      };
    },
  }));
};
"#;

const CONSUMER: &str = r#"
const api = require('@podman-desktop/api');
let registration;
exports.activate = (ctx) => {
  const registry = (secret) => ({
    source: 'consumer', serverUrl: 'registry.example.test', username: 'ada', secret,
  });
  ctx.subscriptions.push(
    api.registry.onDidRegisterRegistry((registry) => {
      api.window.showInformationMessage('registered:' + registry.source);
    }),
    api.registry.onDidUpdateRegistry((registry) => {
      api.window.showInformationMessage('updated:' + registry.source);
    }),
    api.registry.onDidUnregisterRegistry((registry) => {
      api.window.showInformationMessage('unregistered:' + registry.source);
    }),
    api.commands.registerCommand('consumer.add', () => {
      registration = api.registry.registerRegistry(registry('first-secret'));
    }),
    api.commands.registerCommand('consumer.duplicate', () => {
      api.registry.registerRegistry(registry('first-secret'));
    }),
    api.commands.registerCommand('consumer.update', () => {
      registration = api.registry.registerRegistry(registry('updated-secret'));
    }),
    api.commands.registerCommand('consumer.remove', () => {
      registration.dispose();
    }),
  );
};
"#;

fn options(username: &str) -> Value {
    json!({
        "serverUrl": "quay.io",
        "username": username,
        "secret": "native-secret",
    })
}

#[test]
fn a_login_kept_by_an_extension_can_be_used_until_the_extension_stops() {
    let root = tmp("logins");
    write_extension(&root, "provider", "provider", PROVIDER);
    let (host, events) = start(&root);
    assert_eq!(
        registry_providers(&host.list()),
        [RegistryProvider {
            extension: "provider".to_owned(),
            name: "quay".to_owned(),
        }]
    );
    let logins = host.registry_logins();
    assert_eq!(logins.auth_for("quay.io"), None);

    let login = RegistryAuth {
        registry: "https://Quay.io/v2".to_owned(),
        username: "ada".to_owned(),
        password: "native-secret".to_owned(),
    };
    let _ = events.try_iter().count();
    host.log_in("quay", &login).unwrap();
    assert!(
        events.try_iter().any(|event| event == HostEvent::Changed),
        "the lists on screen are read again"
    );
    let found = logins.auth_for_reference("quay.io/ada/app:1").unwrap();
    assert_eq!(
        (found.registry.as_str(), found.username.as_str()),
        ("quay.io", "ada")
    );
    assert_eq!(found.password, "native-secret");
    assert_eq!(logins.auth_for_reference("nginx"), None, "only its own");
    assert_eq!(
        provided_logins(&host.list()),
        [ProvidedLogin {
            extension: "provider".to_owned(),
            registry: "quay.io".to_owned(),
            username: "ada".to_owned(),
        }]
    );

    host.set_enabled("acme.provider", false).unwrap();
    assert_eq!(logins.auth_for("quay.io"), None);
    assert_eq!(registry_providers(&host.list()), []);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn native_creation_uses_the_extension_provider_and_deduplicates_registrations() {
    let root = tmp("native");
    write_extension(&root, "provider", "provider", PROVIDER);
    write_extension(&root, "consumer", "consumer", CONSUMER);
    let (host, events) = start(&root);

    let registry = host.create_registry("quay", options("ada")).unwrap();
    assert_eq!(registry["source"], "quay");
    assert_eq!(registry["name"], "Quay extension");
    assert_eq!(messages(&events), vec!["registered:quay"]);

    host.create_registry("quay", options("ada")).unwrap();
    assert!(messages(&events).is_empty());

    let error = host.create_registry("quay", options("reject")).unwrap_err();
    assert!(error.contains("registry rejected"), "{error}");
    let error = host
        .create_registry("quay", options("invalid"))
        .unwrap_err();
    assert!(error.contains("serverUrl"), "{error}");
    let error = host
        .create_registry("quay", json!({ "serverUrl": "quay.io" }))
        .unwrap_err();
    assert!(error.contains("username"), "{error}");
    let error = host.create_registry("missing", options("ada")).unwrap_err();
    assert!(error.contains("not registered"), "{error}");

    assert!(!format!("{:?}", host.list()).contains("native-secret"));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn registrations_emit_events_update_and_dispose_without_leaking_secrets() {
    let root = tmp("events");
    write_extension(&root, "consumer", "consumer", CONSUMER);
    let (host, events) = start(&root);

    host.execute("acme.consumer", "consumer.add").unwrap();
    assert_eq!(messages(&events), vec!["registered:consumer"]);
    host.execute("acme.consumer", "consumer.duplicate").unwrap();
    assert!(messages(&events).is_empty());
    host.execute("acme.consumer", "consumer.update").unwrap();
    assert_eq!(messages(&events), vec!["updated:consumer"]);
    host.execute("acme.consumer", "consumer.remove").unwrap();
    assert_eq!(messages(&events), vec!["unregistered:consumer"]);

    let state = format!("{:?}", host.list());
    for secret in ["first-secret", "updated-secret"] {
        assert!(!state.contains(secret), "UI state exposed {secret}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn authentication_and_registry_providers_can_share_a_name() {
    let root = tmp("shared-name");
    write_extension(
        &root,
        "provider",
        "provider",
        r#"
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  ctx.subscriptions.push(
    api.authentication.registerAuthenticationProvider('shared', 'Shared', {
      async getSessions() { return []; },
      async createSession() { throw new Error('not needed'); },
      async removeSession() {},
    }),
    api.registry.registerRegistryProvider({
      name: 'shared',
      async create(options) {
        return { source: 'shared', serverUrl: options.serverUrl, username: options.username, secret: options.secret };
      },
    }),
  );
};
"#,
    );
    let (host, _events) = start(&root);

    let registry = host.create_registry("shared", options("ada")).unwrap();
    assert_eq!(registry["source"], "shared");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn disposal_removes_only_the_matching_username() {
    let root = tmp("usernames");
    write_extension(
        &root,
        "consumer",
        "consumer",
        r#"
const api = require('@podman-desktop/api');
const registrations = {};
const registry = (username) => ({ source: 'consumer', serverUrl: 'registry.example.test', username, secret: 'secret' });
exports.activate = (ctx) => {
  ctx.subscriptions.push(
    api.registry.onDidRegisterRegistry((registry) => api.window.showInformationMessage('registered:' + registry.username)),
    api.registry.onDidUpdateRegistry((registry) => api.window.showInformationMessage('updated:' + registry.username)),
    api.registry.onDidUnregisterRegistry((registry) => api.window.showInformationMessage('unregistered:' + registry.username)),
    api.commands.registerCommand('consumer.add', (username) => { registrations[username] = api.registry.registerRegistry(registry(username)); }),
    api.commands.registerCommand('consumer.update', (username) => {
      registrations[username] = api.registry.registerRegistry({ ...registry(username), secret: 'updated-secret' });
    }),
    api.commands.registerCommand('consumer.remove', (username) => registrations[username].dispose()),
  );
};
"#,
    );
    let (host, events) = start(&root);

    host.execute_with("acme.consumer", "consumer.add", vec![json!("ada")])
        .unwrap();
    host.execute_with("acme.consumer", "consumer.add", vec![json!("grace")])
        .unwrap();
    host.execute_with("acme.consumer", "consumer.remove", vec![json!("grace")])
        .unwrap();
    host.execute_with("acme.consumer", "consumer.update", vec![json!("ada")])
        .unwrap();

    assert_eq!(
        messages(&events),
        vec![
            "registered:ada",
            "registered:grace",
            "unregistered:grace",
            "updated:ada",
        ]
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_timed_out_native_request_ignores_a_late_registry() {
    let root = tmp("timeout");
    write_extension(
        &root,
        "provider",
        "provider",
        r#"
const api = require('@podman-desktop/api');
let finish;
exports.activate = (ctx) => {
  ctx.subscriptions.push(
    api.registry.onDidRegisterRegistry((registry) => api.window.showInformationMessage('late:' + registry.username)),
    api.registry.registerRegistryProvider({
      name: 'slow',
      async create() { return new Promise((resolve) => { finish = resolve; }); },
    }),
    api.commands.registerCommand('provider.finish', () => {
      finish({ source: 'slow', serverUrl: 'quay.io', username: 'late', secret: 'late-secret' });
    }),
  );
};
"#,
    );
    let (host, events) = start(&root);

    let error = host.create_registry("slow", options("ada")).unwrap_err();
    assert!(error.contains("did not finish"), "{error}");
    host.execute("acme.provider", "provider.finish").unwrap();
    assert!(messages(&events).is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn disabling_an_owner_removes_its_registries_and_provider() {
    let root = tmp("cleanup");
    write_extension(&root, "provider", "provider", PROVIDER);
    write_extension(&root, "consumer", "consumer", CONSUMER);
    let (host, events) = start(&root);

    host.create_registry("quay", options("ada")).unwrap();
    assert_eq!(messages(&events), vec!["registered:quay"]);
    host.set_enabled("acme.provider", false).unwrap();
    assert_eq!(messages(&events), vec!["unregistered:quay"]);
    assert!(host.create_registry("quay", options("ada")).is_err());

    host.set_enabled("acme.provider", true).unwrap();
    host.create_registry("quay", options("ada")).unwrap();
    assert_eq!(messages(&events), vec!["registered:quay"]);
    let _ = fs::remove_dir_all(root);
}
