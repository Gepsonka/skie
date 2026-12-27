//! Tests against a real Podman. They create throwaway resources prefixed `skie-live-` and clean
//! up after themselves. Run with: `cargo test -p skie-podman --test live -- --ignored --test-threads=1`

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "integration tests: a failed assertion or unwrap is the failure report"
)]

use std::{
    fs,
    path::PathBuf,
    process::Command,
    thread::sleep,
    time::{Duration, Instant},
};

use skie_podman::{
    Client, RunSpec,
    compose::{self, ComposeAction, ProjectStatus},
    machine,
    registry::{Credentials, KeyringStore, RegistryAuth, SearchRegistry},
    stats::StatsTracker,
};

const IMAGE: &str = "docker.io/library/alpine:latest";

fn client() -> Client {
    let machines = machine::list_machines().unwrap_or_default();
    machine::socket_candidates(&machines)
        .into_iter()
        .map(Client::new)
        .find(|c| c.ping().is_ok())
        .expect("a reachable Podman socket (is the machine running?)")
}

fn podman(args: &[&str]) -> String {
    let out = Command::new(machine::find_podman().expect("podman"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "podman {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn unique(tag: &str) -> String {
    format!("skie-live-{tag}-{}", std::process::id())
}

#[test]
#[ignore = "needs a running Podman"]
fn stats_report_cpu_and_memory_for_a_busy_container() {
    let c = client();
    let name = unique("stats");
    // Burn CPU so the delta is clearly non-zero.
    let spec = RunSpec {
        image: IMAGE.into(),
        name,
        command: vec!["sh".into(), "-c".into(), "while :; do :; done".into()],
        remove_on_exit: true,
        ..Default::default()
    };
    let id = c.run_container(&spec, true).unwrap();
    let result = std::panic::catch_unwind(|| {
        let mut tracker = StatsTracker::default();
        for _ in 0..3 {
            tracker.update(&c.container_stats(&[&id]).unwrap());
            sleep(Duration::from_millis(1500));
        }
        let history = tracker.get(&id).expect("history for the container");
        let p = history.latest().expect("two samples give a point");
        println!(
            "cpu {:.1}% mem {} / {}",
            p.cpu_percent, p.mem_usage, p.mem_limit
        );
        assert!(p.cpu_percent > 20.0 && p.cpu_percent < 400.0, "{p:?}");
        assert!(p.mem_usage > 0 && p.mem_limit >= p.mem_usage);
        assert!(tracker.totals().cpu_percent >= p.cpu_percent);
    });
    let _ = c.remove_container(&id, true);
    result.unwrap();
}

#[test]
#[ignore = "needs a running Podman and a compose provider"]
fn compose_project_lifecycle() {
    let c = client();
    let cli = compose::detect_cli().expect("docker-compose or podman-compose installed");
    let project = unique("compose");
    let dir: PathBuf = std::env::temp_dir().join(&project);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("compose.yaml"),
        format!(
            "services:\n  web:\n    image: {IMAGE}\n    command: sleep 300\n  worker:\n    image: {IMAGE}\n    command: sleep 300\n"
        ),
    )
    .unwrap();

    let find = |c: &Client| {
        let containers = c.containers().unwrap();
        compose::group_projects(&containers)
            .into_iter()
            .find(|p| p.name == project)
    };
    let seed = compose::ComposeProject {
        name: project.clone(),
        working_dir: Some(dir.display().to_string()),
        config_files: vec![dir.join("compose.yaml").display().to_string()],
        containers: vec![],
    };

    let result = std::panic::catch_unwind(|| {
        compose::run_compose(&cli, c.socket(), &seed, ComposeAction::Up).unwrap();
        let p = find(&c).expect("project detected from labels");
        assert_eq!(p.services(), ["web", "worker"]);
        assert_eq!(p.status(), ProjectStatus::Running);
        assert!(p.working_dir.is_some() && !p.config_files.is_empty());

        c.stop_project(&p).unwrap();
        assert_eq!(find(&c).unwrap().status(), ProjectStatus::Stopped);
        c.start_project(&find(&c).unwrap()).unwrap();
        assert_eq!(find(&c).unwrap().status(), ProjectStatus::Running);

        // `down` using only what the labels say.
        compose::run_compose(&cli, c.socket(), &find(&c).unwrap(), ComposeAction::Down).unwrap();
        assert!(find(&c).is_none(), "down removes the containers");

        // Bring it back, then remove via the API.
        compose::run_compose(&cli, c.socket(), &seed, ComposeAction::Up).unwrap();
        c.remove_project(&find(&c).unwrap()).unwrap();
        assert!(find(&c).is_none());
    });
    // Best-effort cleanup of anything left behind (containers, then the project network).
    let _ = compose::run_compose(&cli, c.socket(), &seed, ComposeAction::Down);
    if let Some(p) = find(&c) {
        let _ = c.remove_project(&p);
    }
    let _ = Command::new(machine::find_podman().unwrap())
        .args(["network", "rm", "-f", &format!("{project}_default")])
        .output();
    let _ = fs::remove_dir_all(&dir);
    result.unwrap();
}

#[test]
#[ignore = "needs network access"]
fn search_docker_hub_and_quay() {
    let c = client();
    let hub = c
        .search_images(SearchRegistry::DockerHub, "alpine", 5, None)
        .unwrap();
    assert!(
        hub.iter().any(|r| r.name == "docker.io/library/alpine"),
        "{hub:?}"
    );
    let quay = c
        .search_images(SearchRegistry::Quay, "podman/hello", 5, None)
        .unwrap();
    assert!(
        quay.iter().any(|r| r.name == "quay.io/podman/hello"),
        "{quay:?}"
    );
}

/// A throwaway htpasswd-protected registry; push and pull succeed only with the right credentials.
#[test]
#[ignore = "needs a running Podman and the registry:2 image"]
fn authenticated_push_and_pull() {
    let c = client();
    let name = unique("registry");
    let port = 15_000 + std::process::id() % 2_000;
    let (user, pass) = ("skie", "t3st-p@ss");
    let htpasswd = String::from_utf8(
        Command::new("htpasswd")
            .args(["-nbB", user, pass])
            .output()
            .expect("htpasswd")
            .stdout,
    )
    .unwrap();
    podman(&[
        "run",
        "-d",
        "--name",
        &name,
        "-p",
        &format!("{port}:5000"),
        "-e",
        &format!("HT={}", htpasswd.trim()),
        "-e",
        "REGISTRY_AUTH=htpasswd",
        "-e",
        "REGISTRY_AUTH_HTPASSWD_REALM=skie",
        "-e",
        "REGISTRY_AUTH_HTPASSWD_PATH=/htpasswd",
        "--entrypoint",
        "sh",
        "docker.io/library/registry:2",
        "-c",
        "printf '%s\\n' \"$HT\" > /htpasswd && exec registry serve /etc/docker/registry/config.yml",
    ]);
    let image = format!("localhost:{port}/skie-live/alpine:v1");
    let result = std::panic::catch_unwind(|| {
        let deadline = Instant::now() + Duration::from_secs(20);
        // The registry answers 401 once it is up.
        while Instant::now() < deadline
            && !Command::new("curl")
                .args([
                    "-s",
                    "-o",
                    "/dev/null",
                    "-m",
                    "2",
                    &format!("http://localhost:{port}/v2/"),
                ])
                .status()
                .is_ok_and(|s| s.success())
        {
            sleep(Duration::from_millis(500));
        }
        podman(&["tag", IMAGE, &image]);
        let good = RegistryAuth {
            registry: format!("localhost:{port}"),
            username: user.into(),
            password: pass.into(),
        };
        let bad = RegistryAuth {
            password: "nope".into(),
            ..good.clone()
        };

        let denied = c
            .push_image_with_auth(&image, None, Some(&bad), false)
            .unwrap_err();
        println!("bad credentials -> {denied}");
        let anon = c
            .push_image_with_auth(&image, None, None, false)
            .unwrap_err();
        println!("no credentials -> {anon}");
        c.push_image_with_auth(&image, None, Some(&good), false)
            .unwrap();

        c.remove_image(&image, true).unwrap();
        assert!(c.pull_image_with_auth(&image, None, false).is_err());
        assert!(c.pull_image_with_auth(&image, Some(&bad), false).is_err());
        c.pull_image_with_auth(&image, Some(&good), false).unwrap();
        assert!(
            c.images()
                .unwrap()
                .iter()
                .any(|i| i.repo_tags.contains(&image))
        );
    });
    let _ = c.remove_image(&image, true);
    let _ = c.remove_container(&name, true);
    result.unwrap();
}

/// Stores a credential in the real OS keychain and removes it again.
#[test]
#[ignore = "touches the OS keychain"]
fn keychain_round_trip() {
    let dir = std::env::temp_dir().join(unique("keychain"));
    let registry = format!("{}.skie-test.invalid", unique("kc"));
    let creds = Credentials::new(dir.join("registries.json"), KeyringStore);
    creds.add(&registry, "tester", "keychain-secret").unwrap();
    let result = std::panic::catch_unwind(|| {
        let got = creds.auth_for(&registry).unwrap().expect("stored");
        assert_eq!(
            (got.username.as_str(), got.password.as_str()),
            ("tester", "keychain-secret")
        );
        assert!(
            !fs::read_to_string(dir.join("registries.json"))
                .unwrap()
                .contains("keychain-secret")
        );
    });
    creds.remove(&registry).unwrap();
    assert!(creds.auth_for(&registry).unwrap().is_none());
    let _ = fs::remove_dir_all(&dir);
    result.unwrap();
}

#[test]
#[ignore = "needs network access"]
fn tags_come_from_any_registry() {
    let c = client();
    let tags = c.image_tags("alpine:3.20", None).unwrap();
    assert_eq!(tags.first().map(String::as_str), Some("latest"));
    assert!(tags.len() > 100 && tags.contains(&"3.20".to_owned()));
    let pause = c.image_tags("registry.k8s.io/pause", None).unwrap();
    assert!(pause.iter().all(|tag| !tag.starts_with("sha256-")));
    assert!(
        c.image_tags("docker.io/library/nosuchthing12", None)
            .is_err()
    );
}
