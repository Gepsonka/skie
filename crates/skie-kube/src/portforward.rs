//! `kubectl port-forward`, managed: start one for a service or pod, keep track of it, stop it.
//!
//! This is how a cluster's services become reachable on `localhost`. Each forward is a child
//! `kubectl` process bound to `127.0.0.1` only; dropping [`Forwards`] (or quitting Skie) stops them.

use std::{
    io::{self, BufRead as _, BufReader},
    net::TcpListener,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use crate::{
    Error, Result,
    kubectl::{Target, check_name},
    resources::ResourceKind,
};

/// How long to wait for kubectl to say it is forwarding before giving up.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    pub id: u64,
    pub context: String,
    pub namespace: String,
    pub kind: ResourceKind,
    pub name: String,
    pub local: u16,
    pub remote: u16,
}

impl Forward {
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.local)
    }

    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.kind.kubectl(), self.name)
    }
}

/// A forwardable port parsed from a Service's display string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServicePort {
    pub port: u16,
}

/// The TCP ports in a service's `ports` summary (`"80:30080/TCP, 53/UDP"` → `[80]`).
#[must_use]
pub fn tcp_ports(summary: &str) -> Vec<ServicePort> {
    summary
        .split(',')
        .filter_map(|p| {
            let (ports, proto) = p.trim().rsplit_once('/')?;
            if !proto.eq_ignore_ascii_case("tcp") {
                return None;
            }
            ports
                .split(':')
                .next()?
                .parse()
                .ok()
                .map(|port| ServicePort { port })
        })
        .collect()
}

/// The local port to try first for `remote`: itself when unprivileged, else shifted up so
/// `80` becomes `8080` and `443` becomes `8443`.
#[must_use]
pub const fn suggested_local(remote: u16) -> u16 {
    if remote >= 1024 {
        remote
    } else {
        remote + 8000
    }
}

/// `preferred` if it is free on 127.0.0.1, else any free port the OS hands out.
///
/// # Errors
///
/// [`Error::Invalid`] if neither `preferred` nor an OS-assigned port can be bound.
pub fn free_port(preferred: u16) -> Result<u16> {
    let try_bind =
        |p: u16| TcpListener::bind(("127.0.0.1", p)).map(|l| l.local_addr().map(|a| a.port()));
    match try_bind(preferred) {
        Ok(Ok(p)) => Ok(p),
        _ => match try_bind(0) {
            Ok(Ok(p)) => Ok(p),
            _ => Err(Error::Invalid("no free local port".into())),
        },
    }
}

/// The arguments for forwarding `local` to `remote` of one object.
///
/// # Errors
///
/// [`Error::Invalid`] if `kind` cannot be port-forwarded (only pods, services and deployments
/// can), `name` is not a valid object name, or `target` has no namespace.
pub fn args(
    target: &Target,
    kind: ResourceKind,
    name: &str,
    local: u16,
    remote: u16,
) -> Result<Vec<String>> {
    if !matches!(
        kind,
        ResourceKind::Pod | ResourceKind::Service | ResourceKind::Deployment
    ) {
        return Err(Error::Invalid(format!(
            "cannot port-forward a {}",
            kind.label()
        )));
    }
    check_name(name)?;
    let ns = target
        .namespace()
        .ok_or_else(|| Error::Invalid("a namespace is needed to port-forward".into()))?;
    Ok(vec![
        format!("--context={}", target.context()),
        format!("--namespace={ns}"),
        "port-forward".into(),
        "--address=127.0.0.1".into(),
        format!("{}/{name}", kind.kubectl()),
        format!("{local}:{remote}"),
    ])
}

/// `ETXTBSY`: the executable is still open for writing somewhere.
const TEXT_FILE_BUSY: i32 = 26;

/// Spawns `command`, retrying briefly while the executable is "text file busy".
///
/// On Linux, exec fails with `ETXTBSY` when any process still holds the binary open for
/// writing. That happens right after the file is written if another thread forks at that
/// moment, since the child inherits the write descriptor until it execs. It clears in
/// milliseconds.
fn spawn_retrying_busy(command: &mut Command) -> io::Result<Child> {
    let mut attempts = 0;
    loop {
        match command.spawn() {
            Err(e) if e.raw_os_error() == Some(TEXT_FILE_BUSY) && attempts < 10 => {
                attempts += 1;
                thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

/// Starts `kubectl port-forward` with `bin` and waits until it reports it is forwarding.
/// Blocking (up to `READY_TIMEOUT`): call it from a background thread.
///
/// # Errors
///
/// Fails if the arguments are invalid (see [`args`]), no local port is free, `bin` cannot be
/// started, or kubectl does not report forwarding within `READY_TIMEOUT` (the error then carries
/// its stderr).
pub fn spawn(
    bin: &Path,
    id: u64,
    target: &Target,
    kind: ResourceKind,
    name: &str,
    remote: u16,
    preferred_local: u16,
) -> Result<(Forward, Child)> {
    let namespace = target
        .namespace()
        .ok_or_else(|| Error::Invalid("a namespace is needed to port-forward".into()))?
        .to_owned();
    let local = free_port(preferred_local)?;
    let mut command = Command::new(bin);
    skie_podman::process::no_console(&mut command);
    command
        .args(args(target, kind, name, local, remote)?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_retrying_busy(&mut command).map_err(Error::Io)?;
    // Both were configured as piped above, so this only guards against the impossible.
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Error::Invalid(
            "kubectl port-forward has no output pipes".into(),
        ));
    };

    // Report the first "Forwarding from…" line; keep draining so kubectl never blocks on a
    // full pipe (it logs every connection).
    let (tx, rx) = mpsc::channel::<()>();
    thread::spawn(move || {
        let mut sent = false;
        for line in BufReader::new(stdout)
            .lines()
            .map_while(std::result::Result::ok)
        {
            if !sent && line.contains("Forwarding from") {
                sent = tx.send(()).is_ok();
            }
        }
    });
    let (err_tx, err_rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let text: Vec<String> = BufReader::new(stderr)
            .lines()
            .map_while(std::result::Result::ok)
            .collect();
        let _ = err_tx.send(text.join("\n"));
    });

    if rx.recv_timeout(READY_TIMEOUT) == Ok(()) {
        Ok((
            Forward {
                id,
                context: target.context().to_owned(),
                namespace,
                kind,
                name: name.to_owned(),
                local,
                remote,
            },
            child,
        ))
    } else {
        let _ = child.kill();
        let _ = child.wait();
        let why = err_rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_default();
        Err(Error::Invalid(if why.trim().is_empty() {
            "kubectl did not start forwarding in time".to_owned()
        } else {
            why.trim().to_owned()
        }))
    }
}

/// The forwards currently running. Dropping it stops them all.
#[derive(Default)]
pub struct Forwards {
    next_id: u64,
    items: Vec<(Forward, Child)>,
}

impl Forwards {
    pub const fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn add(&mut self, forward: Forward, child: Child) {
        self.items.push((forward, child));
    }

    #[must_use]
    pub fn list(&self) -> Vec<Forward> {
        self.items.iter().map(|(f, _)| f.clone()).collect()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn stop(&mut self, id: u64) {
        if let Some(i) = self.items.iter().position(|(f, _)| f.id == id) {
            let (_, mut child) = self.items.remove(i);
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Stops every forward that was not started against `context`.
    pub fn stop_other_contexts(&mut self, context: Option<&str>) {
        self.items.retain_mut(|(f, child)| {
            let keep = context == Some(f.context.as_str());
            if !keep {
                let _ = child.kill();
                let _ = child.wait();
            }
            keep
        });
    }

    pub fn stop_all(&mut self) {
        for (_, mut child) in self.items.drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Removes forwards whose kubectl exited on its own (pod deleted, cluster stopped) and
    /// returns them.
    pub fn reap(&mut self) -> Vec<Forward> {
        let mut gone = Vec::new();
        self.items.retain_mut(|(f, child)| {
            if matches!(child.try_wait(), Ok(None)) {
                true
            } else {
                gone.push(f.clone());
                false
            }
        });
        gone
    }
}

impl Drop for Forwards {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt as _, path::PathBuf};

    use super::*;

    fn target() -> Target {
        Target::new("kind-dev", Some("web".into())).unwrap()
    }

    /// A stand-in `kubectl` shell script.
    fn script(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("skie-pf-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kubectl");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn parses_tcp_ports_from_the_service_summary() {
        let ports = |s: &str| tcp_ports(s).into_iter().map(|p| p.port).collect::<Vec<_>>();
        assert_eq!(ports("443/TCP"), [443]);
        assert_eq!(ports("80:30080/TCP, 53/UDP"), [80]);
        assert_eq!(ports("8080/TCP, 9090/TCP"), [8080, 9090]);
        assert!(ports("").is_empty());
        assert!(ports("53/UDP").is_empty());
        assert!(ports("garbage").is_empty());
    }

    #[test]
    fn privileged_ports_are_shifted() {
        assert_eq!(suggested_local(80), 8080);
        assert_eq!(suggested_local(443), 8443);
        assert_eq!(suggested_local(3000), 3000);
    }

    #[test]
    fn a_busy_port_falls_back_to_a_free_one() {
        let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let busy = held.local_addr().unwrap().port();
        let got = free_port(busy).unwrap();
        assert_ne!(got, busy);
        assert_ne!(got, 0);
    }

    #[test]
    fn args_pin_context_namespace_and_loopback() {
        let a = args(&target(), ResourceKind::Service, "web", 8080, 80).unwrap();
        assert_eq!(
            a,
            [
                "--context=kind-dev",
                "--namespace=web",
                "port-forward",
                "--address=127.0.0.1",
                "service/web",
                "8080:80"
            ]
        );
        assert!(args(&target(), ResourceKind::Node, "n", 1, 1).is_err());
        assert!(args(&target(), ResourceKind::Pod, "--all", 1, 1).is_err());
        let no_ns = Target::new("kind-dev", None).unwrap();
        assert!(args(&no_ns, ResourceKind::Pod, "p", 1, 1).is_err());
    }

    #[test]
    fn choosing_another_cluster_stops_a_forward() {
        let bin = script(
            "other",
            "echo 'Forwarding from 127.0.0.1:1 -> 80'; exec sleep 30",
        );
        for context in [Some("kind-prod"), None] {
            let mut fw = Forwards::default();
            let id = fw.next_id();
            let (forward, child) =
                spawn(&bin, id, &target(), ResourceKind::Service, "web", 80, 18090).unwrap();
            fw.add(forward, child);
            fw.stop_other_contexts(context);
            assert!(fw.is_empty(), "{context:?}");
        }
    }

    #[test]
    fn a_forward_is_ready_once_kubectl_says_so_and_stops_on_demand() {
        let bin = script(
            "ok",
            "echo 'Forwarding from 127.0.0.1:1 -> 80'; exec sleep 30",
        );
        let mut fw = Forwards::default();
        let id = fw.next_id();
        let (forward, child) =
            spawn(&bin, id, &target(), ResourceKind::Service, "web", 80, 18080).unwrap();
        assert_eq!(forward.remote, 80);
        assert_eq!(forward.url(), format!("http://127.0.0.1:{}", forward.local));
        assert_eq!(forward.label(), "service/web");
        fw.add(forward, child);
        assert_eq!(fw.list().len(), 1);
        assert!(fw.reap().is_empty(), "still running");
        fw.stop_other_contexts(Some("kind-dev"));
        assert_eq!(fw.list().len(), 1, "its own cluster is still chosen");
        fw.stop(id);
        assert!(fw.is_empty());
    }

    #[test]
    fn a_failing_kubectl_reports_why() {
        let bin = script(
            "fail",
            "echo 'error: services \"web\" not found' >&2; exit 1",
        );
        let err = spawn(&bin, 1, &target(), ResourceKind::Service, "web", 80, 18081).unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
    }

    #[test]
    fn exited_forwards_are_reaped_and_drop_stops_the_rest() {
        let quick = script(
            "quick",
            "echo 'Forwarding from 127.0.0.1:1 -> 80'; sleep 0.3",
        );
        let mut fw = Forwards::default();
        let (f, c) = spawn(
            &quick,
            fw.next_id(),
            &target(),
            ResourceKind::Pod,
            "p",
            80,
            18082,
        )
        .unwrap();
        fw.add(f, c);
        thread::sleep(Duration::from_millis(800));
        assert_eq!(fw.reap().len(), 1);
        assert!(fw.is_empty());

        let long = script(
            "long",
            "echo 'Forwarding from 127.0.0.1:1 -> 80'; exec sleep 30",
        );
        let (f, c) = spawn(
            &long,
            fw.next_id(),
            &target(),
            ResourceKind::Pod,
            "p",
            80,
            18083,
        )
        .unwrap();
        let pid = c.id();
        fw.add(f, c);
        drop(fw);
        // The process is gone once the manager is dropped.
        thread::sleep(Duration::from_millis(200));
        assert!(
            !Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );
    }
}
