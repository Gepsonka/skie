//! Release plumbing that is not UI: the opt-in update checker, local crash logs, and the
//! small privacy preferences file that gates both.
//!
//! Nothing here talks to the network or sends data unless the user opted in, and nothing ever
//! installs anything: the update checker only reports that a newer release exists.

pub mod crash;
pub mod prefs;
pub mod update;

pub use prefs::Prefs;
pub use update::{UpdateInfo, check_for_update};

/// Directory for Skie's own state (`~/.skie`), shared with the extension host.
pub fn data_dir() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".skie")
}
