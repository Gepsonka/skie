//! One Skie per user: starting it again brings the running one forward.
//!
//! In the background Skie has no window, and some Linux desktops show no tray, so starting it once
//! more is the way back that works everywhere. The first Skie holds a lock file and listens on a
//! unix socket (a named pipe on Windows) next to its settings; a later one asks it to show its
//! window and exits.
//!
//! The lock decides who is first, not the socket: the system drops it with the process, so a crash
//! never leaves Skie locked out. Debug builds use names of their own, and another
//! `SKIE_CONFIG_DIR` is another Skie, so developing it does not get in the way of the installed one.

use std::{
    fs::{File, TryLockError},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{App, Global};
use skie_podman::transport::{self, Conn, Listener};

use crate::background;

/// How long to look for the running Skie before starting anyway.
const PATIENCE: Duration = Duration::from_secs(5);
/// How long either side waits for the other's few bytes.
const REPLY_WITHIN: Duration = Duration::from_secs(3);

const SHOW: &[u8] = b"show\n";
const DONE: &[u8] = b"ok\n";

const NAME: &str = if cfg!(debug_assertions) {
    "skie-dev"
} else {
    "skie"
};

/// What this process turned out to be.
pub enum Claim {
    /// The only Skie.
    First(Instance),
    /// Another Skie is running, and has been asked to show itself if that was wanted.
    Running,
    /// It could not be found out, or the other Skie does not answer. Better a second one than none.
    Unknown,
}

pub struct Instance {
    lock: File,
    listener: Listener,
}

/// Keeps the lock for as long as the app runs.
struct Held {
    _lock: File,
}

impl Global for Held {}

/// Tries to become the only Skie using `dir`. If there is one already and `show` is set, asks it
/// for its window.
pub fn claim(dir: &Path, show: bool) -> Claim {
    claim_within(dir, show, PATIENCE)
}

fn claim_within(dir: &Path, show: bool, patience: Duration) -> Claim {
    let endpoint = endpoint(dir);
    let deadline = Instant::now() + patience;
    loop {
        match lock(dir) {
            Ok(Some(lock)) => {
                return match listen(&endpoint) {
                    Ok(listener) => Claim::First(Instance { lock, listener }),
                    Err(e) => {
                        eprintln!("skie: cannot listen on {}: {e}", endpoint.display());
                        Claim::Unknown
                    }
                };
            }
            Ok(None) if !show => return Claim::Running,
            // Not answering can also mean that it is just starting or just ending: look again.
            Ok(None) => {
                if ask_to_show(&endpoint).is_ok() {
                    return Claim::Running;
                }
            }
            Err(e) => {
                eprintln!("skie: cannot lock {}: {e}", dir.display());
                return Claim::Unknown;
            }
        }
        if Instant::now() >= deadline {
            eprintln!("skie: another Skie is running but does not answer");
            return Claim::Unknown;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The lock, or `None` if another process has it.
fn lock(dir: &Path) -> io::Result<Option<File>> {
    std::fs::create_dir_all(dir)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{NAME}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// Only the holder of the lock calls this, so a socket that is still there is a leftover.
fn listen(endpoint: &Path) -> io::Result<Listener> {
    if !transport::is_pipe_path(endpoint) {
        match std::fs::remove_file(endpoint) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Listener::bind(endpoint)
}

fn endpoint(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        // Pipe names are shared by everyone on the computer; the settings folder is not.
        PathBuf::from(format!(
            r"\\.\pipe\{NAME}-{:016x}",
            fnv1a(dir.as_os_str().as_encoded_bytes())
        ))
    } else {
        dir.join(format!("{NAME}.sock"))
    }
}

/// The same for every build, which the standard library's hasher does not promise.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn ask_to_show(endpoint: &Path) -> io::Result<()> {
    skie_podman::process::let_others_take_focus();
    let mut conn = transport::connect(endpoint)?;
    conn.set_read_timeout(Some(REPLY_WITHIN))?;
    conn.set_write_timeout(Some(REPLY_WITHIN))?;
    conn.write_all(SHOW)?;
    let mut reply = [0; DONE.len()];
    conn.read_exact(&mut reply)?;
    if reply == DONE {
        Ok(())
    } else {
        Err(io::ErrorKind::InvalidData.into())
    }
}

/// Whether `conn` asks for the window.
fn wants_window(conn: &mut Conn) -> io::Result<bool> {
    conn.set_read_timeout(Some(REPLY_WITHIN))?;
    conn.set_write_timeout(Some(REPLY_WITHIN))?;
    let mut request = [0; SHOW.len()];
    conn.read_exact(&mut request)?;
    Ok(request == SHOW)
}

impl Instance {
    /// Answers later starts of Skie by showing the window, until the app quits.
    pub fn serve(self, cx: &mut App) {
        let (requests, mut waiting) = mpsc::unbounded::<Conn>();
        let listener = self.listener;
        thread::spawn(move || {
            loop {
                match listener.accept() {
                    Ok((mut conn, _)) => {
                        if wants_window(&mut conn).unwrap_or(false)
                            && requests.unbounded_send(conn).is_err()
                        {
                            return;
                        }
                    }
                    Err(_) => thread::sleep(Duration::from_secs(1)),
                }
            }
        });
        cx.spawn(async move |cx| {
            while let Some(mut conn) = waiting.next().await {
                if cx.update(background::show_window).is_err() {
                    break;
                }
                // Only now: without this the other one keeps trying, or starts by itself.
                let _ = conn.write_all(DONE);
            }
        })
        .detach();
        cx.set_global(Held { _lock: self.lock });
    }
}

/// Whether starting Skie again would reach this one.
pub fn serving(cx: &App) -> bool {
    cx.has_global::<Held>()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(300);

    /// Answers one request the way a running Skie does.
    fn answer_one(instance: Instance) -> thread::JoinHandle<bool> {
        thread::spawn(move || {
            // Named whole, so that the lock comes along with the listener.
            let Instance {
                lock: _lock,
                listener,
            } = instance;
            let (mut conn, _) = listener.accept().unwrap();
            let wanted = wants_window(&mut conn).unwrap();
            conn.write_all(DONE).unwrap();
            wanted
        })
    }

    fn first(dir: &Path) -> Instance {
        match claim_within(dir, true, SOON) {
            Claim::First(instance) => instance,
            Claim::Running => panic!("nothing else runs here"),
            Claim::Unknown => panic!("the lock and the socket work"),
        }
    }

    #[test]
    fn a_second_start_asks_the_first_for_its_window() {
        let dir = tempfile::tempdir().unwrap();
        let running = answer_one(first(dir.path()));
        assert!(matches!(
            claim_within(dir.path(), true, SOON),
            Claim::Running
        ));
        assert!(running.join().unwrap(), "it was asked for the window");
    }

    #[test]
    fn a_hidden_second_start_leaves_the_first_alone() {
        let dir = tempfile::tempdir().unwrap();
        let _running = first(dir.path());
        // Nothing accepts here, so asking would take until the deadline and end in `Unknown`.
        assert!(matches!(
            claim_within(dir.path(), false, SOON),
            Claim::Running
        ));
    }

    #[test]
    fn a_leftover_socket_does_not_stop_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        drop(first(dir.path()));
        assert!(cfg!(windows) || endpoint(dir.path()).exists());
        let _again = first(dir.path());
    }

    #[test]
    fn a_first_that_hangs_up_does_not_keep_skie_from_starting() {
        let dir = tempfile::tempdir().unwrap();
        let _held = lock(dir.path()).unwrap().expect("the lock is free");
        assert!(matches!(
            claim_within(dir.path(), true, SOON),
            Claim::Unknown
        ));
    }

    #[test]
    fn each_settings_folder_is_its_own_skie() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        assert_ne!(endpoint(a.path()), endpoint(b.path()));
        let _one = first(a.path());
        let _two = first(b.path());
    }

    #[test]
    fn the_hash_is_the_published_fnv1a() {
        assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    }
}
