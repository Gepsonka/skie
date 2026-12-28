//! Opt-in update check against the GitHub releases API.
//!
//! The check is a single `GET https://api.github.com/repos/<repo>/releases/latest`, performed by
//! shelling out to `curl` (present on macOS, every mainstream Linux, and Windows 10+), which
//! avoids bundling a TLS stack just for one request. The result drives a notice in the UI and,
//! when automatic updates are on, [`crate::autoupdate`], which downloads and installs it.

use std::{cmp::Ordering, process::Command, sync::OnceLock};

use serde::Deserialize;

/// Repository the releases API is queried for. Override with `SKIE_UPDATE_REPO=owner/name`.
pub const DEFAULT_REPO: &str = "Gepsonka/skie";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Version of the newer release, without a leading `v`.
    pub version: String,
    /// Human-facing release page.
    pub url: String,
    /// Files attached to the release (installers, `SHA256SUMS.txt` and its signature).
    pub assets: Vec<Asset>,
}

/// One file attached to a release.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// `curl` missing or the request failed (offline, rate-limited, ...).
    Request(String),
    /// The response was not a release object.
    Parse(String),
    /// This installation cannot be updated automatically (or the release lacks its installer).
    Unsupported(String),
    /// The download could not be proven to come from the release workflow.
    Verify(String),
    /// The verified installer could not be applied.
    Install(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Request(e) => write!(f, "update check failed: {e}"),
            Self::Parse(e) => write!(f, "unexpected release response: {e}"),
            Self::Unsupported(e) => write!(f, "cannot update automatically: {e}"),
            Self::Verify(e) => write!(f, "update rejected: {e}"),
            Self::Install(e) => write!(f, "update failed: {e}"),
        }
    }
}

impl std::error::Error for UpdateError {}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

/// Asks GitHub whether a release newer than `current` (e.g. `env!("CARGO_PKG_VERSION")`) exists.
/// Blocking: call it from a background thread/executor.
///
/// # Errors
///
/// [`UpdateError::Request`] if `curl` cannot be run or the request fails (network error,
/// timeout, or an HTTP error status); [`UpdateError::Parse`] if the response is not a release.
pub fn check_for_update(current: &str) -> Result<Option<UpdateInfo>, UpdateError> {
    let repo = std::env::var("SKIE_UPDATE_REPO").unwrap_or_else(|_| DEFAULT_REPO.to_owned());
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let output = curl()
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--location",
            "--max-time",
            "10",
            "--header",
            "Accept: application/vnd.github+json",
            "--header",
            "User-Agent: skie-update-check",
            &url,
        ])
        .output()
        .map_err(|e| UpdateError::Request(e.to_string()))?;
    if !output.status.success() {
        return Err(UpdateError::Request(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    newer_release(&output.stdout, current)
}

static PREPARE: OnceLock<fn(&mut Command)> = OnceLock::new();

/// Has every download prepared by `prepare`, which gives it the user's proxy. Only the first call
/// counts.
pub fn prepare_downloads(prepare: fn(&mut Command)) {
    PREPARE.get_or_init(|| prepare);
}

/// A `curl` command that uses the proxy and never opens a console window on Windows.
pub(crate) fn curl() -> Command {
    let mut curl = Command::new("curl");
    #[cfg(windows)]
    {
        // Skie has no console in release builds; do not let curl open one.
        use std::os::windows::process::CommandExt as _;
        curl.creation_flags(0x0800_0000);
    }
    if let Some(prepare) = PREPARE.get() {
        prepare(&mut curl);
    }
    curl
}

/// Pure half of the check: decide from a releases API body whether it announces a newer version.
///
/// # Errors
///
/// [`UpdateError::Parse`] if `body` is not a GitHub release JSON object.
pub fn newer_release(body: &[u8], current: &str) -> Result<Option<UpdateInfo>, UpdateError> {
    let release: Release =
        serde_json::from_slice(body).map_err(|e| UpdateError::Parse(e.to_string()))?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let version = release.tag_name.trim_start_matches('v').to_owned();
    Ok(
        (compare_versions(&version, current) == Ordering::Greater).then_some(UpdateInfo {
            version,
            url: release.html_url,
            assets: release.assets,
        }),
    )
}

/// Compares dotted numeric versions (`1.2.10 > 1.2.9`); a pre-release suffix (`-rc1`) sorts
/// before the plain release, and non-numeric components count as 0.
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    fn split(v: &str) -> (Vec<u64>, bool) {
        let v = v.trim().trim_start_matches('v');
        let v = v.split('+').next().unwrap_or(v);
        let (core, pre) = match v.split_once('-') {
            Some((core, _)) => (core, true),
            None => (v, false),
        };
        let nums = core
            .split('.')
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect();
        (nums, pre)
    }
    let (an, apre) = split(a);
    let (bn, bpre) = split(b);
    let len = an.len().max(bn.len());
    for i in 0..len {
        let (x, y) = (
            an.get(i).copied().unwrap_or(0),
            bn.get(i).copied().unwrap_or(0),
        );
        match x.cmp(&y) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    // Same numbers: a pre-release is older than the release.
    bpre.cmp(&apre)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering() {
        assert_eq!(compare_versions("0.2.0", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("v1.2.10", "1.2.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0.0-rc1", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("0.1.0", "0.1.0+build5"), Ordering::Equal);
    }

    #[test]
    fn detects_newer_release() {
        let body = br#"{"tag_name":"v0.2.0","html_url":"https://example.test/r/v0.2.0","draft":false,"prerelease":false}"#;
        let info = newer_release(body, "0.1.0").unwrap().unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.url, "https://example.test/r/v0.2.0");
        assert_eq!(newer_release(body, "0.2.0").unwrap(), None);
        assert_eq!(newer_release(body, "0.3.0").unwrap(), None);
    }

    #[test]
    fn keeps_the_release_assets() {
        let body = br#"{"tag_name":"v0.2.0","html_url":"u","assets":[
            {"name":"SHA256SUMS.txt","browser_download_url":"https://example.test/SHA256SUMS.txt"}]}"#;
        let info = newer_release(body, "0.1.0").unwrap().unwrap();
        assert_eq!(info.assets.len(), 1);
        assert_eq!(info.assets[0].name, "SHA256SUMS.txt");
    }

    #[test]
    fn ignores_drafts_and_prereleases() {
        let pre = br#"{"tag_name":"v9.0.0","html_url":"u","prerelease":true}"#;
        assert_eq!(newer_release(pre, "0.1.0").unwrap(), None);
        let draft = br#"{"tag_name":"v9.0.0","html_url":"u","draft":true}"#;
        assert_eq!(newer_release(draft, "0.1.0").unwrap(), None);
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(
            newer_release(b"{\"message\":\"Not Found\"}", "0.1.0"),
            Err(UpdateError::Parse(_))
        ));
    }
}
