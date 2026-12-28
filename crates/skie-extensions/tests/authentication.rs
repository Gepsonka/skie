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

use skie_extensions::{Account, ExtState, ExtensionHost, HostEvent, SignIn, Wanted};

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

/// A provider whose accounts change as the user signs in and out.
const ACCOUNTS: &str = r#"
const api = require('@podman-desktop/api');
const changes = new api.EventEmitter();
let sessions = [
  { id: 's1', accessToken: 'first-secret', account: { id: 'ada', label: 'Ada' }, scopes: ['read'] },
];
exports.activate = (ctx) => {
  ctx.subscriptions.push(
    api.authentication.registerAuthenticationProvider('acme.auth', 'Acme', {
      onDidChangeSessions: changes.event,
      async getSessions(scopes) {
        return scopes ? sessions.filter((s) => String(s.scopes) === String(scopes)) : sessions;
      },
      async createSession(scopes) {
        if (scopes.includes('admin')) throw new Error('admins only');
        const session = { id: 's2', accessToken: 'second-secret', account: { id: 'grace' }, scopes };
        sessions = [...sessions, session];
        changes.fire({ added: [session], removed: [], changed: [] });
        return session;
      },
      async removeSession(id) {
        if (id === 'stuck') throw new Error('cannot end it');
        sessions = sessions.filter((session) => session.id !== id);
        changes.fire({ added: [], removed: [], changed: [] });
      },
    }),
  );
};
"#;

fn sign_ins(host: &ExtensionHost, extension: &str) -> Vec<SignIn> {
    host.list()
        .into_iter()
        .find(|e| e.id == extension)
        .unwrap()
        .sign_ins
}

fn account(session: &str, label: &str, scopes: &[&str]) -> Account {
    Account {
        session: session.to_owned(),
        label: label.to_owned(),
        scopes: scopes.iter().map(|&scope| scope.to_owned()).collect(),
    }
}

#[test]
fn the_user_signs_in_where_an_extension_wants_it_and_out_again() {
    let root = tmp("accounts");
    write_extension(&root, "provider", "provider", ACCOUNTS);
    write_extension(&root, "consumer", "consumer", CONSUMER);
    let (host, events) = start(&root);

    let ada = account("s1", "Ada", &["read"]);
    let expected = SignIn {
        provider: "acme.auth".to_owned(),
        label: "Acme".to_owned(),
        can_sign_out: true,
        accounts: vec![ada.clone()],
        wanted: Vec::new(),
        problem: None,
    };
    assert_eq!(sign_ins(&host, "acme.provider"), vec![expected.clone()]);
    assert!(sign_ins(&host, "acme.consumer").is_empty());

    // An extension asks for a session there is none of. Asking twice is one wish.
    host.execute("acme.consumer", "consumer.missing").unwrap();
    host.execute("acme.consumer", "consumer.missing").unwrap();
    let wanted = Wanted {
        extension: "consumer".to_owned(),
        scopes: vec!["write".to_owned()],
    };
    assert_eq!(
        sign_ins(&host, "acme.provider"),
        vec![SignIn {
            wanted: vec![wanted.clone()],
            ..expected.clone()
        }]
    );

    messages(&events);
    assert_eq!(host.sign_in("acme.auth", &wanted.scopes), Ok(true));
    assert_eq!(
        messages(&events),
        vec!["event:acme.auth"],
        "the extension that waited hears of it"
    );
    // An account without a name goes by its id.
    let grace = account("s2", "grace", &["write"]);
    assert_eq!(
        sign_ins(&host, "acme.provider"),
        vec![SignIn {
            accounts: vec![ada, grace.clone()],
            ..expected.clone()
        }]
    );

    assert_eq!(host.sign_out("acme.auth", "s1"), Ok(true));
    assert_eq!(
        sign_ins(&host, "acme.provider"),
        vec![SignIn {
            accounts: vec![grace],
            ..expected
        }]
    );
    let state = format!("{:?}", host.list());
    assert!(!state.contains("-secret"), "{state}");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_refused_sign_in_says_why_and_changes_nothing() {
    let root = tmp("refused");
    write_extension(&root, "provider", "provider", ACCOUNTS);
    let (host, _events) = start(&root);
    let before = sign_ins(&host, "acme.provider");

    let err = host
        .sign_in("acme.auth", &["admin".to_owned()])
        .unwrap_err();
    assert!(err.contains("admins only"), "{err}");
    let err = host.sign_out("acme.auth", "stuck").unwrap_err();
    assert!(err.contains("cannot end it"), "{err}");
    let err = host.sign_in("nobody", &[]).unwrap_err();
    assert!(err.contains("nobody"), "{err}");
    assert_eq!(sign_ins(&host, "acme.provider"), before);

    // What waited for the extension goes with it.
    host.set_enabled("acme.provider", false).unwrap();
    assert!(sign_ins(&host, "acme.provider").is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn a_sign_in_may_wait_for_the_extension() {
    let root = tmp("slow");
    write_extension(
        &root,
        "slow",
        "slow",
        r#"
const api = require('@podman-desktop/api');
let answer;
let sessions = [];
exports.activate = () => {
  api.authentication.registerAuthenticationProvider('slow.auth', 'Slow', {
    async getSessions(scopes) { scopes.length; return sessions; },
    createSession(scopes) {
      return new Promise((resolve, reject) => { answer = { resolve, reject, scopes }; });
    },
  });
  api.commands.registerCommand('slow.yes', () => {
    sessions = [{ id: 'late', accessToken: 'late-secret', account: { label: 'Late' }, scopes: [] }];
    answer.resolve(sessions[0]);
  });
  api.commands.registerCommand('slow.no', () => answer.reject(new Error('the code expired')));
};
"#,
    );
    let (host, events) = start(&root);
    // This provider wants scopes even where Podman Desktop passes none, and keeps its sessions.
    let [before] = sign_ins(&host, "acme.slow").try_into().unwrap();
    assert_eq!(before.problem, None);
    assert!(!before.can_sign_out);
    let err = host.sign_out("slow.auth", "late").unwrap_err();
    assert!(err.contains("Slow cannot sign out"), "{err}");

    assert_eq!(host.sign_in("slow.auth", &[]), Ok(false));
    messages(&events);
    host.execute("acme.slow", "slow.no").unwrap();
    assert_eq!(messages(&events), vec!["the code expired"]);

    assert_eq!(host.sign_in("slow.auth", &[]), Ok(false));
    host.execute("acme.slow", "slow.yes").unwrap();
    assert!(messages(&events).is_empty());
    let [after] = sign_ins(&host, "acme.slow").try_into().unwrap();
    assert_eq!(after.accounts, vec![account("late", "Late", &[])]);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn accounts_that_cannot_be_read_do_not_stop_the_extension() {
    let root = tmp("unreadable");
    write_extension(
        &root,
        "odd",
        "odd",
        r#"
const api = require('@podman-desktop/api');
const changes = new api.EventEmitter();
exports.activate = () => {
  api.authentication.registerAuthenticationProvider('down.auth', 'Down', {
    async getSessions() { throw new Error('backend down'); },
    async createSession() { throw new Error('backend down'); },
  });
  // Reports a change whenever it is asked.
  api.authentication.registerAuthenticationProvider('noisy.auth', 'Noisy', {
    onDidChangeSessions: changes.event,
    async getSessions() { changes.fire({}); return []; },
    async createSession() { throw new Error('unused'); },
  });
};
"#,
    );
    let (host, events) = start(&root);
    let list = host.list();
    assert_eq!(list[0].state, ExtState::Active);
    let [down, noisy] = sign_ins(&host, "acme.odd").try_into().unwrap();
    assert_eq!(down.problem.as_deref(), Some("backend down"));
    assert_eq!((noisy.accounts, noisy.problem), (Vec::new(), None));
    assert!(
        !events
            .try_iter()
            .any(|event| matches!(event, HostEvent::Log { .. })),
        "the host settles"
    );
    let _ = fs::remove_dir_all(root);
}
