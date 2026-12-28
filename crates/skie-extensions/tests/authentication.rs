//! Cross-extension authentication providers, exercised through the public extension API.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::needless_raw_strings,
    clippy::needless_raw_string_hashes,
    reason = "integration tests: raw JavaScript fixtures and failed assertions are the failure report"
)]

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, mpsc::Receiver},
};

use skie_extensions::{ExtState, ExtensionHost, HostEvent};

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("skie-auth-{name}-{}", std::process::id()));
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
const sessions = [
  { id: 'read', accessToken: 'read-secret', account: { id: 'ada', label: 'Ada' }, scopes: ['read'] },
  { id: 'second', accessToken: 'second-secret', account: { id: 'grace', label: 'Grace' }, scopes: ['read'] },
];
const changes = new api.EventEmitter();
let registration;
let creates = 0;
exports.activate = (ctx) => {
  registration = api.authentication.registerAuthenticationProvider('acme.auth', 'Acme', {
    onDidChangeSessions: changes.event,
    async getSessions(scopes) {
      return sessions.filter((session) => scopes.every((scope) => session.scopes.includes(scope)));
    },
    async createSession(scopes) {
      creates += 1;
      return {
        id: 'created-' + creates,
        accessToken: 'created-secret-' + creates,
        account: { id: 'ada', label: 'Created' },
        scopes,
      };
    },
    async removeSession(id) {
      const index = sessions.findIndex((session) => session.id === id);
      if (index >= 0) sessions.splice(index, 1);
    },
  });
  ctx.subscriptions.push(
    registration,
    api.commands.registerCommand('provider.change', () => {
      changes.fire({ added: [sessions[0]], removed: [], changed: [] });
    }),
  );
};
"#;

const CONSUMER: &str = r#"
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  ctx.subscriptions.push(
    api.authentication.onDidChangeSessions((event) => {
      api.window.showInformationMessage('event:' + event.provider.id);
    }),
    api.commands.registerCommand('consumer.existing', async () => {
      const session = await api.authentication.getSession('acme.auth', ['read'], { createIfNone: true });
      api.window.showInformationMessage(session.account.label + ':' + session.scopes.join(','));
    }),
    api.commands.registerCommand('consumer.missing', async () => {
      const session = await api.authentication.getSession('acme.auth', ['write']);
      api.window.showInformationMessage(String(session));
    }),
    api.commands.registerCommand('consumer.create', async () => {
      const session = await api.authentication.getSession('acme.auth', ['write'], { createIfNone: true });
      api.window.showInformationMessage(session.account.label + ':' + session.scopes.join(','));
    }),
    api.commands.registerCommand('consumer.fresh', async () => {
      const session = await api.authentication.getSession('acme.auth', ['read'], { forceNewSession: true });
      api.window.showInformationMessage(session.id);
    }),
    api.commands.registerCommand('consumer.unknown', async () => {
      await api.authentication.getSession('nobody.auth', [], { silent: true });
    }),
    api.commands.registerCommand('consumer.invalidOptions', async () => {
      await api.authentication.getSession('acme.auth', [], { silent: true, createIfNone: true });
    }),
  );
};
"#;

#[test]
fn sessions_are_shared_without_exposing_tokens_to_ui_state() {
    let root = tmp("sessions");
    write_extension(&root, "provider", "provider", PROVIDER);
    write_extension(&root, "consumer", "consumer", CONSUMER);
    let (host, events) = start(&root);

    host.execute("acme.consumer", "consumer.existing").unwrap();
    assert_eq!(messages(&events), vec!["Ada:read"]);

    host.execute("acme.consumer", "consumer.missing").unwrap();
    assert_eq!(messages(&events), vec!["undefined"]);

    host.execute("acme.consumer", "consumer.create").unwrap();
    assert_eq!(messages(&events), vec!["Created:write"]);

    host.execute("acme.consumer", "consumer.fresh").unwrap();
    assert_eq!(messages(&events), vec!["created-2"]);

    host.execute("acme.provider", "provider.change").unwrap();
    assert_eq!(messages(&events), vec!["event:acme.auth"]);

    let state = format!("{:?}", host.list());
    for secret in ["read-secret", "second-secret", "created-secret"] {
        assert!(!state.contains(secret), "UI state exposed {secret}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn provider_errors_and_invalid_requests_reject_the_caller() {
    let root = tmp("errors");
    write_extension(&root, "provider", "provider", PROVIDER);
    write_extension(&root, "consumer", "consumer", CONSUMER);
    let (host, _events) = start(&root);

    let err = host
        .execute("acme.consumer", "consumer.unknown")
        .unwrap_err();
    assert!(err.contains("nobody.auth"), "{err}");
    let err = host
        .execute("acme.consumer", "consumer.invalidOptions")
        .unwrap_err();
    assert!(err.contains("silent"), "{err}");

    write_extension(
        &root,
        "broken",
        "broken",
        r#"
const api = require('@podman-desktop/api');
exports.activate = () => {
  api.authentication.registerAuthenticationProvider('broken.auth', 'Broken', {
    onDidChangeSessions: new api.EventEmitter().event,
    async getSessions() { throw new Error('backend down'); },
    async createSession() { throw new Error('must not create'); },
    async removeSession() {},
  });
  api.commands.registerCommand('broken.read', async () => {
    await api.authentication.getSession('broken.auth', [], { createIfNone: true });
  });
};
"#,
    );
    host.reload();
    let err = host.execute("acme.broken", "broken.read").unwrap_err();
    assert!(err.contains("backend down"), "{err}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn duplicate_ids_fail_only_the_second_registration() {
    let root = tmp("duplicate");
    write_extension(&root, "one", "one", PROVIDER);
    write_extension(&root, "two", "two", PROVIDER);
    let (host, _events) = start(&root);

    let exts = host.list();
    assert_eq!(exts.len(), 2);
    assert!(exts.iter().any(|ext| ext.state == ExtState::Active));
    assert!(exts.iter().any(|ext| matches!(
        &ext.state,
        ExtState::Failed(message) if message.contains("acme.auth") && message.contains("already")
    )));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn authentication_requested_during_activation_is_completed() {
    let root = tmp("activation");
    write_extension(
        &root,
        "startup",
        "startup",
        r#"
const api = require('@podman-desktop/api');
exports.activate = () => {
  api.authentication.registerAuthenticationProvider('acme.startup', 'Startup', {
    async getSessions() {
      return [{ id: 'ready', accessToken: 'secret', account: { id: 'ada', label: 'Ada' }, scopes: [] }];
    },
    async createSession() { throw new Error('not needed'); },
    async removeSession() {},
  });
  api.authentication.getSession('acme.startup', []).then((session) => {
    api.window.showInformationMessage('startup:' + session.id);
  });
};
"#,
    );
    let (host, events) = start(&root);
    host.list();

    let events: Vec<_> = events.try_iter().collect();
    assert!(
        events.iter().any(|event| matches!(
            event,
            HostEvent::Message { text, .. } if text == "startup:ready"
        )),
        "{events:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn replacing_a_provider_rejects_the_old_pending_request() {
    let root = tmp("replace-pending");
    write_extension(
        &root,
        "provider",
        "provider",
        r#"
const api = require('@podman-desktop/api');
let registration;
let finishOld;
exports.activate = (ctx) => {
  registration = api.authentication.registerAuthenticationProvider('acme.replace', 'Replace', {
    async getSessions() { return new Promise((resolve) => { finishOld = resolve; }); },
    async createSession() { throw new Error('not needed'); },
    async removeSession() {},
  });
  ctx.subscriptions.push(api.commands.registerCommand('provider.replace', () => {
    registration.dispose();
    registration = api.authentication.registerAuthenticationProvider('acme.replace', 'Replace', {
      async getSessions() { return []; },
      async createSession() { throw new Error('not needed'); },
      async removeSession() {},
    });
    finishOld([{ id: 'stale', accessToken: 'stale-secret', account: { id: 'old', label: 'Old' }, scopes: [] }]);
  }));
};
"#,
    );
    write_extension(
        &root,
        "consumer",
        "consumer",
        r#"
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  ctx.subscriptions.push(api.commands.registerCommand('consumer.slow', async () => {
    try {
      const session = await api.authentication.getSession('acme.replace', []);
      api.window.showInformationMessage('unexpected:' + session.id);
    } catch (error) {
      api.window.showErrorMessage('rejected:' + error.message);
    }
  }));
};
"#,
    );
    let (host, events) = start(&root);
    host.execute("acme.consumer", "consumer.slow").unwrap();
    assert!(messages(&events).is_empty());

    host.execute("acme.provider", "provider.replace").unwrap();
    let messages = messages(&events);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("rejected:"), "{messages:?}");
    assert!(!messages[0].contains("unexpected:stale"), "{messages:?}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn stopping_a_caller_cancels_requests_that_are_still_queued() {
    let root = tmp("queued-caller");
    write_extension(
        &root,
        "provider",
        "provider",
        r#"
const api = require('@podman-desktop/api');
exports.activate = () => {
  api.authentication.registerAuthenticationProvider('acme.queued', 'Queued', {
    async getSessions() {
      api.window.showInformationMessage('provider-called');
      return new Promise(() => {});
    },
    async createSession() { throw new Error('not needed'); },
    async removeSession() {},
  });
};
"#,
    );
    write_extension(
        &root,
        "consumer",
        "consumer",
        r#"
const api = require('@podman-desktop/api');
exports.activate = (ctx) => {
  ctx.subscriptions.push(api.commands.registerCommand('consumer.flood', () => {
    for (let index = 0; index < 80; index += 1) {
      api.authentication.getSession('acme.queued', []).catch(() => {});
    }
  }));
};
"#,
    );
    let (host, events) = start(&root);
    host.execute("acme.consumer", "consumer.flood").unwrap();
    let listed = host.list();
    let initial: Vec<_> = events.try_iter().collect();
    assert!(
        initial.iter().any(|event| matches!(
            event,
            HostEvent::Message { text, .. } if text == "provider-called"
        )),
        "{initial:?}; {listed:?}"
    );

    host.set_enabled("acme.consumer", false).unwrap();
    assert!(messages(&events).is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn reload_replaces_registrations_and_disposal_withdraws_a_provider() {
    let root = tmp("reload");
    write_extension(&root, "provider", "provider", PROVIDER);
    write_extension(&root, "consumer", "consumer", CONSUMER);
    let (host, events) = start(&root);

    host.reload();
    host.execute("acme.consumer", "consumer.existing").unwrap();
    assert_eq!(messages(&events), vec!["Ada:read"]);

    host.set_enabled("acme.provider", false).unwrap();
    let err = host
        .execute("acme.consumer", "consumer.existing")
        .unwrap_err();
    assert!(err.contains("acme.auth"), "{err}");
    let _ = fs::remove_dir_all(root);
}
