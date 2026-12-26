//! Exercises the opt-in services world: provider calls, consumer completion and registry events.

wit_bindgen::generate!({
    world: "skie:extension-services/extension@0.3.0",
    path: "../../../wit-services",
    generate_all,
});

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use skie::extension::host;
use skie::extension_services::service_host;

static COMPLETIONS: AtomicU64 = AtomicU64::new(0);
static REGISTRY_EVENTS: AtomicU64 = AtomicU64::new(0);

struct Services;

impl Guest for Services {
    fn activate() -> Result<(), String> {
        service_host::register_authentication_provider("acme-auth", "Acme WASM")?;
        service_host::register_registry_provider("quay")?;
        host::register_command("services-wasm.get");
        host::register_command("services-wasm.register");
        Ok(())
    }

    fn deactivate() {
        let _ = service_host::unregister_authentication_provider("acme-auth");
        let _ = service_host::unregister_registry_provider("quay");
    }

    fn execute_command(id: String, _args_json: String) -> Result<(), String> {
        match id.as_str() {
            "services-wasm.get" => {
                service_host::request_session(
                    "acme-auth",
                    &json!({ "createIfNone": true, "scopes": ["read"] }).to_string(),
                )?;
                Ok(())
            }
            "services-wasm.register" => {
                let registered = service_host::register_registry(
                    &json!({
                        "source": "wasm-consumer",
                        "serverUrl": "registry.example.test",
                        "username": "ada",
                        "secret": "consumer-secret",
                    })
                    .to_string(),
                )?;
                host::log(
                    skie::extension::types::Level::Info,
                    &format!("registry accepted: {registered}"),
                );
                Ok(())
            }
            other => Err(format!("unknown command {other}")),
        }
    }

    fn provider_lifecycle(_provider_id: String, _action: String) -> Result<(), String> {
        Ok(())
    }

    fn configuration_changed(_key: String) {}

    fn complete_request(_id: u64, result_json: String, error: Option<String>) {
        if error.is_none() {
            let result: Value = serde_json::from_str(&result_json).unwrap_or(Value::Null);
            if result["accessToken"].as_str().is_some() {
                COMPLETIONS.fetch_add(1, Ordering::Relaxed);
                host::log(
                    skie::extension::types::Level::Info,
                    "session completion received",
                );
            }
        }
    }

    fn authentication_request(
        id: u64,
        _provider_id: String,
        _options_json: String,
        force_new_session: bool,
    ) -> Result<(), String> {
        let session = json!({
            "id": "wasm-session",
            "accessToken": "wasm-secret",
            "account": { "id": "ada", "label": "Ada" },
            "scopes": ["read"],
        });
        let result = if force_new_session {
            session
        } else {
            json!([session])
        };
        service_host::complete_request(id, "acme-auth", &result.to_string(), None)
    }

    fn authentication_changed(_provider_json: String) {}

    fn registry_create(_id: u64, options_json: String) -> Result<String, String> {
        let options: Value = serde_json::from_str(&options_json)
            .map_err(|error| format!("invalid options: {error}"))?;
        Ok(json!({
            "source": "quay",
            "serverUrl": options["serverUrl"],
            "username": options["username"],
            "secret": options["secret"],
            "name": "Quay WASM",
        })
        .to_string())
    }

    fn registry_changed(kind: String, _registry_json: String) {
        if kind == "register" {
            REGISTRY_EVENTS.fetch_add(1, Ordering::Relaxed);
            host::log(
                skie::extension::types::Level::Info,
                "registry event received",
            );
        }
    }
}

export!(Services);
