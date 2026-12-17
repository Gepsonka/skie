//! `cargo run -p skie-quadlet --example quadlet_probe -- <machine>` exercises the manager against a
//! running Podman machine: create, list, start, status, logs, generated unit, remove.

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
use skie_quadlet::{Backend, Kind, Quadlets, SystemShell, manager::UnitAction};

fn main() {
    let machine = std::env::args().nth(1);
    let backend = Backend::detect(machine.as_deref()).expect("pass a machine name");
    let q = Quadlets::new(SystemShell::new(backend));
    let name = "skie-probe.container";
    let _ = Kind::Container; // templates are linted in the unit tests
    q.save(
        name,
        "[Container]\nImage=docker.io/library/alpine:latest\nExec=sleep 300\n",
        false,
    )
    .unwrap();
    println!("saved; diagnostics: {:?}", q.diagnostics(name).unwrap());
    for item in q.list().unwrap() {
        println!("{} {} {}", item.name, item.unit_name, item.status);
    }
    println!(
        "--- generated\n{}",
        q.generated_unit("skie-probe.service")
            .unwrap()
            .lines()
            .take(6)
            .collect::<Vec<_>>()
            .join("\n")
    );
    println!("read back {} bytes", q.read(name).unwrap().len());
    println!(
        "create_only again: {:?}",
        q.save(name, "x", true).map_err(|e| e.to_string())
    );
    q.act("skie-probe.service", UnitAction::Start).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(8));
    println!(
        "--- status\n{}",
        q.status("skie-probe.service")
            .unwrap()
            .lines()
            .take(4)
            .collect::<Vec<_>>()
            .join("\n")
    );
    println!("--- logs\n{}", q.logs("skie-probe.service", 5).unwrap());
    q.remove(name, "skie-probe.service").unwrap();
    println!("after remove: {} quadlets", q.list().unwrap().len());
}
