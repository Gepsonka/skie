//! Smallest useful Skie WASM extension: registers two commands, a status bar item and a provider.

wit_bindgen::generate!({
    world: "extension",
    path: "../../../wit",
});

use skie::extension::{
    engine, host,
    types::{Level, StatusItem},
};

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
        host::register_provider("hello-wasm", "Hello WASM", "ready");
        host::register_lifecycle("hello-wasm");
        Ok(())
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
