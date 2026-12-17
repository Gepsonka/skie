//! Exercises the engine threads against a real Podman.
//!
//! Ignored by default, because it needs a running engine (and, on macOS/Windows, a started
//! machine): `cargo test --test live -- --ignored`.

#[cfg(test)]
mod engine {
    use std::sync::mpsc;
    use std::time::Duration;

    use std::process::Command;

    use skie_podman::{NetworkSpec, RunSpec, VolumeSpec};
    use skie_tui::engine::{
        Command as EngineCommand, Connection, ContainerAction, Engine, MachineCommand, Msg,
        Resource, Snapshot,
    };
    use skie_tui::kube_worker::KubeCommand;
    use skie_tui::quadlet_worker::{QuadletCommand, QuadletView};

    const WAIT: Duration = Duration::from_secs(60);

    /// Reads (never changes) the first container the engine lists: its `inspect` JSON and a log
    /// stream, which must open, deliver output or end, and then close promptly when cancelled.
    /// Contents are asserted on structurally and never printed.
    #[test]
    #[ignore = "needs a running Podman engine with at least one container"]
    fn inspects_and_streams_logs_of_an_existing_container() {
        let (reports, inbox) = mpsc::channel();
        let engine = Engine::spawn(None, reports, |msg| msg);

        let Msg::State { snapshot, .. } = inbox.recv_timeout(WAIT).expect("a first state") else {
            panic!("expected a state first");
        };
        let snapshot = snapshot.expect("the engine is reachable");
        let Some(container) = snapshot.containers.first() else {
            return;
        };
        let id = container.id.clone();

        let commands = engine.commands();
        commands
            .send(EngineCommand::Inspect {
                resource: Resource::Container,
                id: id.clone(),
            })
            .expect("the worker is alive");
        commands
            .send(EngineCommand::FollowLogs {
                session: 41,
                id: id.clone(),
            })
            .expect("the worker is alive");

        let mut inspected = false;
        let mut got_logs_or_end = false;
        while !(inspected && got_logs_or_end) {
            match inbox
                .recv_timeout(WAIT)
                .expect("the engine keeps answering")
            {
                Msg::Inspect {
                    id: answered,
                    result,
                    ..
                } => {
                    assert_eq!(answered, id, "answer is for the requested container");
                    let json = result.expect("inspect succeeds");
                    assert!(
                        json.contains(&id),
                        "inspect output mentions the container id"
                    );
                    inspected = true;
                }
                Msg::LogChunk { session, text } => {
                    assert_eq!(session, 41, "chunks carry the requested session");
                    assert!(!text.is_empty(), "empty chunks are never sent");
                    got_logs_or_end = true;
                }
                Msg::LogEnded { session, error } => {
                    assert_eq!(session, 41, "the end carries the requested session");
                    assert_eq!(error, None, "the stream ended cleanly");
                    got_logs_or_end = true;
                }
                Msg::State { .. }
                | Msg::Done(_)
                | Msg::KubeConfig { .. }
                | Msg::KubeNamespaces { .. }
                | Msg::KubeItems { .. }
                | Msg::Machines(_)
                | Msg::Quadlets(_)
                | Msg::Cluster(_)
                | Msg::QuadletSource { .. } => {}
            }
        }

        // Closing the stream must unblock the reading thread, which then reports the end.
        commands
            .send(EngineCommand::StopLogs)
            .expect("the worker is alive");
        while !matches!(
            inbox
                .recv_timeout(WAIT)
                .expect("the stream closes after StopLogs"),
            Msg::LogEnded { session: 41, .. }
        ) {}
    }

    /// Runs `podman` with `args`, panicking on failure; only used on throwaway resources.
    fn podman(args: &[&str]) {
        let status = Command::new("podman")
            .args(args)
            .status()
            .expect("podman runs");
        assert!(status.success(), "podman {args:?} failed");
    }

    /// Waits for the notice that answers an action; a timeout counts as a failure.
    fn next_notice(inbox: &mpsc::Receiver<Msg>) -> Result<String, String> {
        loop {
            match inbox.recv_timeout(WAIT) {
                Ok(Msg::Done(notice)) => return notice,
                Ok(_) => {}
                Err(error) => return Err(format!("no answer: {error}")),
            }
        }
    }

    /// Collects reports until the engine has been quiet for a few seconds and returns the last
    /// snapshot among them.
    fn settled_snapshot(inbox: &mpsc::Receiver<Msg>) -> Box<Snapshot> {
        let mut last = None;
        while let Ok(msg) = inbox.recv_timeout(Duration::from_secs(3)) {
            if let Msg::State {
                snapshot: Some(snapshot),
                ..
            } = msg
            {
                last = Some(snapshot);
            }
        }
        last.expect("a snapshot after the refresh")
    }

    /// Creates a throwaway network and volume itself (never touching existing ones), has the
    /// engine remove them, and checks they are gone from the next snapshot.
    #[test]
    #[ignore = "needs a running Podman engine"]
    fn removes_a_network_and_a_volume() {
        let suffix = std::process::id();
        let network = format!("skie-tui-live-net-{suffix}");
        let volume = format!("skie-tui-live-vol-{suffix}");
        podman(&["network", "create", &network]);
        podman(&["volume", "create", &volume]);

        let (reports, inbox) = mpsc::channel();
        let engine = Engine::spawn(None, reports, |msg| msg);
        let commands = engine.commands();

        commands
            .send(EngineCommand::RemoveNetwork {
                name: network.clone(),
            })
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Removed network {network}")),
            "network removed"
        );
        commands
            .send(EngineCommand::RemoveVolume {
                name: volume.clone(),
            })
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Removed volume {volume}")),
            "volume removed"
        );

        // Removing something that no longer exists reports a failure instead of hanging.
        commands
            .send(EngineCommand::RemoveVolume {
                name: volume.clone(),
            })
            .expect("the worker is alive");
        assert!(next_notice(&inbox).is_err(), "a missing volume is an error");

        // The refresh after each action ends with a snapshot that no longer lists them.
        commands
            .send(EngineCommand::Refresh)
            .expect("the worker is alive");
        let snapshot = settled_snapshot(&inbox);
        assert!(
            snapshot.networks.iter().all(|found| found.name != network),
            "the network is gone"
        );
        assert!(
            snapshot.volumes.iter().all(|found| found.name != volume),
            "the volume is gone"
        );
    }

    /// Creates a volume, a network and a container (from an image the engine already has, so
    /// nothing is downloaded) through the engine, checks they show up, and removes them again.
    /// Every name is throwaway; nothing existing is touched.
    #[test]
    #[ignore = "needs a running Podman engine with a local alpine image"]
    fn creates_and_runs_throwaway_resources() {
        let suffix = std::process::id();
        let volume = format!("skie-tui-live-run-vol-{suffix}");
        let network = format!("skie-tui-live-run-net-{suffix}");
        let container = format!("skie-tui-live-run-ctr-{suffix}");

        let (reports, inbox) = mpsc::channel();
        let engine = Engine::spawn(None, reports, |msg| msg);
        let commands = engine.commands();

        let Msg::State { snapshot, .. } = inbox.recv_timeout(WAIT).expect("a first state") else {
            panic!("expected a state first");
        };
        let snapshot = snapshot.expect("the engine is reachable");
        let Some(image) = snapshot
            .images
            .iter()
            .flat_map(|image| image.repo_tags.iter())
            .find(|tag| tag.contains("alpine"))
            .cloned()
        else {
            return;
        };

        commands
            .send(EngineCommand::CreateVolume(VolumeSpec {
                name: volume.clone(),
                ..VolumeSpec::default()
            }))
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Created volume {volume}")),
            "volume created"
        );
        commands
            .send(EngineCommand::CreateNetwork(NetworkSpec {
                name: network.clone(),
                dns_enabled: true,
                ..NetworkSpec::default()
            }))
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Created network {network}")),
            "network created"
        );

        commands
            .send(EngineCommand::RunContainer(Box::new(RunSpec {
                image: image.clone(),
                name: container.clone(),
                command: vec!["sleep".to_owned(), "60".to_owned()],
                ..RunSpec::default()
            })))
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Starting {image}…")),
            "the run is announced"
        );
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Started {container} from {image}")),
            "the container started"
        );

        commands
            .send(EngineCommand::Refresh)
            .expect("the worker is alive");
        let snapshot = settled_snapshot(&inbox);
        let found = snapshot
            .containers
            .iter()
            .find(|candidate| candidate.name() == container)
            .expect("the new container is listed");
        assert!(found.is_running(), "it is running");
        assert!(
            snapshot.volumes.iter().any(|found| found.name == volume),
            "volume listed"
        );
        assert!(
            snapshot.networks.iter().any(|found| found.name == network),
            "network listed"
        );

        // Clean up, in the order that works: the container first.
        commands
            .send(EngineCommand::Container {
                action: ContainerAction::Remove,
                id: found.id.clone(),
                name: container.clone(),
            })
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Removed {container}")),
            "container removed"
        );
        commands
            .send(EngineCommand::RemoveVolume {
                name: volume.clone(),
            })
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Removed volume {volume}")),
            "volume removed"
        );
        commands
            .send(EngineCommand::RemoveNetwork {
                name: network.clone(),
            })
            .expect("the worker is alive");
        assert_eq!(
            next_notice(&inbox),
            Ok(format!("Removed network {network}")),
            "network removed"
        );
    }

    /// Reading the kubeconfig contacts no cluster, so this works wherever it runs, with or
    /// without Kubernetes, kubectl or a Podman engine.
    #[test]
    #[ignore = "reads the real kubeconfig of whoever runs it"]
    fn reads_the_kubeconfig_without_contacting_a_cluster() {
        let (reports, inbox) = mpsc::channel();
        let engine = Engine::spawn(None, reports, |msg| msg);
        engine
            .commands()
            .send(EngineCommand::Kube(KubeCommand::LoadConfig))
            .expect("the worker is alive");
        loop {
            let msg = inbox.recv_timeout(WAIT).expect("the kubeconfig is read");
            if let Msg::KubeConfig {
                contexts, current, ..
            } = msg
            {
                if let Some(current) = current {
                    assert!(
                        contexts.iter().any(|context| context.name == current)
                            || contexts.is_empty(),
                        "the current context is one of the contexts"
                    );
                }
                return;
            }
        }
    }

    /// Removes the throwaway quadlet even when an assertion fails halfway.
    struct RemoveOnDrop(String);

    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let machines = skie_podman::machine::list_machines().unwrap_or_default();
            let running = machines.iter().find(|machine| machine.running);
            if let Some(backend) =
                skie_quadlet::Backend::detect(running.map(|found| found.name.as_str()))
            {
                let quadlets = skie_quadlet::Quadlets::new(skie_quadlet::SystemShell::new(backend));
                drop(quadlets.remove(&self.0, &skie_tui::quadlet_worker::unit_name(&self.0)));
            }
        }
    }

    /// Creates, lists, reads, changes and removes a throwaway `.volume` quadlet (never started,
    /// so no volume is ever created) in the running machine or on this Linux host.
    #[test]
    #[ignore = "needs a running Podman machine (or Linux with systemd)"]
    fn creates_reads_saves_and_removes_a_throwaway_quadlet() {
        let (reports, inbox) = mpsc::channel();
        let engine = Engine::spawn(None, reports, |msg| msg);
        let commands = engine.commands();
        let name = format!("skie-tui-live-{}.volume", std::process::id());
        let _cleanup = RemoveOnDrop(name.clone());
        let send = |command: QuadletCommand| {
            commands
                .send(EngineCommand::Quadlet(command))
                .expect("the worker is alive");
        };
        // Waits for the next listing, ignoring everything else.
        let listing = || loop {
            if let Msg::Quadlets(result) = inbox.recv_timeout(WAIT).expect("a listing") {
                return result.expect("the quadlets can be listed");
            }
        };

        send(QuadletCommand::Create { name: name.clone() });
        let created = listing();
        assert!(
            created.quadlets.iter().any(|found| found.name == name),
            "the new quadlet is listed in {}",
            created.place
        );

        send(QuadletCommand::Text {
            key: "definition".to_owned(),
            name: name.clone(),
            unit: skie_tui::quadlet_worker::unit_name(&name),
            view: QuadletView::Definition,
        });
        let text = loop {
            if let Msg::Inspect { id, result, .. } = inbox.recv_timeout(WAIT).expect("an answer")
                && id == "definition"
            {
                break result.expect("the file can be read");
            }
        };
        assert!(text.contains("[Volume]"), "the starter template: {text}");

        send(QuadletCommand::Save {
            name: name.clone(),
            content: format!("{text}Label=made-by=skie-tui\n"),
        });
        listing();
        send(QuadletCommand::Read { name: name.clone() });
        let saved = loop {
            if let Msg::QuadletSource { result, .. } =
                inbox.recv_timeout(WAIT).expect("the file text")
            {
                break result.expect("the file can be read");
            }
        };
        assert!(
            saved.contains("Label=made-by=skie-tui"),
            "the edit was saved: {saved}"
        );

        send(QuadletCommand::Remove { name: name.clone() });
        let after = listing();
        assert!(
            after.quadlets.iter().all(|found| found.name != name),
            "the quadlet is gone"
        );
    }

    /// Lists the machines (read-only; the machines themselves are never started or stopped).
    #[test]
    #[ignore = "needs podman on PATH"]
    fn lists_podman_machines_by_clean_names() {
        let (reports, inbox) = mpsc::channel();
        let engine = Engine::spawn(None, reports, |msg| msg);
        engine
            .commands()
            .send(EngineCommand::Machine(MachineCommand::List))
            .expect("the worker is alive");
        loop {
            let msg = inbox.recv_timeout(WAIT).expect("the machines are listed");
            if let Msg::Machines(result) = msg {
                // Hosts without machines (native Linux) answer with an error, which is fine.
                for machine in result.unwrap_or_default() {
                    assert!(!machine.name.is_empty(), "a machine has a name");
                    assert!(
                        !machine.name.ends_with('*'),
                        "{}: the default marker is not part of the name",
                        machine.name
                    );
                }
                return;
            }
        }
    }

    #[test]
    #[ignore = "needs a running Podman engine"]
    fn connects_lists_and_refreshes() {
        let (reports, inbox) = mpsc::channel();
        let engine = Engine::spawn(None, reports, |msg| msg);

        let first = inbox
            .recv_timeout(WAIT)
            .expect("the worker reports a state");
        let Msg::State {
            connection,
            snapshot,
        } = first
        else {
            panic!("expected a state first, got {first:?}");
        };
        assert_eq!(connection, Connection::Running, "engine must be reachable");
        let snapshot = snapshot.expect("a running connection carries a snapshot");
        assert!(
            !snapshot.info.version.version.is_empty(),
            "the engine reports its version"
        );
        assert!(
            snapshot
                .containers
                .iter()
                .all(|container| !container.is_infra),
            "infra containers are hidden"
        );
        assert!(
            snapshot.images.iter().all(|image| !image.id.is_empty()),
            "every listed image has an id"
        );

        engine
            .commands()
            .send(EngineCommand::Refresh)
            .expect("the worker is alive");
        // The events thread also asks for a refresh when it connects, so any number of states
        // may arrive; what matters is that they keep coming and stay healthy.
        let again = inbox.recv_timeout(WAIT).expect("a refresh is answered");
        assert!(
            matches!(
                again,
                Msg::State {
                    connection: Connection::Running,
                    ..
                }
            ),
            "still connected after a refresh: {again:?}"
        );
    }
}
