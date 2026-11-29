//! Dev tool: `cargo run -p skie-podman --example probe` prints what Skie sees from the engine.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::missing_assert_message,
    reason = "dev tool: prints its findings and aborts on failure"
)]
use skie_podman::{Client, machine};

fn main() {
    println!("podman: {:?}", machine::find_podman());
    let machines = machine::list_machines();
    println!("machines: {machines:?}");
    let candidates = machine::socket_candidates(&machines.unwrap_or_default());
    println!("candidates: {candidates:?}");
    for path in candidates {
        let c = Client::new(&path);
        println!("{}: ping={:?}", path.display(), c.ping());
        if c.ping().is_ok() {
            println!("info={:?}", c.info().map(|i| i.version));
            println!("containers={:?}", c.containers().map(|v| v.len()));
            println!("images={:?}", c.images().map(|v| v.len()));
            println!("pods={:?}", c.pods().map(|v| v.len()));
            println!("volumes={:?}", c.volumes().map(|v| v.len()));
            println!("networks={:?}", c.networks().map(|v| v.len()));
            if std::env::args().any(|a| a == "--write") {
                write_checks(&c);
            }
        }
    }
}

/// Exercises the write paths end to end: `cargo run -p skie-podman --example probe -- --write`.
fn write_checks(c: &Client) {
    use skie_podman::RunSpec;
    println!("pull={:?}", c.pull_image("alpine:3.20"));
    let spec = RunSpec {
        image: "alpine:3.20".into(),
        name: "skie-probe".into(),
        command: vec![
            "sh".into(),
            "-c".into(),
            "echo hello-from-probe; sleep 30".into(),
        ],
        remove_on_exit: false,
        ..Default::default()
    };
    match c.run_container(&spec, true) {
        Ok(id) => {
            std::thread::sleep(std::time::Duration::from_secs(1));
            println!("logs={:?}", c.container_logs(&id, 50));
            println!(
                "inspect_len={:?}",
                c.inspect_container(&id).map(|s| s.len())
            );
            println!("remove={:?}", c.remove_container(&id, true));
        }
        Err(e) => println!("run failed: {e}"),
    }
    println!("pull_bad={:?}", c.pull_image("skie-does-not-exist-xyz"));
}
