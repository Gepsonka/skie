//! Replacing the running executable with a verified new one.
//!
//! Only a copy the user put somewhere themselves (a release archive unpacked into
//! `~/.local/bin`, say) replaces itself. A copy that a package manager or `cargo install`
//! manages is left to that tool, since replacing it would leave the tool's records wrong, and a
//! copy in a folder the user cannot write to cannot be replaced at all. Either way the reason is
//! shown.
//!
//! Unix renames the new file over the old one, which is atomic and fine while the old one runs.
//! Windows cannot replace a running `.exe`, but can rename it: the old one moves aside to
//! `skie-tui.exe.old`, the new one takes its name, and the next start deletes the `.old` file.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The target triple this binary was built for (from `build.rs`), which names its release
/// archive.
pub const TARGET: &str = env!("SKIE_TUI_TARGET");

/// The release archive for `version` on `target`: `skie-tui-<version>-<target>.tar.gz`, or
/// `.zip` on Windows.
#[must_use]
pub fn archive_name(version: &str, target: &str) -> String {
    let extension = if target.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("skie-tui-{version}-{target}.{extension}")
}

/// Where the executable sits inside that archive.
#[must_use]
pub fn binary_in_archive(version: &str, target: &str) -> PathBuf {
    let binary = if target.contains("windows") {
        "skie-tui.exe"
    } else {
        "skie-tui"
    };
    Path::new(&format!("skie-tui-{version}-{target}")).join(binary)
}

/// The running executable, if it may replace itself; otherwise why not.
///
/// # Errors
///
/// Why not: the executable can't be located, a package manager owns it, or its folder isn't writable.
pub fn replaceable_executable() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .map_err(|error| format!("cannot locate the running executable: {error}"))?;
    let owner = if cfg!(target_os = "linux") {
        package_owner(&exe)
    } else {
        None
    };
    if let Some(reason) = managed_by(&exe, owner) {
        return Err(reason);
    }
    check_writable(&exe)?;
    Ok(exe)
}

/// Which tool manages the executable at `exe`, if any, as the reason to leave it alone. `owner`
/// is the system package manager that claims the file. Pure: decided from the path alone.
#[must_use]
pub fn managed_by(exe: &Path, owner: Option<&str>) -> Option<String> {
    if let Some(manager) = owner {
        return Some(format!(
            "it was installed by {manager}; update it with {manager}"
        ));
    }
    let path = exe
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let known = [
        ("/nix/store/", "Nix"),
        ("/cellar/", "Homebrew"),
        ("/homebrew/", "Homebrew"),
        ("/linuxbrew/", "Homebrew"),
        ("/snap/", "snap"),
        ("/scoop/", "Scoop"),
        ("/winget/packages/", "winget"),
        ("/chocolatey/", "Chocolatey"),
    ];
    if let Some((_, manager)) = known.iter().find(|(part, _)| path.contains(part)) {
        return Some(format!(
            "it was installed by {manager}; update it with {manager}"
        ));
    }
    if path.contains("/.cargo/bin/") {
        return Some(
            "it was installed by cargo install; run cargo install again to update it".to_owned(),
        );
    }
    if path.contains("/target/debug/") || path.contains("/target/release/") {
        return Some("this is a development build; build a new one instead".to_owned());
    }
    None
}

/// Asks dpkg, rpm and pacman in turn whether they installed `exe`.
fn package_owner(exe: &Path) -> Option<&'static str> {
    let owns = |program: &str, flag: &str| {
        Command::new(program)
            .arg(flag)
            .arg(exe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    [("dpkg", "-S"), ("rpm", "-qf"), ("pacman", "-Qo")]
        .into_iter()
        .find(|(program, flag)| owns(program, flag))
        .map(|(program, _)| program)
}

/// `Ok` if `exe` and its folder can be written, so the file can be swapped.
///
/// # Errors
///
/// Why not, when `exe` or its folder is read-only or can't be inspected.
pub fn check_writable(exe: &Path) -> Result<(), String> {
    let dir = exe
        .parent()
        .ok_or_else(|| format!("{} has no parent folder", exe.display()))?;
    let readonly = fs::metadata(exe)
        .map_err(|error| format!("cannot read {}: {error}", exe.display()))?
        .permissions()
        .readonly();
    if readonly {
        return Err(format!("{} is read-only", exe.display()));
    }
    let probe = dir.join(format!(".skie-tui-write-test-{}", std::process::id()));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .map_err(|error| format!("{} is not writable ({error})", dir.display()))?;
    drop(fs::remove_file(&probe));
    Ok(())
}

/// Unpacks `archive` into `into` with the system `tar` (GNU tar on Linux, bsdtar on macOS and on
/// Windows 10+, where it also reads `.zip`).
///
/// # Errors
///
/// When `into` can't be created or `tar` fails.
pub fn extract(archive: &Path, into: &Path) -> Result<(), String> {
    fs::create_dir_all(into)
        .map_err(|error| format!("cannot create {}: {error}", into.display()))?;
    let output = tar()
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run tar: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "cannot unpack {}: {}",
            archive.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// The system `tar`. On Windows the one in System32, so a GNU tar from Git for Windows (which
/// cannot read `.zip`) earlier on `PATH` is not picked up.
fn tar() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// `CREATE_NO_WINDOW`.
        const NO_WINDOW: u32 = 0x0800_0000;
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut tar = Command::new(Path::new(&root).join("System32").join("tar.exe"));
        tar.creation_flags(NO_WINDOW);
        tar
    }
    #[cfg(not(windows))]
    {
        Command::new("tar")
    }
}

/// `exe` with `suffix` appended to its file name.
fn sibling(exe: &Path, prefix: &str, suffix: &str) -> PathBuf {
    let mut name = OsString::from(prefix);
    name.push(exe.file_name().unwrap_or_else(|| "skie-tui".as_ref()));
    name.push(suffix);
    exe.with_file_name(name)
}

/// Where Windows moves the running executable aside: `skie-tui.exe.old`.
#[must_use]
pub fn old_path(exe: &Path) -> PathBuf {
    sibling(exe, "", ".old")
}

/// Replaces `exe` with a copy of `new`, using the strategy of the platform this runs on.
///
/// # Errors
///
/// When the copy can't be staged next to `exe` or swapped into its place.
pub fn replace_executable(exe: &Path, new: &Path) -> io::Result<()> {
    let staged = stage(exe, new)?;
    let result = if cfg!(windows) {
        swap_by_moving_aside(exe, &staged)
    } else {
        fs::rename(&staged, exe)
    };
    if result.is_err() {
        drop(fs::remove_file(&staged));
    }
    result
}

/// Copies `new` next to `exe` (same folder, so the final rename stays on one filesystem) with
/// `exe`'s permissions, and returns the copy.
fn stage(exe: &Path, new: &Path) -> io::Result<PathBuf> {
    let staged = sibling(exe, ".", &format!(".new-{}", std::process::id()));
    fs::copy(new, &staged)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(exe).map_or(0o755, |meta| meta.permissions().mode() & 0o7777);
        fs::set_permissions(&staged, fs::Permissions::from_mode(mode | 0o500))?;
    }
    Ok(staged)
}

/// The Windows way: a running `.exe` cannot be overwritten or deleted, but it can be renamed.
/// Moves `exe` aside to [`old_path`], then `staged` into its place; if that fails, the old file
/// is moved back.
///
/// # Errors
///
/// When either rename fails; the old file is moved back first.
pub fn swap_by_moving_aside(exe: &Path, staged: &Path) -> io::Result<()> {
    let old = old_path(exe);
    if old.exists() {
        fs::remove_file(&old)?;
    }
    fs::rename(exe, &old)?;
    if let Err(error) = fs::rename(staged, exe) {
        drop(fs::rename(&old, exe));
        return Err(error);
    }
    Ok(())
}

/// Deletes the `.old` executable a previous update on Windows left behind. Harmless elsewhere.
pub fn remove_old_executable() {
    if let Ok(exe) = std::env::current_exe() {
        let old = old_path(&exe);
        if old.is_file() {
            drop(fs::remove_file(old));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The targets `.github/workflows/release.yml` ships an archive for.
    const RELEASE_TARGETS: [&str; 5] = [
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
        "x86_64-pc-windows-msvc",
    ];

    #[test]
    fn the_release_workflow_builds_every_release_target() {
        let workflow =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/release.yml");
        let text = fs::read_to_string(&workflow).unwrap();
        for target in RELEASE_TARGETS {
            assert!(
                text.lines()
                    .any(|line| line.trim() == format!("- target: {target}")),
                "{} has no skie-tui build for {target}",
                workflow.display()
            );
        }
    }

    /// Run by the release workflow's `tui-archives` job on the archives it just built:
    /// `SKIE_TUI_RELEASE_DIR` holds exactly the archives [`archive_name`] expects, and each one
    /// holds the executable at [`binary_in_archive`].
    #[test]
    #[ignore = "needs the release archives in SKIE_TUI_RELEASE_DIR"]
    fn the_release_ships_what_the_self_update_downloads() {
        let dir = PathBuf::from(std::env::var_os("SKIE_TUI_RELEASE_DIR").unwrap());
        let version = super::super::CURRENT_VERSION;
        let mut found: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        found.sort();
        let mut expected: Vec<String> = RELEASE_TARGETS
            .iter()
            .map(|target| archive_name(version, target))
            .collect();
        expected.sort();
        assert_eq!(found, expected, "the archives in {}", dir.display());

        let unpacked = tempfile::tempdir().unwrap();
        for target in RELEASE_TARGETS {
            let archive = dir.join(archive_name(version, target));
            let binary = binary_in_archive(version, target);
            if target.contains("windows") {
                // GNU tar cannot read .zip; the Windows job unpacks it with Windows' own tar.
                // Here, check that the zip names the executable at the right path.
                let needle = binary.to_string_lossy().replace('\\', "/");
                let bytes = fs::read(&archive).unwrap();
                assert!(
                    bytes
                        .windows(needle.len())
                        .any(|window| window == needle.as_bytes()),
                    "{} has no {needle}",
                    archive.display()
                );
            } else {
                let into = unpacked.path().join(target);
                extract(&archive, &into).unwrap();
                assert!(
                    into.join(&binary).is_file(),
                    "{} has no {}",
                    archive.display(),
                    binary.display()
                );
            }
        }
    }

    #[test]
    fn archives_are_named_after_the_version_and_target() {
        assert_eq!(
            archive_name("0.2.0", "x86_64-unknown-linux-gnu"),
            "skie-tui-0.2.0-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            archive_name("0.2.0", "aarch64-apple-darwin"),
            "skie-tui-0.2.0-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            archive_name("0.2.0", "x86_64-pc-windows-msvc"),
            "skie-tui-0.2.0-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(
            binary_in_archive("0.2.0", "x86_64-pc-windows-msvc"),
            Path::new("skie-tui-0.2.0-x86_64-pc-windows-msvc").join("skie-tui.exe")
        );
        assert_eq!(
            binary_in_archive("0.2.0", "aarch64-unknown-linux-gnu"),
            Path::new("skie-tui-0.2.0-aarch64-unknown-linux-gnu").join("skie-tui")
        );
        assert!(!TARGET.is_empty(), "build.rs sets the target");
    }

    #[test]
    fn managed_copies_are_left_to_their_manager() {
        let refused = |path: &str| managed_by(Path::new(path), None);
        assert!(
            managed_by(Path::new("/usr/bin/skie-tui"), Some("dpkg"))
                .unwrap()
                .contains("dpkg")
        );
        assert!(
            refused("/nix/store/abc-skie-tui/bin/skie-tui")
                .unwrap()
                .contains("Nix")
        );
        assert!(
            refused("/opt/homebrew/Cellar/skie-tui/0.1.0/bin/skie-tui")
                .unwrap()
                .contains("Homebrew")
        );
        assert!(
            refused("/home/me/.cargo/bin/skie-tui")
                .unwrap()
                .contains("cargo install")
        );
        assert!(
            refused(r"C:\Users\me\scoop\apps\skie-tui\current\skie-tui.exe")
                .unwrap()
                .contains("Scoop")
        );
        assert!(
            refused("/home/me/src/skie-tui/target/release/skie-tui")
                .unwrap()
                .contains("development build")
        );
        assert_eq!(refused("/home/me/.local/bin/skie-tui"), None);
        assert_eq!(refused(r"C:\Tools\skie-tui.exe"), None);
    }

    #[test]
    fn a_read_only_executable_or_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("skie-tui");
        fs::write(&exe, b"old").unwrap();
        assert_eq!(check_writable(&exe), Ok(()));
        assert!(
            fs::read_dir(dir.path()).unwrap().count() == 1,
            "the probe file is removed"
        );
        let mut permissions = fs::metadata(&exe).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&exe, permissions).unwrap();
        assert!(check_writable(&exe).unwrap_err().contains("read-only"));
        assert!(check_writable(&dir.path().join("missing")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn unix_renames_the_new_file_over_the_old_one_and_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (exe, new) = (dir.path().join("skie-tui"), dir.path().join("download"));
        fs::write(&exe, b"old").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o750)).unwrap();
        fs::write(&new, b"new").unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o600)).unwrap();
        replace_executable(&exe, &new).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o750
        );
        let left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "no staged file is left behind: {left:?}");
    }

    #[test]
    fn the_windows_swap_moves_the_old_file_aside_and_can_retry() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("skie-tui.exe");
        let staged = dir.path().join(".skie-tui.exe.new");
        fs::write(&exe, b"old").unwrap();
        fs::write(&staged, b"new").unwrap();
        swap_by_moving_aside(&exe, &staged).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        assert_eq!(old_path(&exe), dir.path().join("skie-tui.exe.old"));
        assert_eq!(fs::read(old_path(&exe)).unwrap(), b"old");
        assert!(!staged.exists());

        // A second update replaces the stale `.old` left by the first.
        fs::write(&staged, b"newer").unwrap();
        swap_by_moving_aside(&exe, &staged).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"newer");
        assert_eq!(fs::read(old_path(&exe)).unwrap(), b"new");
    }

    #[test]
    fn a_failed_windows_swap_puts_the_old_file_back() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("skie-tui.exe");
        fs::write(&exe, b"old").unwrap();
        let missing = dir.path().join("not-there");
        assert!(swap_by_moving_aside(&exe, &missing).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"old");
        assert!(!old_path(&exe).exists());
    }

    #[cfg(unix)]
    #[test]
    fn release_archives_are_unpacked_with_tar() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir
            .path()
            .join("src/skie-tui-0.2.0-x86_64-unknown-linux-gnu");
        fs::create_dir_all(&top).unwrap();
        fs::write(top.join("skie-tui"), b"binary").unwrap();
        let archive = dir.path().join("release.tar.gz");
        let packed = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.path().join("src"))
            .arg("skie-tui-0.2.0-x86_64-unknown-linux-gnu")
            .status()
            .unwrap();
        assert!(packed.success(), "tar packs the fixture");
        let out = dir.path().join("out");
        extract(&archive, &out).unwrap();
        let binary = out.join(binary_in_archive("0.2.0", "x86_64-unknown-linux-gnu"));
        assert_eq!(fs::read(binary).unwrap(), b"binary");
        assert!(extract(&dir.path().join("missing.tar.gz"), &out).is_err());
    }
}
