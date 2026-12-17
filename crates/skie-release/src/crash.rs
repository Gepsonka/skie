//! Crash logging.
//!
//! Panics are **always** written to a local file (`~/.skie/crashes/`); nothing leaves the
//! machine. The `crash_reports` opt-in only marks a report as eligible for upload by a
//! future uploader, which does not exist yet (this is a stub by design).

use std::{
    fmt::Write as _,
    panic::PanicHookInfo,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[must_use]
pub fn crash_dir() -> PathBuf {
    crate::data_dir().join("crashes")
}

/// Installs a panic hook that appends a report file to [`crash_dir`] and then runs the previous
/// hook (so the usual stderr message still appears). Keeps at most `MAX_REPORTS` files.
pub fn install(app_version: &'static str) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(path) = write_report(&crash_dir(), app_version, info) {
            eprintln!("skie: crash report written to {}", path.display());
        }
        previous(info);
    }));
}

const MAX_REPORTS: usize = 20;

fn write_report(
    dir: &Path,
    app_version: &str,
    info: &PanicHookInfo<'_>,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let path = dir.join(format!("panic-{secs}-{}.log", std::process::id()));
    std::fs::write(&path, format_report(app_version, secs, info))?;
    prune(dir, MAX_REPORTS);
    Ok(path)
}

fn format_report(app_version: &str, unix_secs: u64, info: &PanicHookInfo<'_>) -> String {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic payload>".to_owned());
    let location = info
        .location()
        .map_or_else(|| "<unknown>".to_owned(), ToString::to_string);
    let thread = std::thread::current();
    let mut out = String::new();
    let _ = writeln!(out, "skie {app_version}");
    let _ = writeln!(
        out,
        "os: {} {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(out, "unix_time: {unix_secs}");
    let _ = writeln!(out, "thread: {}", thread.name().unwrap_or("<unnamed>"));
    let _ = writeln!(out, "location: {location}");
    let _ = writeln!(out, "message: {message}");
    let _ = writeln!(
        out,
        "\nbacktrace:\n{}",
        std::backtrace::Backtrace::force_capture()
    );
    out
}

/// Deletes the oldest reports beyond `keep` (names sort by timestamp).
fn prune(dir: &Path, keep: usize) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    files.sort();
    let excess = files.len().saturating_sub(keep);
    for old in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(old);
    }
}

/// Reports from previous runs, newest first, so the app can mention "Skie crashed last time".
pub fn recent_reports() -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(crash_dir()) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "log"))
        .collect();
    files.sort();
    files.reverse();
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_newest() {
        let dir = std::env::temp_dir().join(format!("skie-crash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("panic-{i:03}-1.log")), "x").unwrap();
        }
        prune(&dir, 2);
        let mut left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["panic-003-1.log", "panic-004-1.log"]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn panic_hook_writes_report() {
        let dir = std::env::temp_dir().join(format!("skie-crash-hook-{}", std::process::id()));
        let dir2 = dir.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            write_report(&dir2, "0.0.0-test", info).unwrap();
        }));
        let _ = std::panic::catch_unwind(|| panic!("boom"));
        std::panic::set_hook(previous);
        let file = std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = std::fs::read_to_string(file).unwrap();
        assert!(text.contains("message: boom") && text.contains("skie 0.0.0-test"));
        std::fs::remove_dir_all(dir).ok();
    }
}
