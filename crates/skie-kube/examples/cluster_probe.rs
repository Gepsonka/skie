//! `cargo run -p skie-kube --example cluster_probe -- <machine>` creates Skie's local cluster in a
//! running Podman machine, talks to it with kubectl through a temporary kubeconfig, loads a local
//! image, then deletes everything it created (including the data volume).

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
use std::{process::Command, time::Duration};

use skie_kube::{
    cluster::{Cluster, Prereq, State, SystemPodman},
    kubeconfig_edit,
};
use skie_quadlet::{Backend, SystemShell};

fn main() {
    let machine = std::env::args().nth(1).expect("machine name");
    let c = Cluster::new(SystemPodman, SystemShell::new(Backend::Machine(machine)));
    println!("prereq: {:?}", c.prereq().unwrap());
    assert_eq!(
        c.prereq().unwrap(),
        Prereq::Ready,
        "run fix_delegation and restart the machine first"
    );
    println!("state before: {:?}", c.state().unwrap());
    assert_eq!(c.state().unwrap(), State::Missing);

    println!("pulling…");
    c.pull_image().unwrap();
    c.create_container().unwrap();
    println!("state after run: {:?}", c.state().unwrap());
    c.wait_ready(Duration::from_secs(240)).unwrap();
    println!("ready: {:?}", c.state().unwrap());

    let add = c.kubeconfig().unwrap();
    let path = std::env::temp_dir().join("skie-probe-kubeconfig");
    let _ = std::fs::remove_file(&path);
    kubeconfig_edit::write_atomic(&path, &kubeconfig_edit::merge("", &add).unwrap()).unwrap();
    let kubectl = |args: &[&str]| {
        let out = Command::new("kubectl")
            .arg(format!("--kubeconfig={}", path.display()))
            .args(["--context=skie", "--request-timeout=20s"])
            .args(args)
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    };
    println!("--- nodes\n{}", kubectl(&["get", "nodes"]));

    // A local image the cluster has never pulled.
    println!(
        "import: {}",
        c.import_image("docker.io/library/alpine:latest").unwrap()
    );
    println!(
        "--- run local image\n{}",
        kubectl(&[
            "run",
            "probe",
            "--image=docker.io/library/alpine:latest",
            "--image-pull-policy=Never",
            "--restart=Never",
            "--",
            "sleep",
            "300"
        ])
    );
    std::thread::sleep(Duration::from_secs(15));
    println!("{}", kubectl(&["get", "pod", "probe"]));

    // Stop and start keeps the data.
    c.stop().unwrap();
    println!("stopped: {:?}", c.state().unwrap());
    c.start().unwrap();
    c.wait_ready(Duration::from_secs(240)).unwrap();
    println!("restarted: {}", kubectl(&["get", "pod", "probe"]));

    c.delete(true).unwrap();
    println!("deleted: {:?}", c.state().unwrap());
    let _ = std::fs::remove_file(&path);
}
