//! Asking GitHub's releases API whether a newer skie-tui exists.
//!
//! The check is one `GET https://api.github.com/repos/<repo>/releases/latest`, made by running
//! `curl` (present on macOS, mainstream Linux and Windows 10+), so no TLS stack is linked.

use std::cmp::Ordering;
use std::process::{Command, Output};

use serde::Deserialize;

use super::UpdateError;

/// Repository whose releases are checked. `SKIE_TUI_UPDATE_REPO=owner/name` overrides it.
pub const DEFAULT_REPO: &str = "Gepsonka/skie-tui";

/// A release newer than the running version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Its version, without a leading `v`.
    pub version: String,
    /// The release page, for people.
    pub url: String,
    /// The files attached to it: archives, `SHA256SUMS.txt` and its signature.
    pub assets: Vec<Asset>,
}

/// One file attached to a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    /// The file name.
    pub name: String,
    /// Where to download it.
    pub browser_download_url: String,
}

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

/// The repository to check: `SKIE_TUI_UPDATE_REPO`, else [`DEFAULT_REPO`].
#[must_use]
pub fn repo() -> String {
    std::env::var("SKIE_TUI_UPDATE_REPO")
        .ok()
        .filter(|repo| !repo.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_owned())
}

/// Asks GitHub whether a release newer than `current` exists. Blocks for up to ten seconds.
///
/// # Errors
///
/// When `curl` can't reach GitHub or the response isn't a release.
pub fn check_for_update(current: &str) -> Result<Option<UpdateInfo>, UpdateError> {
    let repo = repo();
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let output = curl()
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--max-time", "10"])
        .args(["--header", "Accept: application/vnd.github+json"])
        .args(["--header", "User-Agent: skie-tui-update-check"])
        .arg(&url)
        .output()
        .map_err(|error| UpdateError::Request(format!("cannot run curl: {error}")))?;
    // GitHub answers 404 for a repository without a published release.
    if String::from_utf8_lossy(&output.stderr).contains(" 404") {
        return Err(UpdateError::Request(format!(
            "{repo} has no published release yet"
        )));
    }
    succeeded(&output)?;
    newer_release(&output.stdout, current)
}

/// A `curl` command that never opens a console window on Windows.
pub(super) fn curl() -> Command {
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "only Windows adjusts the command")
    )]
    let mut curl = Command::new("curl");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// `CREATE_NO_WINDOW`.
        const NO_WINDOW: u32 = 0x0800_0000;
        curl.creation_flags(NO_WINDOW);
    }
    curl
}

/// `Ok` if `curl` succeeded, else its error message.
pub(super) fn succeeded(output: &Output) -> Result<(), UpdateError> {
    if output.status.success() {
        Ok(())
    } else {
        Err(UpdateError::Request(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

/// Pure half of [`check_for_update`]: whether a releases API body announces a newer version.
/// Drafts and prereleases never count.
///
/// # Errors
///
/// When `body` isn't a releases API response.
pub fn newer_release(body: &[u8], current: &str) -> Result<Option<UpdateInfo>, UpdateError> {
    let release: Release =
        serde_json::from_slice(body).map_err(|error| UpdateError::Parse(error.to_string()))?;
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

/// Compares dotted numeric versions (`1.2.10` > `1.2.9`).
///
/// A pre-release suffix (`-rc.1`) sorts before the plain release, build metadata (`+abc`) is
/// ignored, and a component that is not a number counts as 0.
#[must_use]
pub fn compare_versions(left: &str, right: &str) -> Ordering {
    let (left_numbers, left_pre) = split_version(left);
    let (right_numbers, right_pre) = split_version(right);
    let len = left_numbers.len().max(right_numbers.len());
    for index in 0..len {
        let ours = left_numbers.get(index).copied().unwrap_or(0);
        let theirs = right_numbers.get(index).copied().unwrap_or(0);
        match ours.cmp(&theirs) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    // Same numbers: a pre-release is older than the release.
    right_pre.cmp(&left_pre)
}

fn split_version(version: &str) -> (Vec<u64>, bool) {
    let version = version.trim().trim_start_matches('v');
    let version = version.split('+').next().unwrap_or(version);
    let (core, pre) = version
        .split_once('-')
        .map_or((version, false), |(core, _)| (core, true));
    let numbers = core
        .split('.')
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect();
    (numbers, pre)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically() {
        assert_eq!(compare_versions("0.2.0", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("v1.2.10", "1.2.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions("1.0.0-rc.1", "1.0.0"), Ordering::Less);
        assert_eq!(compare_versions("1.0.0", "1.0.0-rc.1"), Ordering::Greater);
        assert_eq!(compare_versions("0.1.0", "0.1.0+build5"), Ordering::Equal);
        assert_eq!(compare_versions("0.9.0", "0.10.0"), Ordering::Less);
    }

    #[test]
    fn a_newer_release_is_reported_with_its_assets() {
        let body = br#"{"tag_name":"v0.2.0","html_url":"https://example.test/v0.2.0",
            "assets":[{"name":"SHA256SUMS.txt","browser_download_url":"https://example.test/s"}]}"#;
        let info = newer_release(body, "0.1.0").unwrap().unwrap();
        assert_eq!(info.version, "0.2.0");
        assert_eq!(info.url, "https://example.test/v0.2.0");
        assert_eq!(info.assets.len(), 1);
        assert_eq!(info.assets[0].name, "SHA256SUMS.txt");
        assert_eq!(newer_release(body, "0.2.0").unwrap(), None, "same version");
        assert_eq!(newer_release(body, "0.3.0").unwrap(), None, "older release");
    }

    #[test]
    fn drafts_and_prereleases_are_ignored() {
        let pre = br#"{"tag_name":"v9.0.0","html_url":"u","prerelease":true}"#;
        assert_eq!(newer_release(pre, "0.1.0").unwrap(), None);
        let draft = br#"{"tag_name":"v9.0.0","html_url":"u","draft":true}"#;
        assert_eq!(newer_release(draft, "0.1.0").unwrap(), None);
    }

    #[test]
    fn an_error_body_is_a_parse_error() {
        assert!(matches!(
            newer_release(br#"{"message":"Not Found"}"#, "0.1.0"),
            Err(UpdateError::Parse(_))
        ));
    }
}
