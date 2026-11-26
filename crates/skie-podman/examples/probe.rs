//! Dev tool: `cargo run -p skie-podman --example probe` prints what Skie sees from the engine.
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
        }
    }
}
