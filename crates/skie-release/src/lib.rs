//! Release plumbing that is not UI: the opt-in update checker, automatic updates, local crash
//! logs, and the small privacy preferences file that gates them.
//!
//! Nothing here talks to the network or sends data unless the user opted in, and nothing is
//! installed unless automatic updates are on and the download carries a valid signature from
//! the release key (see [`autoupdate`]).

pub mod autoupdate;
pub mod crash;
pub mod prefs;
pub mod update;

pub use prefs::Prefs;
pub use update::{Asset, UpdateInfo, check_for_update};

/// Directory for Skie's own state (`~/.skie`), shared with the extension host.
pub fn data_dir() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
    home.join(".skie")
}
