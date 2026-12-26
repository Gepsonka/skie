//! Live checks of pods / volumes / networks against a real Podman. Ignored by default:
//!
//! ```bash
//! cargo test -p skie-podman --test live_resources -- --ignored --nocapture
//! ```
//!
//! Everything created is named `skie-test-*` (and labelled `skie-test=1` where prune is used so
//! it never touches other resources) and is removed again, even when an assertion fails.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]

use std::io::{Read as _, Write as _};

use skie_podman::{
    BuildSpec, Client, Mount, NetworkSpec, PodSpec, PushOptions, RunSpec, SecretUse, Security,
    VolumeSpec,
    machine::{list_machines, socket_candidates},
    models::ContainerState,
};

fn client() -> Client {
    let machines = list_machines().unwrap_or_default();
    socket_candidates(&machines)
        .into_iter()
        .map(Client::new)
        .find(|c| c.ping().is_ok())
        .expect("no reachable Podman socket (is the machine running?)")
}

const IMPORTED: &str = "localhost/skie-test-fs:1";

/// Removes the named test resources on drop.
struct Cleanup(Client);

impl Drop for Cleanup {
    fn drop(&mut self) {
        for pod in ["skie-test-pod", "skie-test-pod2", "skie-test-played"] {
            let _ = self.0.remove_pod(pod, true);
        }
        for c in [
            "skie-test-solo",
            "skie-test-solo-skie-moving",
            "skie-test-renamed",
        ] {
            let _ = self.0.remove_container(c, true);
        }
        for image in [
            IMPORTED,
            "localhost/skie-test-fs:2",
            "localhost/skie-test-commit:1",
        ] {
            let _ = self.0.remove_image(image, true);
        }
        let _ = self.0.remove_volume("skie-test-vol", true);
        let _ = self.0.remove_network("skie-test-net", true);
        let _ = self.0.remove_secret("skie-test-secret");
    }
}

#[test]
#[ignore = "needs a running Podman"]
fn network_lifecycle() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    let _ = c.remove_network("skie-test-net", true);
    let net = c
        .create_network(&NetworkSpec {
            name: "skie-test-net".into(),
            subnet: "10.89.77.0/24".into(),
            gateway: "10.89.77.1".into(),
            dns_enabled: true,
            labels: vec![("skie-test".into(), "1".into())],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(net.name, "skie-test-net");
    assert_eq!(net.subnets[0].subnet, "10.89.77.0/24");
    assert!(net.dns_enabled);
    assert!(
        c.networks()
            .unwrap()
            .iter()
            .any(|n| n.name == "skie-test-net")
    );
    assert!(
        c.inspect_network("skie-test-net")
            .unwrap()
            .contains("10.89.77.1")
    );
    assert!(c.containers_on_network("skie-test-net").unwrap().is_empty());
    let pruned = c.prune_networks_where(Some("skie-test=1")).unwrap();
    assert!(
        pruned
            .iter()
            .any(|p| p.name == "skie-test-net" && p.error.is_none())
    );
    assert!(
        !c.networks()
            .unwrap()
            .iter()
            .any(|n| n.name == "skie-test-net")
    );
}

#[test]
#[ignore = "needs a running Podman"]
fn containers_change_networks_and_run_their_health_check() {
    let c = client();
    let inspect = |id: &str| -> serde_json::Value {
        serde_json::from_str(&c.inspect_container(id).unwrap()).unwrap()
    };
    let networks = |id: &str| -> Vec<String> {
        let found = skie_podman::Connections::from_inspect(&inspect(id));
        assert!(found.can_change(), "{}", found.mode);
        found.networks.into_iter().map(|n| n.network).collect()
    };
    let clean = || {
        let _ = c.remove_container("skie-test-joiner", true);
        let _ = c.remove_network("skie-test-join", true);
    };
    clean();
    let network = NetworkSpec {
        name: "skie-test-join".into(),
        dns_enabled: true,
        ..Default::default()
    };
    c.create_network(&network).unwrap();
    let spec = RunSpec {
        image: "alpine:3.20".into(),
        name: "skie-test-joiner".into(),
        command: vec!["sleep".into(), "600".into()],
        ..Default::default()
    };
    let id = c.run_container(&spec, true).unwrap();
    let before = networks(&id);
    c.connect_network("skie-test-join", &id).unwrap();
    assert!(networks(&id).contains(&"skie-test-join".to_owned()));
    let listed = c.containers().unwrap();
    let listed = listed.iter().find(|c| c.id == id).unwrap();
    assert!(listed.networks.contains(&"skie-test-join".to_owned()));
    assert!(c.connect_network("skie-test-join", &id).is_err(), "twice");
    c.disconnect_network("skie-test-join", &id).unwrap();
    assert_eq!(networks(&id), before);

    assert_eq!(skie_podman::HealthCheck::from_inspect(&inspect(&id)), None);
    assert!(c.check_health(&id).is_err(), "it has no health check");
    let yaml = c.generate_kube(&id, false).unwrap();
    assert!(yaml.contains("alpine:3.20"), "{yaml}");
    clean();
}

#[test]
#[ignore = "needs a running Podman"]
fn volume_lifecycle() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    let _ = c.remove_volume("skie-test-vol", true);
    let vol = c
        .create_volume(&VolumeSpec {
            name: "skie-test-vol".into(),
            driver: "local".into(),
            labels: vec![("skie-test".into(), "1".into())],
        })
        .unwrap();
    assert_eq!(vol.name, "skie-test-vol");
    assert_eq!(vol.labels.get("skie-test").map(String::as_str), Some("1"));
    assert!(
        c.inspect_volume("skie-test-vol")
            .unwrap()
            .contains("skie-test-vol")
    );
    assert!(
        c.containers_using_volume("skie-test-vol")
            .unwrap()
            .is_empty()
    );
    let pruned = c.prune_volumes_where(Some("skie-test=1")).unwrap();
    assert!(pruned.iter().any(|p| p.name == "skie-test-vol"));
    assert!(
        !c.volumes()
            .unwrap()
            .iter()
            .any(|v| v.name == "skie-test-vol")
    );
}

/// Creates a standalone container named `skie-test-solo` on a throwaway volume, adopts it into
/// a new pod, generates Kube YAML, then plays that YAML back.
#[test]
#[ignore = "needs a running Podman (and an nginx:alpine image or network access)"]
fn pod_adopt_kube_roundtrip() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    for p in ["skie-test-pod", "skie-test-played"] {
        let _ = c.remove_pod(p, true);
    }
    let _ = c.remove_container("skie-test-solo", true);
    let _ = c.remove_volume("skie-test-vol", true);

    c.create_volume(&VolumeSpec {
        name: "skie-test-vol".into(),
        ..Default::default()
    })
    .unwrap();
    let solo = c
        .run_container(
            &RunSpec {
                image: "nginx:alpine".into(),
                name: "skie-test-solo".into(),
                env: vec![("SKIE".into(), "yes".into())],
                ..Default::default()
            },
            false,
        )
        .unwrap();
    assert!(!solo.is_empty());

    let pod = c
        .create_pod(&PodSpec {
            name: "skie-test-pod".into(),
            ports: vec![(18081, 80)],
        })
        .unwrap();
    assert!(c.pods().unwrap().iter().any(|p| p.name == "skie-test-pod"));

    let (new_id, was_running) = c.adopt_container("skie-test-solo", &pod).unwrap();
    assert!(!was_running);
    assert_ne!(new_id, solo, "the container is recreated inside the pod");
    let all = c.containers().unwrap();
    let moved = all
        .iter()
        .find(|x| x.id == new_id)
        .expect("adopted container");
    assert_eq!(moved.name(), "skie-test-solo");
    assert_eq!(moved.pod, pod);
    assert!(!all.iter().any(|x| x.id == solo), "the original is gone");
    assert!(
        c.inspect_pod("skie-test-pod")
            .unwrap()
            .contains("skie-test-solo")
    );

    let yaml = c.generate_kube("skie-test-pod", true).unwrap();
    assert!(
        yaml.contains("kind: Pod") && yaml.contains("kind: Service"),
        "{yaml}"
    );
    assert!(
        yaml.contains("SKIE"),
        "env should survive adoption:\n{yaml}"
    );

    // Play it back under another name.
    let renamed = yaml.replace("skie-test-pod", "skie-test-played");
    let report = c.play_kube(&renamed, false).unwrap();
    assert_eq!(report.pods.len(), 1, "{report:?}");
    assert!(
        c.pods()
            .unwrap()
            .iter()
            .any(|p| p.name == "skie-test-played")
    );

    c.restart_pod("skie-test-pod").unwrap();
    c.stop_pod("skie-test-pod").unwrap();
}

#[test]
#[ignore = "needs a running Podman (and an alpine:3.20 image or network access)"]
fn run_options_take_effect() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    let _ = c.remove_container("skie-test-solo", true);
    let id = c
        .run_container(
            &RunSpec {
                image: "alpine:3.20".into(),
                name: "skie-test-solo".into(),
                interactive: true,
                entrypoint: vec!["/bin/sh".into(), "-c".into()],
                command: vec![
                    "hostname; id -un; pwd; grep 10.0.0.5 /etc/hosts; touch /x; touch /tmp/x && echo tmp-ok; exec sh"
                        .into(),
                ],
                workdir: "/srv".into(),
                user: "nobody".into(),
                hostname: "box".into(),
                dns: vec![[1, 1, 1, 1].into()],
                hosts: vec![("db".into(), "10.0.0.5".into())],
                security: Security {
                    read_only_root: true,
                    no_new_privileges: true,
                    cap_drop: vec!["ALL".into()],
                    ..Default::default()
                },
                ..Default::default()
            },
            true,
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    let logs = c.container_logs(&id, 50).unwrap();
    for expected in [
        "box",
        "nobody",
        "/srv",
        "db",
        "Read-only file system",
        "tmp-ok",
    ] {
        assert!(logs.contains(expected), "no {expected} in {logs}");
    }
    // The shell waits for input instead of ending.
    let all = c.containers().unwrap();
    assert!(all.iter().any(|x| x.id == id && x.is_running()));
}

/// Import a filesystem, save it under two names, remove both, load them back, export a container
/// made from it. Needs no network.
#[test]
#[ignore = "needs a running Podman"]
fn image_archive_round_trip() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    let dir = std::env::temp_dir().join(format!("skie-test-archives-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (fs_tar, image_tar, export_tar) = (
        dir.join("fs.tar"),
        dir.join("image.tar"),
        dir.join("export.tar"),
    );
    let mut tar = tar::Builder::new(std::fs::File::create(&fs_tar).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(5);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "hello.txt", &b"hello"[..])
        .unwrap();
    tar.finish().unwrap();
    drop(tar);

    let id = c.import_image_from(&fs_tar, IMPORTED).unwrap();
    println!("imported {id}");
    let history = c.image_history(IMPORTED).unwrap();
    println!("history: {history:?}");
    assert_eq!(history.len(), 1);
    assert!(c.inspect_image(IMPORTED).unwrap().contains(IMPORTED));

    c.tag_image(IMPORTED, "localhost/skie-test-fs", "2")
        .unwrap();
    let names = [IMPORTED.to_owned(), "localhost/skie-test-fs:2".to_owned()];
    let size = c.save_images_to(&names, &image_tar).unwrap();
    assert_eq!(size, std::fs::metadata(&image_tar).unwrap().len());
    for name in &names {
        c.remove_image(name, true).unwrap();
    }
    assert!(c.inspect_image(IMPORTED).is_err());
    let mut loaded = c.load_images_from(&image_tar).unwrap();
    loaded.sort();
    assert_eq!(loaded, names);

    // Created but never started: the image has nothing to run.
    let container = c
        .run_container(
            &RunSpec {
                image: IMPORTED.into(),
                name: "skie-test-solo".into(),
                command: vec!["/none".into()],
                ..Default::default()
            },
            false,
        )
        .unwrap();
    c.export_container_to(&container, &export_tar).unwrap();
    let mut export = tar::Archive::new(std::fs::File::open(&export_tar).unwrap());
    let files: Vec<_> = export
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().into_owned())
        .collect();
    assert!(files.iter().any(|f| f.ends_with("hello.txt")), "{files:?}");

    // Errors that users will meet.
    println!(
        "not an archive: {}",
        c.load_images_from(&fs_tar).unwrap_err()
    );
    println!(
        "no such image: {}",
        c.save_images_to(&["localhost/none:1".into()], &image_tar)
            .unwrap_err()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "needs a running Podman (and an alpine:3.20 image or network access)"]
fn paused_containers_can_be_started_stopped_and_killed() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    let _ = c.remove_container("skie-test-solo", true);
    let id = c
        .run_container(
            &RunSpec {
                image: "alpine:3.20".into(),
                name: "skie-test-solo".into(),
                // Ends as soon as it is asked to, so that stopping takes no time.
                command: vec![
                    "sh".into(),
                    "-c".into(),
                    "trap 'exit 0' TERM; while :; do sleep 0.1; done".into(),
                ],
                ..Default::default()
            },
            true,
        )
        .unwrap();
    let state = || {
        let all = c.containers().unwrap();
        let found = all.iter().find(|x| x.id == id).unwrap();
        found.container_state()
    };
    c.pause_container(&id).unwrap();
    assert_eq!(state(), ContainerState::Paused);
    c.start_container(&id).unwrap();
    assert_eq!(state(), ContainerState::Running);
    c.pause_container(&id).unwrap();
    c.restart_container(&id).unwrap();
    assert_eq!(state(), ContainerState::Running);
    c.pause_container(&id).unwrap();
    c.stop_container(&id).unwrap();
    assert_eq!(state(), ContainerState::Exited);
    c.start_container(&id).unwrap();
    c.pause_container(&id).unwrap();
    c.kill_container(&id).unwrap();
    assert_eq!(state(), ContainerState::Exited);
}

#[test]
#[ignore = "needs a running Podman (and an alpine:3.20 image or network access)"]
fn containers_can_read_secrets() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    let _ = c.remove_container("skie-test-solo", true);
    let name = "skie-test-secret";
    let _ = c.remove_secret(name);
    c.create_secret(name, b"first", false).unwrap();
    assert!(c.create_secret(name, b"second", false).is_err(), "taken");
    c.create_secret(name, b"second", true).unwrap();
    assert!(c.secrets().unwrap().iter().any(|s| s.name == name));

    let used = |env: Option<&str>| SecretUse {
        name: name.into(),
        env: env.map(str::to_owned),
    };
    let id = c
        .run_container(
            &RunSpec {
                image: "alpine:3.20".into(),
                name: "skie-test-solo".into(),
                // Not root, which could read the file whatever its permissions.
                user: "1000".into(),
                command: vec![
                    "sh".into(),
                    "-c".into(),
                    "echo file=$(cat /run/secrets/skie-test-secret) env=$TOKEN".into(),
                ],
                secrets: vec![used(None), used(Some("TOKEN"))],
                ..Default::default()
            },
            true,
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    let logs = c.container_logs(&id, 10).unwrap();
    assert!(logs.contains("file=second env=second"), "{logs}");
    let inspect = c.inspect_container(&id).unwrap();
    assert!(
        !inspect.contains("second"),
        "the value is not in the settings"
    );

    c.remove_secret(name).unwrap();
    assert!(!c.secrets().unwrap().iter().any(|s| s.name == name));
}

/// Pushes the list to a registry of its own and asks that registry for each platform's image.
fn push_reaches_every_platform(c: &Client, name: &str) {
    let _cleanup = Cleanup(c.clone());
    let _ = c.remove_container("skie-test-solo", true);
    c.run_container(
        &RunSpec {
            image: "registry:2".into(),
            name: "skie-test-solo".into(),
            ports: vec![(15999, 5000)],
            // Named, so that no anonymous volume stays behind.
            mounts: vec![Mount::Volume {
                name: "skie-test-vol".into(),
                container: "/var/lib/registry".into(),
                read_only: false,
            }],
            ..Default::default()
        },
        true,
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(2));
    let options = PushOptions {
        destination: "localhost:15999/team/multi:1".into(),
        skip_tls_verify: true,
        credentials: None,
    };
    c.push_image(name, &options, |_| {}).unwrap();
    let status = |reference: &str| {
        let mut conn = std::net::TcpStream::connect("127.0.0.1:15999").unwrap();
        let accept =
            "application/vnd.oci.image.index.v1+json, application/vnd.oci.image.manifest.v1+json";
        write!(
            conn,
            "GET /v2/team/multi/manifests/{reference} HTTP/1.1\r\nHost: localhost\r\nAccept: {accept}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        conn.read_to_string(&mut answer).unwrap();
        answer
    };
    let list = status("1");
    assert!(list.starts_with("HTTP/1.1 200"), "{list}");
    let digests: Vec<&str> = list
        .split("\"digest\":\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .collect();
    assert_eq!(digests.len(), 2, "{list}");
    for digest in digests {
        assert!(status(digest).starts_with("HTTP/1.1 200"), "{digest}");
    }
}

/// Builds for two platforms, twice, without emulation, and pushes the result.
#[test]
#[ignore = "needs a running Podman (and a registry:2 image or network access)"]
fn multi_platform_images_are_built_rebuilt_and_removed() {
    let c = client();
    let name = "localhost/skie-test-multi:1";
    let _ = c.remove_image(name, true);
    let untagged = || -> std::collections::HashSet<String> {
        let images = c.images().unwrap().into_iter();
        images
            .filter(|i| i.repo_tags.is_empty())
            .map(|i| i.id)
            .collect()
    };
    let before = untagged();
    let dir = std::env::temp_dir().join(format!("skie-test-multi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Containerfile"), "FROM scratch\nCOPY file /\n").unwrap();
    let spec = BuildSpec {
        context: dir.clone(),
        tags: vec![name.into()],
        platform: Some("linux/amd64,linux/arm64".into()),
        ..Default::default()
    };
    let mut lists = Vec::new();
    for content in ["one", "two"] {
        std::fs::write(dir.join("file"), content).unwrap();
        c.build_image(&spec, |_| {}).unwrap();
        assert!(c.is_multi_platform(name));
        let mut platforms: Vec<_> = c
            .platforms(name)
            .unwrap()
            .into_iter()
            .map(|p| p.platform)
            .collect();
        platforms.sort();
        assert_eq!(platforms, ["linux/amd64", "linux/arm64"]);
        let images = c.images().unwrap();
        let list = images
            .iter()
            .find(|i| i.repo_tags.iter().any(|t| t == name))
            .unwrap();
        assert!(list.is_manifest_list);
        assert_eq!(list.repo_tags, [name], "the temporary name is gone");
        lists.push(list.id.clone());
    }
    push_reaches_every_platform(&c, name);
    assert_ne!(lists[0], lists[1]);
    c.remove_image(&lists[1], false).unwrap();
    assert!(!c.is_multi_platform(name));

    // Deleting a list leaves the images in it alone, also one that has a name of its own.
    let part = "localhost/skie-test-part:1";
    let spec = BuildSpec {
        context: dir.clone(),
        tags: vec![part.into()],
        ..Default::default()
    };
    c.build_image(&spec, |_| {}).unwrap();
    let status = std::process::Command::new("podman")
        .args(["manifest", "create", name])
        .arg(format!("containers-storage:{part}"))
        .status()
        .unwrap();
    assert!(status.success());
    let images = c.images().unwrap();
    let list = images.iter().find(|i| i.repo_tags == [name]).unwrap();
    c.remove_image(&list.id, false).unwrap();
    assert!(!c.is_multi_platform(name));
    assert!(c.images().unwrap().iter().any(|i| i.repo_tags == [part]));
    c.remove_image(part, true).unwrap();

    // What is left is what this test made: the images in the lists, and the first list.
    for id in untagged().difference(&before) {
        c.remove_image(id, true).unwrap();
    }
    assert_eq!(untagged(), before);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
#[ignore = "needs a running Podman (and an alpine:3.20 image or network access)"]
fn containers_are_renamed_listed_measured_and_committed() {
    let c = client();
    let _cleanup = Cleanup(c.clone());
    for name in ["skie-test-solo", "skie-test-renamed"] {
        let _ = c.remove_container(name, true);
    }
    let run = |name: &str, image: &str, command: &str| {
        let spec = RunSpec {
            image: image.into(),
            name: name.into(),
            command: ["sh", "-c", command].map(str::to_owned).to_vec(),
            ..Default::default()
        };
        c.run_container(&spec, true).unwrap()
    };
    let id = run(
        "skie-test-solo",
        "alpine:3.20",
        "dd if=/dev/zero of=/big bs=1M count=3; echo hi > /file; sleep 600",
    );
    std::thread::sleep(std::time::Duration::from_secs(1));

    c.rename_container(&id, "skie-test-renamed").unwrap();
    let containers = c.containers().unwrap();
    let renamed = containers.iter().find(|c| c.id == id).unwrap();
    assert_eq!(renamed.name(), "skie-test-renamed");
    assert!(c.rename_container(&id, "not allowed").is_err());

    let list = c.processes(&id).unwrap();
    assert_eq!(
        list.titles,
        ["USER", "PID", "PPID", "%CPU", "ELAPSED", "TIME", "COMMAND"]
    );
    let command = |p: &Vec<String>| p.last().is_some_and(|c| c.contains("sleep 600"));
    assert!(list.processes.iter().any(command), "{list:?}");

    let info = c.info().unwrap();
    assert!(info.store.used > 0 && info.store.used < info.store.allocated);
    match c.disk_usage() {
        Ok(usage) => {
            assert!(usage.containers >= 3 << 20, "{usage:?}");
            assert!(usage.images > 0 && usage.unused_images <= usage.images);
            assert!(usage.unused_volumes <= usage.volumes);
            assert_eq!(usage.volume_sizes.values().sum::<u64>(), usage.volumes);
            for volume in c.volumes().unwrap() {
                assert!(usage.volume_sizes.contains_key(&volume.name), "{usage:?}");
            }
        }
        // This machine may have a pod from before its last boot.
        Err(e) => assert!(e.to_string().contains("Creating any pod"), "{e}"),
    }

    let image = "localhost/skie-test-commit:1";
    c.commit_container(&id, image).unwrap();
    c.stop_container(&id).unwrap();
    assert!(c.processes(&id).is_err(), "not running");
    let id = run("skie-test-solo", image, "cat /file");
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(c.container_logs(&id, 10).unwrap().contains("hi"));
}
