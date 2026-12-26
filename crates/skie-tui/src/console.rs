//! Hands this terminal to a program in a container until it ends or the user leaves it.

use std::io::{Read, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use crate::local::Console;

/// How much of the end of what podman complains about is kept.
const KEPT: usize = 4096;
/// What podman says, as an error, when the user leaves with the detach keys.
const DETACHED: &str = "detached from container";

/// Whether another program has the terminal.
static LENT: AtomicBool = AtomicBool::new(false);

/// While this lives, Ctrl-C is for the program that was given the terminal, not for Skie.
#[derive(Debug)]
#[must_use]
pub struct Lent(());

/// Say that another program gets the terminal. Skie itself reads Ctrl-C as a key, but such a
/// program may leave it a signal, and that one goes to everything on the terminal.
pub fn lend() -> Lent {
    static LISTEN: Once = Once::new();
    LENT.store(true, Ordering::SeqCst);
    LISTEN.call_once(|| {
        // Without it, Ctrl-C ends Skie too, which is no reason not to go on.
        drop(ctrlc::set_handler(|| {
            if !LENT.load(Ordering::SeqCst) {
                end();
            }
        }));
    });
    Lent(())
}

impl Drop for Lent {
    fn drop(&mut self) {
        LENT.store(false, Ordering::SeqCst);
    }
}

/// What Ctrl-C does to a program that does not listen for it.
#[expect(clippy::exit, reason = "a signal handler has nobody to return to")]
fn end() -> ! {
    std::process::exit(130)
}

/// Talk to a shell in the container `id`, or to its main process.
///
/// # Errors
///
/// Returns what to tell the user if podman is missing, cannot start or fails. How the program in
/// the container ended is not an error.
pub fn run(socket: Option<&Path>, what: Console, id: &str, name: &str) -> Result<(), String> {
    let podman = skie_podman::machine::find_podman()
        .ok_or("The podman program was not found; it is needed for this")?;
    let mut command = Command::new(podman);
    // The engine in use is not always the one `podman` would pick by itself.
    #[cfg(unix)]
    if let Some(socket) = socket {
        command
            .arg("--url")
            .arg(format!("unix://{}", socket.display()));
    }
    #[cfg(not(unix))]
    let _ = socket;
    command.args(args(what, id));
    match what {
        Console::Shell => {
            let status = command
                .status()
                .map_err(|error| format!("Could not start podman for {name}: {error}"))?;
            outcome(what, name, status.code(), "")
        }
        Console::Main => {
            // If this cannot be shown, neither can the rest.
            drop(writeln!(
                std::io::stdout(),
                "Attached to {name}. Leave it running with Ctrl-P Ctrl-Q, or with Ctrl-C if it \
                 has no terminal of its own.\r"
            ));
            let (code, said) = watched(command)
                .map_err(|error| format!("Could not start podman for {name}: {error}"))?;
            outcome(what, name, code, &said)
        }
    }
}

/// Open a shell in a Kubernetes pod; `args` are for `kubectl`.
///
/// # Errors
///
/// Returns what to tell the user if kubectl is missing or cannot start, or what it complained
/// about.
pub fn pod(args: &[String], name: &str) -> Result<(), String> {
    let kubectl = skie_kube::kubectl::find_kubectl().ok_or("kubectl was not found")?;
    let mut command = Command::new(kubectl);
    command.args(args);
    let (code, said) =
        watched(command).map_err(|error| format!("Could not start kubectl for {name}: {error}"))?;
    if code == Some(0) {
        return Ok(());
    }
    pod_outcome(name, &said)
}

/// kubectl also passes on how the last command in the shell went, which is not its own failure.
fn pod_outcome(name: &str, said: &str) -> Result<(), String> {
    said.lines()
        .map(str::trim)
        .rfind(|line| {
            !line.is_empty()
                && !line.starts_with("command terminated with exit code")
                && !line.starts_with("Defaulted container")
        })
        .map_or(Ok(()), |why| {
            Err(format!("Could not open a shell in {name}: {why}"))
        })
}

/// What to ask `podman` for.
fn args(what: Console, id: &str) -> Vec<&str> {
    const SHELL: &str = "command -v bash >/dev/null 2>&1 && exec bash || exec sh";
    match what {
        Console::Shell => vec!["exec", "-it", id, "sh", "-c", SHELL],
        // Without the first, Ctrl-C would end a container that has no terminal. The keys are named
        // because the user's configuration may have others.
        Console::Main => vec![
            "attach",
            "--sig-proxy=false",
            "--detach-keys=ctrl-p,ctrl-q",
            id,
        ],
    }
}

/// Run `command`, showing its errors and keeping the end of them.
fn watched(mut command: Command) -> std::io::Result<(Option<i32>, String)> {
    let mut child = command.stderr(Stdio::piped()).spawn()?;
    let errors = child
        .stderr
        .take()
        .map(|pipe| thread::spawn(move || copy(pipe)));
    let status = child.wait()?;
    let said = errors
        .and_then(|thread| thread.join().ok())
        .unwrap_or_default();
    Ok((status.code(), said))
}

/// Pass everything on to our own errors, and return the end of it.
fn copy(mut from: impl Read) -> String {
    let mut kept = Vec::new();
    let mut buffer = [0_u8; 1024];
    while let Ok(count @ 1..) = from.read(&mut buffer) {
        let part = buffer.get(..count).unwrap_or_default();
        // The container's own errors come this way too, so they must be shown.
        drop(std::io::stderr().write_all(part));
        kept.extend_from_slice(part);
        kept.drain(..kept.len().saturating_sub(KEPT));
    }
    String::from_utf8_lossy(&kept).into_owned()
}

/// Podman's own failures; any other code is how the program in the container ended.
fn outcome(what: Console, name: &str, code: Option<i32>, said: &str) -> Result<(), String> {
    let Some(code @ 125..=127) = code else {
        return Ok(());
    };
    match what {
        Console::Shell => Err(format!(
            "Could not open a shell in {name}: podman exec ended with {code}"
        )),
        Console::Main if said.contains(DETACHED) => Ok(()),
        Console::Main => {
            let why = said
                .lines()
                .rev()
                .find_map(|line| line.trim().strip_prefix("Error: "))
                .map_or_else(|| format!("podman ended with {code}"), str::to_owned);
            Err(format!("Could not attach to {name}: {why}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attaching_never_passes_ctrl_c_on_as_a_signal() {
        let args = args(Console::Main, "web");
        assert_eq!(args.first(), Some(&"attach"), "the command");
        assert!(args.contains(&"--sig-proxy=false"), "{args:?}");
        assert_eq!(args.last(), Some(&"web"), "the container");
    }

    #[test]
    fn leaving_with_the_keys_is_no_failure() {
        let end = |code, said| outcome(Console::Main, "web", code, said);
        assert_eq!(
            end(Some(125), "Error: detached from container\n"),
            Ok(()),
            "left"
        );
        assert_eq!(end(Some(3), ""), Ok(()), "the program ended");
        assert_eq!(end(None, ""), Ok(()), "podman was interrupted");
        assert_eq!(
            end(Some(125), "\nError: no such container web\r\n"),
            Err("Could not attach to web: no such container web".to_owned()),
            "podman's own words"
        );
        assert_eq!(
            end(Some(125), ""),
            Err("Could not attach to web: podman ended with 125".to_owned()),
            "without any"
        );
    }

    #[test]
    fn a_pods_shell_fails_only_if_kubectl_does() {
        let left =
            "Defaulted container \"app\" out of: app, log\ncommand terminated with exit code 130\n";
        assert_eq!(pod_outcome("api-0", left), Ok(()), "the shell ended");
        assert_eq!(
            pod_outcome("api-0", "Error from server (NotFound): pods \"api-0\" not found\n"),
            Err(
                "Could not open a shell in api-0: Error from server (NotFound): pods \"api-0\" not found"
                    .to_owned()
            ),
            "kubectl's own words"
        );
    }

    #[test]
    fn only_the_end_of_the_errors_is_kept() {
        let long = format!("{}Error: the end", "x".repeat(3 * KEPT));
        let kept = copy(long.as_bytes());
        assert_eq!(kept.len(), KEPT, "bounded");
        assert!(kept.ends_with("Error: the end"), "the end");
    }
}
