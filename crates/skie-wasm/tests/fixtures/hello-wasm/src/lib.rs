//! Smallest useful Skie WASM extension: registers commands, a status bar item, tray items and a
//! provider, and follows configuration changes.

wit_bindgen::generate!({
    world: "extension",
    path: "../../../wit",
});

use std::sync::atomic::{AtomicBool, Ordering};

use skie::extension::{
    engine, host,
    types::{Level, StatusItem, TrayItem},
};

static LOUD: AtomicBool = AtomicBool::new(false);

fn show_loud_item() {
    host::set_tray_item(&TrayItem {
        id: "hello-wasm.loud".into(),
        label: "Loud greetings".into(),
        enabled: true,
        checked: Some(LOUD.load(Ordering::Relaxed)),
        command: "hello-wasm.loud".into(),
        visible: true,
    });
}

struct Hello;

impl Guest for Hello {
    fn activate() -> Result<(), String> {
        host::register_command("hello-wasm.say");
        host::register_command("hello-wasm.count");
        host::log(Level::Info, "hello-wasm activated");
        host::set_status_item(&StatusItem {
            id: "main".into(),
            text: "Hello from WASM".into(),
            tooltip: "Provided by the hello-wasm extension".into(),
            command: "hello-wasm.say".into(),
            visible: true,
        });
        host::register_command("hello-wasm.loud");
        host::suggest_registry("Hello Registry", "registry.hello.example:5000");
        host::set_tray_item(&TrayItem {
            id: "hello-wasm.say".into(),
            label: "Say hello (WASM)".into(),
            enabled: true,
            checked: None,
            // Empty: the host runs the command named like the id.
            command: String::new(),
            visible: true,
        });
        show_loud_item();
        host::register_provider("hello-wasm", "Hello WASM", "ready");
        host::register_lifecycle("hello-wasm");
        Ok(())
    }

    fn configuration_changed(key: String) {
        if key == "hello-wasm.greeting" {
            let greeting = host::get_configuration(&key)
                .map(|v| v.trim_matches('"').to_owned())
                .unwrap_or_default();
            host::set_status_item(&StatusItem {
                id: "main".into(),
                text: greeting,
                tooltip: "Provided by the hello-wasm extension".into(),
                command: "hello-wasm.say".into(),
                visible: true,
            });
        }
    }

    fn deactivate() {
        host::dispose_provider("hello-wasm");
    }

    fn execute_command(id: String, _args_json: String) -> Result<(), String> {
        match id.as_str() {
            "hello-wasm.say" => {
                let greeting = host::get_configuration("hello-wasm.greeting")
                    .map(|v| v.trim_matches('"').to_owned())
                    .unwrap_or_else(|| "Hello from WASM!".into());
                host::show_message(Level::Info, &greeting);
                Ok(())
            }
            "hello-wasm.count" => {
                let containers = engine::list_containers()?;
                // The engine returns a JSON array; count its top-level objects cheaply.
                let count = containers.matches("\"Id\"").count();
                host::show_message(Level::Info, &format!("{count} containers"));
                Ok(())
            }
            "hello-wasm.loud" => {
                LOUD.fetch_xor(true, Ordering::Relaxed);
                show_loud_item();
                Ok(())
            }
            "hello-wasm.spin" => loop {},
            other => Err(format!("unknown command {other}")),
        }
    }

    fn provider_lifecycle(provider_id: String, action: String) -> Result<(), String> {
        let status = if action == "start" { "started" } else { "stopped" };
        host::update_provider_status(&provider_id, status);
        Ok(())
    }
}

export!(Hello);
