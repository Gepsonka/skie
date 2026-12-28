//! End-to-end credential services through a real WASM component.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, mpsc::Receiver},
};

use serde_json::json;
use skie_extensions::{ExtState, ExtensionHost, HostEvent};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../skie-wasm/tests/fixtures/services-wasm")
}

fn start() -> (ExtensionHost, Receiver<HostEvent>, PathBuf) {
    let root = std::env::temp_dir().join(format!("skie-wasm-services-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let extension = root.join("services-wasm");
    fs::create_dir_all(&extension).unwrap();
    for file in ["package.json", "services.wasm"] {
        fs::copy(fixture().join(file), extension.join(file)).unwrap();
    }
    let (host, events) = ExtensionHost::start(root.clone(), Arc::new(|| None));
    (host, events, root)
}

fn logs(events: &Receiver<HostEvent>) -> Vec<String> {
    events
        .try_iter()
        .filter_map(|event| match event {
            HostEvent::Log { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

#[test]
fn wasm_components_provide_and_consume_credential_services() {
    let (host, events, root) = start();
    assert!(logs(&events).is_empty());
    let info = host.list();
    assert!(
        info.iter()
            .all(|extension| matches!(extension.state, ExtState::Active)),
        "{info:#?}"
    );

    // Who is signed in is known, but a component has no way to end a session.
    let [component] = info.as_slice() else {
        panic!("{info:#?}");
    };
    let [acme] = component.sign_ins.as_slice() else {
        panic!("{:?}", component.sign_ins);
    };
    assert_eq!(
        (acme.label.as_str(), acme.can_sign_out),
        ("Acme WASM", false)
    );
    assert_eq!(acme.accounts.first().unwrap().label, "Ada");
    assert_eq!(host.sign_in("acme-auth", &["read".to_owned()]), Ok(true));
    host.sign_out("acme-auth", "wasm-session").unwrap_err();

    let registry = host
        .create_registry(
            "quay",
            json!({
                "serverUrl": "quay.io",
                "username": "ada",
                "secret": "native-wasm-secret",
            }),
        )
        .unwrap();
    assert_eq!(registry["source"], "quay");
    assert_eq!(registry["name"], "Quay WASM");
    assert_eq!(logs(&events), vec!["registry event received"]);

    host.execute("acme.services-wasm", "services-wasm.get")
        .unwrap();
    assert_eq!(logs(&events), vec!["session completion received"]);

    host.execute("acme.services-wasm", "services-wasm.register")
        .unwrap();
    let messages = logs(&events);
    assert!(
        messages.contains(&"registry accepted: true".to_owned()),
        "{messages:?}"
    );
    assert!(
        messages.contains(&"registry event received".to_owned()),
        "{messages:?}"
    );

    assert!(!format!("{:?}", host.list()).contains("native-wasm-secret"));
    assert!(!format!("{:?}", host.list()).contains("consumer-secret"));
    host.set_enabled("acme.services-wasm", false).unwrap();
    assert!(
        host.create_registry(
            "quay",
            json!({
                "serverUrl": "quay.io",
                "username": "ada",
                "secret": "disabled-secret",
            })
        )
        .is_err()
    );
    let _ = fs::remove_dir_all(root);
}
