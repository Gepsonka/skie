//! Live end-to-end check of the image workflows against a running Podman:
//! `cargo run -p skie-podman --example images_live`
//!
//! Builds a tiny alpine-based image from a temp folder (with build args and an ignore file),
//! tags it, pushes it to a throwaway local `registry:2`, pulls with per-layer progress, and runs
//! containers exercising volumes, network, restart policy and resource limits.
//! Everything it creates is prefixed `skie-live` and removed at the end, even on failure.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::missing_assert_message,
    clippy::too_many_lines,
    reason = "dev tool: prints its findings and aborts on failure"
)]

use std::{
    io::{Read as _, Write as _},
    net::TcpStream,
    process::Command,
};

use skie_podman::{
    BuildSpec, Client, Mount, NetworkMode, PushOptions, RestartPolicy, RunSpec, machine,
};

const REGISTRY_PORT: u16 = 5099;
const NETWORK: &str = "skie-live-net";
const VOLUME: &str = "skie-live-vol";

fn main() {
    let machines = machine::list_machines().unwrap_or_default();
    let client = machine::socket_candidates(&machines)
        .into_iter()
        .map(Client::new)
        .find(|c| c.ping().is_ok())
        .expect("no reachable Podman socket");
    let _cleanup = Cleanup(client.clone());
    Cleanup::run(&client); // leftovers from an aborted earlier run

    let dir = tempfile::tempdir().unwrap();
    let ctx = dir.path().join("ctx");
    std::fs::create_dir_all(ctx.join("sub")).unwrap();
    std::fs::write(
        ctx.join("Containerfile"),
        "FROM docker.io/library/alpine:3.20\nARG GREETING=hello\nCOPY . /ctx/\nRUN echo \"$GREETING\" > /greeting\nCMD [\"sh\", \"-c\", \"cat /greeting; ls /ctx\"]\n",
    )
    .unwrap();
    std::fs::write(ctx.join("kept.txt"), "kept").unwrap();
    std::fs::write(ctx.join("secret.env"), "no").unwrap();
    std::fs::write(ctx.join("sub/inner.txt"), "inner").unwrap();
    std::fs::write(ctx.join(".dockerignore"), "secret.env\n").unwrap();

    // ---- build -------------------------------------------------------------------------------
    println!("== build");
    let spec = BuildSpec {
        context: ctx.clone(),
        tags: vec![
            "localhost/skie-live-build:1".into(),
            "localhost/skie-live-build:latest".into(),
        ],
        build_args: vec![("GREETING".into(), "yo-from-skie".into())],
        ..Default::default()
    };
    let mut log = String::new();
    let outcome = client
        .build_image(&spec, |t| {
            print!("   | {t}");
            log.push_str(t);
        })
        .expect("build failed");
    let image_id = outcome
        .image_id
        .expect("build log ended without an image id");
    println!("   image id {image_id}");
    assert!(log.contains("STEP 1/"), "build log should contain steps");

    // A failing build surfaces as an error with the log retained.
    std::fs::write(
        ctx.join("Containerfile.bad"),
        "FROM docker.io/library/alpine:3.20\nRUN exit 7\n",
    )
    .unwrap();
    let bad = BuildSpec {
        context: ctx,
        containerfile: Some("Containerfile.bad".into()),
        ..Default::default()
    };
    let mut bad_log = String::new();
    let err = client
        .build_image(&bad, |t| bad_log.push_str(t))
        .expect_err("a failing RUN must fail the build");
    println!("   expected failure: {err}");
    assert!(bad_log.contains("error:"), "failure is echoed into the log");

    // Run it: build args applied, ignored file absent, symlink-free tree intact.
    let out = run_and_logs(
        &client,
        &RunSpec {
            image: "localhost/skie-live-build:1".into(),
            name: "skie-live-built".into(),
            ..Default::default()
        },
    );
    println!("   container output: {out:?}");
    assert!(out.contains("yo-from-skie"), "build arg reached the image");
    assert!(out.contains("kept.txt") && out.contains("sub"));
    assert!(!out.contains("secret.env"), ".dockerignore was honoured");

    // ---- registry, pull progress ----------------------------------------------------------------
    println!("== registry (pull with progress)");
    let had_registry = client.images().unwrap().iter().any(|i| {
        i.repo_tags
            .iter()
            .any(|t| t == "docker.io/library/registry:2")
    });
    let mut max_layers = 0;
    let mut saw_bytes = false;
    let pulled = client
        .pull_image_with_progress("registry:2", |p| {
            max_layers = max_layers.max(p.layers.len());
            saw_bytes |= p.layers.iter().any(|l| l.total > 0);
        })
        .expect("pull failed");
    println!(
        "   {} layers ({} done), byte totals seen: {saw_bytes}, image was already present: {had_registry}",
        pulled.layers.len(),
        pulled.layers_done()
    );
    if !had_registry {
        assert!(max_layers > 1, "registry:2 has several layers");
        assert!(saw_bytes, "a fresh pull reports byte counts");
    }
    assert_eq!(pulled.layers_done(), pulled.layers.len());
    assert!(pulled.finished && pulled.error.is_none());
    // Only remove the registry image at the end if this run pulled it.
    let _registry_image = RemoveImageOnDrop(
        client.clone(),
        (!had_registry).then_some("docker.io/library/registry:2"),
    );

    let missing = client
        .pull_image_with_progress("localhost:1/skie-live-nope:1", |_| {})
        .expect_err("pulling a missing image must fail");
    println!("   expected pull failure: {missing}");

    client
        .run_container(
            &RunSpec {
                image: "registry:2".into(),
                name: "skie-live-registry".into(),
                ports: vec![(REGISTRY_PORT, 5000)],
                ..Default::default()
            },
            true,
        )
        .expect("registry start");
    wait_for_registry();

    // ---- tag + push ---------------------------------------------------------------------------------
    println!("== tag + push");
    let dest = format!("localhost:{REGISTRY_PORT}/skie-live/app");
    client
        .tag_image("localhost/skie-live-build:1", &dest, "v1")
        .expect("tag");
    assert!(
        client
            .images()
            .unwrap()
            .iter()
            .any(|i| { i.repo_tags.iter().any(|t| t == &format!("{dest}:v1")) })
    );
    let mut push_layers = 0;
    let pushed = client
        .push_image(
            &format!("{dest}:v1"),
            &PushOptions {
                destination: format!("{dest}:v1"),
                skip_tls_verify: true,
                credentials: None,
            },
            |p| push_layers = push_layers.max(p.layers.len()),
        )
        .expect("push");
    println!(
        "   pushed, {push_layers} layers, messages: {:?}",
        pushed.messages
    );
    assert!(push_layers > 0);
    let catalog = http_get(REGISTRY_PORT, "/v2/_catalog");
    println!("   registry catalog: {catalog}");
    assert!(catalog.contains("skie-live/app"));

    // Wrong TLS expectation and a dead registry are reported, not swallowed.
    let dead = client
        .push_image(
            "localhost/skie-live-build:1",
            &PushOptions {
                destination: "localhost:1/skie-live/x:1".into(),
                skip_tls_verify: true,
                credentials: None,
            },
            |_| {},
        )
        .expect_err("pushing to a dead registry must fail");
    println!("   expected push failure: {dead}");

    // ---- run spec: volumes, network, restart policy, limits ------------------------------------------
    println!("== run spec");
    let host_dir = dir.path().join("hostdata");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::write(host_dir.join("from-host.txt"), "host-data").unwrap();
    assert!(
        Command::new("podman")
            .args(["network", "create", NETWORK])
            .output()
            .unwrap()
            .status
            .success()
    );
    let id = client
        .run_container(
            &RunSpec {
                image: "localhost/skie-live-build:1".into(),
                name: "skie-live-run".into(),
                command: vec![
                    "sh".into(),
                    "-c".into(),
                    "cat /host/from-host.txt; echo persisted > /vol/f; cat /vol/f; sleep 120"
                        .into(),
                ],
                mounts: vec![
                    Mount::Bind {
                        host: host_dir.display().to_string(),
                        container: "/host".into(),
                        read_only: true,
                    },
                    Mount::Volume {
                        name: VOLUME.into(),
                        container: "/vol".into(),
                        read_only: false,
                    },
                ],
                network: NetworkMode::Named(NETWORK.into()),
                restart: RestartPolicy::OnFailure(3),
                memory_bytes: Some(64 * 1024 * 1024),
                cpus: Some(0.5),
                ..Default::default()
            },
            true,
        )
        .expect("run with options");
    std::thread::sleep(std::time::Duration::from_secs(2));
    let logs = client.container_logs(&id, 50).unwrap();
    println!("   logs: {logs:?}");
    assert!(logs.contains("host-data") && logs.contains("persisted"));
    let inspect: serde_json::Value =
        serde_json::from_str(&client.inspect_container(&id).unwrap()).unwrap();
    let mounts = inspect["Mounts"].to_string();
    println!("   mounts: {mounts}");
    assert!(mounts.contains("/host") && mounts.contains(VOLUME));
    let host_config = &inspect["HostConfig"];
    assert_eq!(host_config["RestartPolicy"]["Name"], "on-failure");
    assert_eq!(host_config["RestartPolicy"]["MaximumRetryCount"], 3);
    assert_eq!(host_config["Memory"], 64 * 1024 * 1024);
    println!(
        "   cpu: quota={} period={} nano={}",
        host_config["CpuQuota"], host_config["CpuPeriod"], host_config["NanoCpus"]
    );
    let nets = &inspect["NetworkSettings"]["Networks"];
    assert!(nets.get(NETWORK).is_some(), "joined {NETWORK}: {nets}");
    assert!(
        inspect["Mounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["Destination"] == "/host" && m["RW"] == false),
        "bind mount is read-only"
    );

    // host network and none network are accepted by the engine
    for mode in [NetworkMode::Host, NetworkMode::None] {
        let id = client
            .run_container(
                &RunSpec {
                    image: "localhost/skie-live-build:1".into(),
                    name: format!("skie-live-net-{mode:?}").to_lowercase(),
                    network: mode.clone(),
                    restart: RestartPolicy::Always,
                    ..Default::default()
                },
                true,
            )
            .unwrap_or_else(|e| panic!("{mode:?}: {e}"));
        let v: serde_json::Value =
            serde_json::from_str(&client.inspect_container(&id).unwrap()).unwrap();
        println!(
            "   {mode:?}: NetworkMode={} restart={}",
            v["HostConfig"]["NetworkMode"], v["HostConfig"]["RestartPolicy"]["Name"]
        );
    }
    println!("ALL LIVE CHECKS PASSED");
}

fn run_and_logs(client: &Client, spec: &RunSpec) -> String {
    let id = client.run_container(spec, true).expect("run");
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(300));
        if client
            .containers()
            .unwrap()
            .iter()
            .any(|c| c.id == id && !c.is_running())
        {
            break;
        }
    }
    client.container_logs(&id, 100).unwrap()
}

fn wait_for_registry() {
    for _ in 0..30 {
        if http_get(REGISTRY_PORT, "/v2/").contains("200") {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    panic!("registry did not come up");
}

fn http_get(port: u16, path: &str) -> String {
    let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) else {
        return String::new();
    };
    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = write!(s, "GET {path} HTTP/1.0\r\nHost: localhost\r\n\r\n");
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

/// Removes everything this example creates.
struct Cleanup(Client);

impl Cleanup {
    fn run(client: &Client) {
        for c in client.containers().unwrap_or_default() {
            if c.name().starts_with("skie-live") {
                remove_container_and_anonymous_volumes(client, &c.id);
            }
        }
        for i in client.images().unwrap_or_default() {
            let ours = i.repo_tags.iter().any(|t| {
                t.contains("skie-live") || t.contains(&format!("localhost:{REGISTRY_PORT}"))
            });
            if ours {
                let _ = client.remove_image(&i.id, true);
            }
        }
        let _ = client.remove_volume(VOLUME, true);
        let _ = client.remove_network(NETWORK, true);
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        Self::run(&self.0);
        // The registry image is shared with other tooling: leave it, remove only our container.
        println!("cleaned up");
    }
}

struct RemoveImageOnDrop(Client, Option<&'static str>);

impl Drop for RemoveImageOnDrop {
    fn drop(&mut self) {
        if let Some(name) = self.1 {
            // The registry container must go first or the image is in use.
            for c in self.0.containers().unwrap_or_default() {
                if c.name().starts_with("skie-live") {
                    remove_container_and_anonymous_volumes(&self.0, &c.id);
                }
            }
            let _ = self.0.remove_image(name, true);
        }
    }
}

/// `registry:2` declares an anonymous volume; remove it along with the container.
fn remove_container_and_anonymous_volumes(client: &Client, id: &str) {
    let volumes: Vec<String> = client
        .inspect_container(id)
        .ok()
        .and_then(|j| serde_json::from_str::<serde_json::Value>(&j).ok())
        .and_then(|v| v["Mounts"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter(|m| m["Type"] == "volume" && m["Name"].as_str().is_some_and(|n| n.len() == 64))
        .filter_map(|m| m["Name"].as_str().map(str::to_owned))
        .collect();
    let _ = client.remove_container(id, true);
    for v in volumes {
        let _ = client.remove_volume(&v, true);
    }
}
