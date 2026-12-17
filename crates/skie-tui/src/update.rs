//! Opt-in update check and self-update.
//!
//! - [`check`] asks GitHub's releases API whether a newer skie-tui exists.
//! - [`verify`] proves a download came from the release workflow (signed `SHA256SUMS.txt`).
//! - [`install`] decides whether this copy may replace itself and swaps the executable.
//! - [`Settings`] is the persisted opt-in (`~/.skie/tui.json`).
//!
//! Nothing here touches the network unless asked: at startup only when `check_updates` is on,
//! otherwise only when the user presses `U` or runs `skie-tui update`. Everything blocks, so the
//! TUI runs it on [`spawn_worker`]'s thread. Downloads use `curl`, so no TLS stack is linked.

pub mod check;
pub mod install;
pub mod verify;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::thread;

use serde::{Deserialize, Serialize};

pub use check::{Asset, UpdateInfo, check_for_update, compare_versions};

/// The version of this build.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

const CHECKSUMS: &str = "SHA256SUMS.txt";
const SIGNATURE: &str = "SHA256SUMS.txt.sig";

/// Why a check or an update did not go through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// `curl` is missing or a request failed (offline, rate-limited, ...).
    Request(String),
    /// The releases API answered with something that is not a release.
    Parse(String),
    /// This copy cannot replace itself, or the release has no archive for it.
    Unsupported(String),
    /// The download could not be proven to come from the release workflow.
    Verify(String),
    /// The verified executable could not be put in place.
    Install(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request(error) => write!(f, "update check failed: {error}"),
            Self::Parse(error) => write!(f, "unexpected release response: {error}"),
            Self::Unsupported(error) => write!(f, "cannot update this copy: {error}"),
            Self::Verify(error) => write!(f, "update rejected: {error}"),
            Self::Install(error) => write!(f, "update failed: {error}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// Persisted update preferences, `~/.skie/tui.json`. Everything is off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Ask GitHub once at startup whether a newer release exists. Installing always waits for
    /// the user to press `U` (or run `skie-tui update`).
    pub check_updates: bool,
}

impl Settings {
    /// `~/.skie/tui.json` (`%USERPROFILE%\.skie\tui.json` on Windows).
    pub fn path() -> PathBuf {
        ["HOME", "USERPROFILE"]
            .into_iter()
            .filter_map(std::env::var_os)
            .find(|home| !home.is_empty())
            .map_or_else(std::env::temp_dir, PathBuf::from)
            .join(".skie")
            .join("tui.json")
    }

    /// The saved settings with environment overrides applied (`SKIE_TUI_CHECK_UPDATES=1|0`).
    /// A missing or unreadable file means the defaults.
    #[must_use]
    pub fn load() -> Self {
        let mut settings = Self::load_from(&Self::path());
        if let Some(flag) = env_flag("SKIE_TUI_CHECK_UPDATES") {
            settings.check_updates = flag;
        }
        settings
    }

    /// The settings saved at `path`, or the defaults.
    #[must_use]
    pub fn load_from(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Saves to [`Settings::path`].
    ///
    /// # Errors
    ///
    /// When the settings file can't be written.
    pub fn save(self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    /// Saves to `path`, creating its folder.
    ///
    /// # Errors
    ///
    /// When the folder can't be created or the file can't be written.
    pub fn save_to(self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(&self).map_err(std::io::Error::other)?;
        fs::write(path, json)
    }
}

/// A boolean environment variable: `1/true/yes/on` or `0/false/no/off`, else unset.
fn env_flag(name: &str) -> Option<bool> {
    parse_flag(&std::env::var(name).ok()?)
}

fn parse_flag(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Whether, and where, this copy can install updates: the executable to replace, or why it
/// cannot. A build without a release signing key never installs anything.
///
/// # Errors
///
/// Why this copy can't install updates.
pub fn installable() -> Result<PathBuf, String> {
    if verify::public_key().is_none() {
        return Err("this build has no release signing key, so it only reports updates".to_owned());
    }
    install::replaceable_executable()
}

/// Downloads `info`'s archive for this platform, verifies it against the signed checksums,
/// and replaces `exe` with the executable inside.
///
/// # Errors
///
/// When this build has no signing key, the release lacks this platform's files, or downloading, verifying or replacing fails.
pub fn apply(info: &UpdateInfo, exe: &Path) -> Result<(), UpdateError> {
    let key = verify::public_key()
        .ok_or_else(|| UpdateError::Verify("this build has no release signing key".to_owned()))?;
    let archive_name = install::archive_name(&info.version, install::TARGET);
    let find = |name: &str| {
        info.assets
            .iter()
            .find(|asset| asset.name == name)
            .ok_or_else(|| (name.to_owned(), info.version.clone()))
    };
    let archive = find(&archive_name).map_err(|(name, version)| {
        UpdateError::Unsupported(format!("release {version} has no {name}"))
    })?;
    let (sums, signature) = find(CHECKSUMS)
        .and_then(|sums| Ok((sums, find(SIGNATURE)?)))
        .map_err(|(name, version)| {
            UpdateError::Verify(format!("release {version} has no {name}"))
        })?;

    let work = WorkDir::new()?;
    let sums_path = work.path().join(CHECKSUMS);
    let signature_path = work.path().join(SIGNATURE);
    download(&sums.browser_download_url, &sums_path)?;
    download(&signature.browser_download_url, &signature_path)?;
    let read = |path: &Path| {
        fs::read(path).map_err(|error| UpdateError::Request(format!("{}: {error}", path.display())))
    };
    let sums_text = read(&sums_path)?;
    verify::verify_checksums(&key, &sums_text, &read(&signature_path)?)?;
    let expected = verify::listed_hash(&String::from_utf8_lossy(&sums_text), &archive_name)
        .ok_or_else(|| UpdateError::Verify(format!("{archive_name} is not in {CHECKSUMS}")))?;

    let archive_path = work.path().join(&archive_name);
    download(&archive.browser_download_url, &archive_path)?;
    let actual = verify::sha256_file(&archive_path)
        .map_err(|error| UpdateError::Request(format!("{archive_name}: {error}")))?;
    if actual != expected {
        return Err(UpdateError::Verify(format!(
            "{archive_name} does not match its signed checksum"
        )));
    }

    let unpacked = work.path().join("unpacked");
    install::extract(&archive_path, &unpacked).map_err(UpdateError::Install)?;
    let binary = unpacked.join(install::binary_in_archive(&info.version, install::TARGET));
    if !fs::symlink_metadata(&binary).is_ok_and(|meta| meta.is_file()) {
        return Err(UpdateError::Install(format!(
            "{archive_name} does not contain {}",
            install::binary_in_archive(&info.version, install::TARGET).display()
        )));
    }
    install::replace_executable(exe, &binary)
        .map_err(|error| UpdateError::Install(format!("cannot replace {}: {error}", exe.display())))
}

/// Downloads `url` to `to` with `curl`.
fn download(url: &str, to: &Path) -> Result<(), UpdateError> {
    let output = check::curl()
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--max-time", "900", "--retry", "2", "--output"])
        .arg(to)
        .arg(url)
        .output()
        .map_err(|error| UpdateError::Request(format!("cannot run curl: {error}")))?;
    check::succeeded(&output)
}

/// A private scratch folder for one update, removed when dropped.
#[derive(Debug)]
struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> Result<Self, UpdateError> {
        let path = std::env::temp_dir().join(format!("skie-tui-update-{}", std::process::id()));
        drop(fs::remove_dir_all(&path));
        fs::create_dir_all(&path).map_err(|error| {
            UpdateError::Install(format!("cannot create {}: {error}", path.display()))
        })?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

/// What the TUI asks the update thread to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateRequest {
    /// Ask GitHub for the latest release. `explicit` when the user asked (and wants an answer
    /// either way); otherwise the startup check, which stays quiet unless it finds something.
    Check {
        /// Whether the user asked for it.
        explicit: bool,
    },
    /// Download, verify and install this release.
    Install(UpdateInfo),
}

/// A newer release and whether this copy can install it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    /// The release.
    pub info: UpdateInfo,
    /// Why this copy cannot install it itself, if it cannot.
    pub refusal: Option<String>,
}

/// What the update thread reports back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateReport {
    /// The outcome of an [`UpdateRequest::Check`].
    Checked {
        /// Whether the user asked for it.
        explicit: bool,
        /// A newer release, none, or why the check failed.
        result: Result<Option<Available>, String>,
    },
    /// The outcome of an [`UpdateRequest::Install`]: the version now installed, or the error.
    Installed(Result<String, String>),
}

/// Starts the update thread: it handles each request in turn and reports through `send`
/// until `send` returns `false` or the returned sender is dropped.
pub fn spawn_worker(send: impl Fn(UpdateReport) -> bool + Send + 'static) -> Sender<UpdateRequest> {
    let (requests, inbox) = mpsc::channel();
    thread::spawn(move || {
        for request in inbox {
            if !send(handle(request)) {
                return;
            }
        }
    });
    requests
}

fn handle(request: UpdateRequest) -> UpdateReport {
    match request {
        UpdateRequest::Check { explicit } => UpdateReport::Checked {
            explicit,
            result: check_for_update(CURRENT_VERSION)
                .map(|found| {
                    found.map(|info| Available {
                        info,
                        refusal: installable().err(),
                    })
                })
                .map_err(|error| error.to_string()),
        },
        UpdateRequest::Install(info) => UpdateReport::Installed(
            installable()
                .map_err(|reason| UpdateError::Unsupported(reason).to_string())
                .and_then(|exe| apply(&info, &exe).map_err(|error| error.to_string()))
                .map(|()| info.version),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_to_off_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/tui.json");
        assert_eq!(Settings::load_from(&path), Settings::default());
        assert!(!Settings::default().check_updates, "opt-in");
        let on = Settings {
            check_updates: true,
        };
        on.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), on);
        fs::write(&path, b"{ not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        fs::write(&path, b"{\"unknown\": 1}").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
    }

    #[test]
    fn flags_read_like_people_write_them() {
        assert_eq!(parse_flag("1"), Some(true));
        assert_eq!(parse_flag(" ON "), Some(true));
        assert_eq!(parse_flag("no"), Some(false));
        assert_eq!(parse_flag("maybe"), None);
    }

    #[test]
    fn a_release_without_this_platforms_archive_is_not_installed() {
        if verify::public_key().is_none() {
            // Without a key nothing gets as far as looking at the assets.
            let info = UpdateInfo {
                version: "9.0.0".to_owned(),
                url: String::new(),
                assets: Vec::new(),
            };
            assert!(matches!(
                apply(&info, Path::new("/nonexistent")),
                Err(UpdateError::Verify(_))
            ));
            assert!(installable().unwrap_err().contains("signing key"));
            return;
        }
        let info = UpdateInfo {
            version: "9.0.0".to_owned(),
            url: String::new(),
            assets: vec![Asset {
                name: CHECKSUMS.to_owned(),
                browser_download_url: "https://example.test/sums".to_owned(),
            }],
        };
        assert!(matches!(
            apply(&info, Path::new("/nonexistent")),
            Err(UpdateError::Unsupported(_))
        ));
    }
}
