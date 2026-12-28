//! Automatic updates: find the installer that matches how this copy of Skie was installed,
//! download it, prove it came from the release workflow, install it and start the new version.
//!
//! Trust: the release workflow signs `SHA256SUMS.txt` with an Ed25519 key
//! (`SHA256SUMS.txt.sig`, base64 of the raw 64-byte signature). The matching public key is
//! compiled in from `update-key.pub`. An update is installed only if that signature verifies and
//! the downloaded installer's SHA-256 is the one listed. With no public key compiled in, nothing
//! is ever installed (the update notice still works).
//!
//! | Installed as | Detected by | Installer | How it is installed |
//! | --- | --- | --- | --- |
//! | macOS `Skie.app` | executable inside `*.app/Contents/MacOS` | `.dmg` | swap the bundle in place |
//! | Windows MSI | executable under `Program Files\Skie` | `.msi` | `msiexec` after Skie exits (UAC prompt) |
//! | `AppImage` | `$APPIMAGE` | `.AppImage` | replace the file |
//! | Debian package | `dpkg -S` owns the executable | `.deb` | `pkexec dpkg -i` (password prompt) |
//! | RPM package | `rpm -qf` owns the executable | `.rpm` | `pkexec rpm -U` (password prompt) |
//!
//! Anything else (`cargo run`, a copied binary) is [`InstallKind::Unmanaged`]: never touched.
//!
//! Everything here blocks; run it on a background thread. Downloads use `curl`, like the update
//! check, so no TLS stack is linked.

use std::{
    fmt::Write as _,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    process::Command,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

use crate::update::{Asset, UpdateError, UpdateInfo};

/// The release signing public key: base64 of the 32 raw Ed25519 key bytes. Lines starting with
/// `#` are comments. See packaging/README.md ("Automatic updates") for how to create the key.
const PUBLIC_KEY_FILE: &str = include_str!("../update-key.pub");

const CHECKSUMS: &str = "SHA256SUMS.txt";
const SIGNATURE: &str = "SHA256SUMS.txt.sig";

/// How this copy of Skie was installed, which decides the installer and how it is applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// A macOS app bundle (the path of `Skie.app`).
    MacBundle(PathBuf),
    /// Installed by the Windows MSI.
    Msi,
    /// An `AppImage` (the path of the `.AppImage` file).
    AppImage(PathBuf),
    /// Installed from the `.deb` package.
    Deb,
    /// Installed from the `.rpm` package.
    Rpm,
    /// Not installed by any of Skie's installers; updates are never applied. The text says why.
    Unmanaged(String),
}

impl InstallKind {
    /// Whether an update can be installed automatically for this kind of installation.
    #[must_use]
    pub const fn is_managed(&self) -> bool {
        !matches!(self, Self::Unmanaged(_))
    }

    /// Whether installing needs no prompt (no administrator password, no UAC).
    #[must_use]
    pub const fn installs_silently(&self) -> bool {
        matches!(self, Self::MacBundle(_) | Self::AppImage(_))
    }
}

/// Which system package manager, if any, owns a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageOwner {
    Dpkg,
    Rpm,
}

/// Works out how the running copy of Skie was installed.
pub fn detect() -> InstallKind {
    let exe = match std::env::current_exe().and_then(|p| p.canonicalize()) {
        Ok(exe) => exe,
        Err(e) => return InstallKind::Unmanaged(format!("cannot locate the executable: {e}")),
    };
    let appimage = std::env::var_os("APPIMAGE").map(PathBuf::from);
    let owner = if cfg!(target_os = "linux") {
        package_owner(&exe)
    } else {
        None
    };
    classify(std::env::consts::OS, &exe, appimage.as_deref(), owner)
}

/// Pure half of [`detect`].
#[must_use]
pub fn classify(
    os: &str,
    exe: &Path,
    appimage: Option<&Path>,
    owner: Option<PackageOwner>,
) -> InstallKind {
    match os {
        "macos" => exe
            .ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .map_or_else(
                || InstallKind::Unmanaged("not running from an app bundle".into()),
                |bundle| InstallKind::MacBundle(bundle.to_path_buf()),
            ),
        "windows" => {
            let lower = exe.to_string_lossy().to_ascii_lowercase();
            if lower.contains("\\program files\\skie\\") {
                InstallKind::Msi
            } else {
                InstallKind::Unmanaged("not installed by the Skie MSI".into())
            }
        }
        "linux" => match (appimage, owner) {
            (Some(path), _) => InstallKind::AppImage(path.to_path_buf()),
            (None, Some(PackageOwner::Dpkg)) => InstallKind::Deb,
            (None, Some(PackageOwner::Rpm)) => InstallKind::Rpm,
            (None, None) => {
                InstallKind::Unmanaged("not installed from a Skie package or AppImage".into())
            }
        },
        other => InstallKind::Unmanaged(format!("automatic updates are not supported on {other}")),
    }
}

/// Asks dpkg, then rpm, whether they installed `exe`.
fn package_owner(exe: &Path) -> Option<PackageOwner> {
    let quiet = |program: &str, args: &[&std::ffi::OsStr]| {
        Command::new(program)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    if quiet("dpkg", &["-S".as_ref(), exe.as_os_str()]) {
        Some(PackageOwner::Dpkg)
    } else if quiet("rpm", &["-qf".as_ref(), exe.as_os_str()]) {
        Some(PackageOwner::Rpm)
    } else {
        None
    }
}

/// The release asset to install for `kind` on CPU `arch` (`std::env::consts::ARCH`).
#[must_use]
pub fn pick_asset<'a>(
    kind: &InstallKind,
    version: &str,
    arch: &str,
    assets: &'a [Asset],
) -> Option<&'a Asset> {
    let (deb_arch, rpm_arch) = match arch {
        "x86_64" => ("amd64", "x86_64"),
        "aarch64" => ("arm64", "aarch64"),
        _ => return None,
    };
    let wanted: Vec<String> = match kind {
        InstallKind::MacBundle(_) => vec![
            format!("Skie-{version}-universal.dmg"),
            format!(
                "Skie-{version}-{}.dmg",
                if arch == "aarch64" { "arm64" } else { arch }
            ),
        ],
        InstallKind::Msi => vec![format!("Skie-{version}-x86_64.msi")],
        InstallKind::AppImage(_) => vec![format!("Skie-{version}-{arch}.AppImage")],
        InstallKind::Deb => vec![format!("skie_{version}_{deb_arch}.deb")],
        InstallKind::Rpm => vec![format!("skie-{version}-1.{rpm_arch}.rpm")],
        InstallKind::Unmanaged(_) => return None,
    };
    wanted
        .iter()
        .find_map(|name| assets.iter().find(|a| &a.name == name))
}

/// The compiled-in release public key, if one has been set.
#[must_use]
pub fn public_key() -> Option<VerifyingKey> {
    parse_public_key(PUBLIC_KEY_FILE)
}

fn parse_public_key(file: &str) -> Option<VerifyingKey> {
    let line = file
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let bytes: [u8; 32] = BASE64.decode(line).ok()?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// Checks `signature` (base64, as written by the release workflow) over `checksums`.
///
/// # Errors
///
/// [`UpdateError::Verify`] if the signature is malformed or does not match.
pub fn verify_checksums(
    key: &VerifyingKey,
    checksums: &[u8],
    signature: &[u8],
) -> Result<(), UpdateError> {
    let text = std::str::from_utf8(signature)
        .map_err(|e| UpdateError::Verify(format!("the signature is not text: {e}")))?;
    let raw: [u8; 64] = BASE64
        .decode(text.trim())
        .map_err(|e| UpdateError::Verify(format!("the signature is not base64: {e}")))?
        .try_into()
        .map_err(|v: Vec<u8>| {
            UpdateError::Verify(format!("the signature is {} bytes, not 64", v.len()))
        })?;
    key.verify_strict(checksums, &Signature::from_bytes(&raw))
        .map_err(|e| {
            UpdateError::Verify(format!(
                "the checksums are not signed by the release key ({e})"
            ))
        })
}

/// The SHA-256 (lower-case hex) listed for `file` in a `sha256sum` output.
#[must_use]
pub fn listed_hash(checksums: &str, file: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        let name = name.trim_start().trim_start_matches('*');
        (name == file && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// SHA-256 of a file, as lower-case hex.
///
/// # Errors
///
/// Any error reading the file.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path)?;
    // sha2 0.11 hashers are not `io::Write`, so `io::copy` cannot feed them.
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = match file.read(&mut buffer) {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            break;
        };
        hasher.update(chunk);
    }
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        }))
}

/// An update that has been downloaded and verified, ready for [`install`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub version: String,
    pub kind: InstallKind,
    /// The verified installer.
    pub file: PathBuf,
}

/// Downloads the installer for `kind` from `info` into `dir` and verifies it.
///
/// # Errors
///
/// [`UpdateError::Unsupported`] when this installation cannot be updated or the release has no
/// matching installer, [`UpdateError::Verify`] when there is no release key or the checksums,
/// signature or installer do not check out, [`UpdateError::Request`] when a download fails.
pub fn prepare(info: &UpdateInfo, kind: &InstallKind, dir: &Path) -> Result<Prepared, UpdateError> {
    if let InstallKind::Unmanaged(why) = kind {
        return Err(UpdateError::Unsupported(why.clone()));
    }
    let key = public_key().ok_or_else(|| {
        UpdateError::Verify(
            "this build has no release signing key, so it cannot self-update".into(),
        )
    })?;
    let asset =
        pick_asset(kind, &info.version, std::env::consts::ARCH, &info.assets).ok_or_else(|| {
            UpdateError::Unsupported(format!(
                "release {} has no installer for this system",
                info.version
            ))
        })?;
    let find = |name: &str| {
        info.assets
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| UpdateError::Verify(format!("release {} has no {name}", info.version)))
    };
    let (sums_asset, sig_asset) = (find(CHECKSUMS)?, find(SIGNATURE)?);

    let dir = dir.join(&info.version);
    fs::create_dir_all(&dir).map_err(|e| UpdateError::Request(e.to_string()))?;
    let sums_path = dir.join(CHECKSUMS);
    let sig_path = dir.join(SIGNATURE);
    download(&sums_asset.browser_download_url, &sums_path)?;
    download(&sig_asset.browser_download_url, &sig_path)?;
    let read = |p: &Path| fs::read(p).map_err(|e| UpdateError::Request(e.to_string()));
    let sums = read(&sums_path)?;
    verify_checksums(&key, &sums, &read(&sig_path)?)?;
    let sums = String::from_utf8_lossy(&sums);
    let expected = listed_hash(&sums, &asset.name)
        .ok_or_else(|| UpdateError::Verify(format!("{} is not in {CHECKSUMS}", asset.name)))?;

    let file = dir.join(&asset.name);
    let have = sha256_file(&file).ok();
    if have.as_deref() != Some(expected.as_str()) {
        download(&asset.browser_download_url, &file)?;
        let got = sha256_file(&file).map_err(|e| UpdateError::Request(e.to_string()))?;
        if got != expected {
            let _ = fs::remove_file(&file);
            return Err(UpdateError::Verify(format!(
                "{} does not match its signed checksum",
                asset.name
            )));
        }
    }
    Ok(Prepared {
        version: info.version.clone(),
        kind: kind.clone(),
        file,
    })
}

fn download(url: &str, to: &Path) -> Result<(), UpdateError> {
    let partial = to.with_extension("part");
    let mut curl = crate::update::curl();
    let output = curl
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--max-time", "900", "--retry", "2", "--output"])
        .arg(&partial)
        .arg(url)
        .output()
        .map_err(|e| UpdateError::Request(e.to_string()))?;
    if !output.status.success() {
        let _ = fs::remove_file(&partial);
        return Err(UpdateError::Request(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    fs::rename(&partial, to).map_err(|e| UpdateError::Request(e.to_string()))
}

/// Installs a prepared update.
///
/// With `restart`, the new version starts once this process exits; without it (installing on
/// quit) nothing is started. The caller should quit right after this returns `Ok`: on Windows the
/// installer only runs once Skie has exited.
///
/// # Errors
///
/// [`UpdateError::Install`] if the installer could not be applied (the user cancelled the
/// password prompt, the bundle could not be replaced, ...). The running copy is left as it was.
pub fn install(update: &Prepared, restart: bool) -> Result<(), UpdateError> {
    let pid = std::process::id();
    let relaunch = |launcher: &[&str], target: &Path| {
        if restart {
            relaunch_after_exit(pid, launcher, target)
        } else {
            Ok(())
        }
    };
    match &update.kind {
        InstallKind::MacBundle(bundle) => {
            swap_mac_bundle(bundle, &update.file)?;
            relaunch(&["open", "-n"], bundle)
        }
        InstallKind::AppImage(path) => {
            replace_file(path, &update.file)?;
            relaunch(&[], path)
        }
        InstallKind::Deb => {
            run_elevated(&["dpkg", "-i"], &update.file)?;
            relaunch(&[], Path::new("/usr/bin/skie"))
        }
        InstallKind::Rpm => {
            run_elevated(&["rpm", "-U"], &update.file)?;
            relaunch(&[], Path::new("/usr/bin/skie"))
        }
        InstallKind::Msi => msi_after_exit(pid, &update.file, restart),
        InstallKind::Unmanaged(why) => Err(UpdateError::Unsupported(why.clone())),
    }
}

fn install_err(what: &str, e: impl std::fmt::Display) -> UpdateError {
    UpdateError::Install(format!("{what}: {e}"))
}

/// Runs a command and fails with its stderr unless it succeeds.
fn run(cmd: &mut Command, what: &str) -> Result<String, UpdateError> {
    let out = cmd.output().map_err(|e| install_err(what, e))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(install_err(
            what,
            String::from_utf8_lossy(&out.stderr).trim(),
        ))
    }
}

/// Copies `new` next to `target` and renames it over `target` (atomic on the same filesystem).
fn replace_file(target: &Path, new: &Path) -> Result<(), UpdateError> {
    let staged = target.with_extension("update");
    fs::copy(new, &staged).map_err(|e| install_err("copying the new AppImage", e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))
            .map_err(|e| install_err("making the new AppImage executable", e))?;
    }
    fs::rename(&staged, target).map_err(|e| {
        let _ = fs::remove_file(&staged);
        install_err("replacing the AppImage", e)
    })
}

/// Installs a package through `pkexec`, which shows the desktop's password prompt.
fn run_elevated(command: &[&str], file: &Path) -> Result<(), UpdateError> {
    run(
        Command::new("pkexec").args(command).arg(file),
        "installing the package (pkexec)",
    )
    .map(drop)
}

/// The Team ID a bundle is signed with, if it has a real (not ad-hoc) signature.
fn team_id(bundle: &Path) -> Option<String> {
    let out = Command::new("codesign")
        .args(["-d", "--verbose=2"])
        .arg(bundle)
        .output()
        .ok()?;
    // codesign prints the details on stderr.
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|t| !t.is_empty() && *t != "not set")
        .map(str::to_owned)
}

/// Mounts the DMG, checks the new bundle's signature (same Team ID as the running one, when that
/// has one), and swaps it in next to the running bundle.
fn swap_mac_bundle(bundle: &Path, dmg: &Path) -> Result<(), UpdateError> {
    let parent = bundle
        .parent()
        .ok_or_else(|| install_err("locating the app bundle", "it has no parent folder"))?;
    let mount = std::env::temp_dir().join(format!("skie-update-{}", std::process::id()));
    fs::create_dir_all(&mount).map_err(|e| install_err("creating a mount point", e))?;
    run(
        Command::new("hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(dmg),
        "mounting the disk image",
    )?;
    let result = (|| {
        let new_app = mount.join("Skie.app");
        run(
            Command::new("codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&new_app),
            "checking the new app's signature",
        )?;
        if let Some(team) = team_id(bundle)
            && team_id(&new_app).as_deref() != Some(team.as_str())
        {
            return Err(install_err(
                "checking the new app's signature",
                format!("it is not signed by team {team}"),
            ));
        }
        let staged = parent.join(".Skie-update.app");
        let old = parent.join(".Skie-old.app");
        let _ = fs::remove_dir_all(&staged);
        let _ = fs::remove_dir_all(&old);
        run(
            Command::new("ditto").arg(&new_app).arg(&staged),
            "copying the new app",
        )?;
        fs::rename(bundle, &old).map_err(|e| install_err("moving the old app aside", e))?;
        if let Err(e) = fs::rename(&staged, bundle) {
            let _ = fs::rename(&old, bundle);
            return Err(install_err("moving the new app into place", e));
        }
        let _ = fs::remove_dir_all(&old);
        Ok(())
    })();
    let _ = Command::new("hdiutil")
        .args(["detach", "-quiet"])
        .arg(&mount)
        .status();
    let _ = fs::remove_dir(&mount);
    result
}

/// Starts `launcher… target` once process `pid` has exited, from a detached shell.
#[cfg(unix)]
fn relaunch_after_exit(pid: u32, launcher: &[&str], target: &Path) -> Result<(), UpdateError> {
    use std::os::unix::process::CommandExt as _;
    Command::new("sh")
        .arg("-c")
        .arg(r#"while kill -0 "$1" 2>/dev/null; do sleep 0.2; done; shift; exec "$@""#)
        .arg("sh")
        .arg(pid.to_string())
        .args(launcher)
        .arg(target)
        .process_group(0)
        .spawn()
        .map(drop)
        .map_err(|e| install_err("scheduling the restart", e))
}

#[cfg(not(unix))]
fn relaunch_after_exit(_pid: u32, _launcher: &[&str], _target: &Path) -> Result<(), UpdateError> {
    Err(UpdateError::Unsupported(
        "restarting is only implemented for macOS and Linux here".into(),
    ))
}

/// Windows: once Skie has exited (so its files are not in use), runs the MSI with a progress
/// bar (`/passive`, which asks for elevation through UAC) and starts the new version.
#[cfg(windows)]
fn msi_after_exit(pid: u32, msi: &Path, restart: bool) -> Result<(), UpdateError> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = std::env::current_exe().map_err(|e| install_err("locating skie.exe", e))?;
    let quote = |p: &Path| p.display().to_string().replace('\'', "''");
    let script = format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; \
         $p = Start-Process msiexec.exe -ArgumentList '/i', '\"{msi}\"', '/passive', '/norestart' -Wait -PassThru; \
         if ({restart} -and ($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010)) {{ Start-Process '{exe}' }}",
        msi = quote(msi),
        exe = quote(&exe),
        restart = if restart { "$true" } else { "$false" },
    );
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(drop)
        .map_err(|e| install_err("starting the installer", e))
}

#[cfg(not(windows))]
fn msi_after_exit(_pid: u32, _msi: &Path, _restart: bool) -> Result<(), UpdateError> {
    Err(UpdateError::Unsupported(
        "MSI updates only run on Windows".into(),
    ))
}

/// One line for the Settings page: how this copy updates itself, or why it cannot.
#[must_use]
pub fn describe(kind: &InstallKind) -> String {
    match kind {
        InstallKind::MacBundle(_) => "This app bundle replaces itself, then restarts.".into(),
        InstallKind::Msi => {
            "Runs the new Windows installer after Skie closes (Windows asks for permission).".into()
        }
        InstallKind::AppImage(_) => "This AppImage replaces itself, then restarts.".into(),
        InstallKind::Deb => "Installs the new .deb package (asks for your password).".into(),
        InstallKind::Rpm => "Installs the new .rpm package (asks for your password).".into(),
        InstallKind::Unmanaged(why) => format!("This copy cannot update itself: {why}."),
    }
}

/// Where updates are downloaded (`~/.skie/updates`).
#[must_use]
pub fn download_dir() -> PathBuf {
    crate::data_dir().join("updates")
}

/// Deletes downloads of versions other than `keep` (finished or abandoned updates).
pub fn clean_downloads(keep: Option<&str>) {
    let Ok(entries) = fs::read_dir(download_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        if keep.is_none_or(|k| entry.file_name() != k) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer as _, SigningKey};

    use super::*;

    fn asset(name: &str) -> Asset {
        Asset {
            name: name.into(),
            browser_download_url: format!("https://example.test/{name}"),
        }
    }

    fn release_assets() -> Vec<Asset> {
        [
            "Skie-0.2.0-universal.dmg",
            "Skie-0.2.0-universal.pkg",
            "Skie-0.2.0-x86_64.msi",
            "Skie-0.2.0-x86_64.AppImage",
            "Skie-0.2.0-aarch64.AppImage",
            "skie_0.2.0_amd64.deb",
            "skie_0.2.0_arm64.deb",
            "skie-0.2.0-1.x86_64.rpm",
            "skie-0.2.0-1.aarch64.rpm",
            "SHA256SUMS.txt",
            "SHA256SUMS.txt.sig",
        ]
        .into_iter()
        .map(asset)
        .collect()
    }

    #[test]
    fn classifies_installations() {
        let mac = classify(
            "macos",
            Path::new("/Applications/Skie.app/Contents/MacOS/skie"),
            None,
            None,
        );
        assert_eq!(mac, InstallKind::MacBundle("/Applications/Skie.app".into()));
        assert!(!classify("macos", Path::new("/usr/local/bin/skie"), None, None).is_managed());

        let msi = classify(
            "windows",
            Path::new(r"C:\Program Files\Skie\skie.exe"),
            None,
            None,
        );
        assert_eq!(msi, InstallKind::Msi);
        assert!(
            !classify(
                "windows",
                Path::new(r"C:\dev\skie\target\skie.exe"),
                None,
                None
            )
            .is_managed()
        );

        let exe = Path::new("/usr/bin/skie");
        let img = Path::new("/home/me/Apps/Skie.AppImage");
        assert_eq!(
            classify(
                "linux",
                Path::new("/tmp/.mount_x/usr/bin/skie"),
                Some(img),
                None
            ),
            InstallKind::AppImage(img.into())
        );
        assert_eq!(
            classify("linux", exe, None, Some(PackageOwner::Dpkg)),
            InstallKind::Deb
        );
        assert_eq!(
            classify("linux", exe, None, Some(PackageOwner::Rpm)),
            InstallKind::Rpm
        );
        assert!(!classify("linux", Path::new("/home/me/skie"), None, None).is_managed());
        assert!(!classify("freebsd", exe, None, None).is_managed());
    }

    #[test]
    fn picks_the_installer_for_each_kind() {
        let assets = release_assets();
        let pick = |kind: InstallKind, arch: &str| {
            pick_asset(&kind, "0.2.0", arch, &assets).map(|a| a.name.as_str())
        };
        assert_eq!(
            pick(InstallKind::MacBundle("/A/Skie.app".into()), "aarch64"),
            Some("Skie-0.2.0-universal.dmg")
        );
        assert_eq!(
            pick(InstallKind::Msi, "x86_64"),
            Some("Skie-0.2.0-x86_64.msi")
        );
        assert_eq!(
            pick(InstallKind::AppImage("/a".into()), "aarch64"),
            Some("Skie-0.2.0-aarch64.AppImage")
        );
        assert_eq!(
            pick(InstallKind::Deb, "x86_64"),
            Some("skie_0.2.0_amd64.deb")
        );
        assert_eq!(
            pick(InstallKind::Deb, "aarch64"),
            Some("skie_0.2.0_arm64.deb")
        );
        assert_eq!(
            pick(InstallKind::Rpm, "x86_64"),
            Some("skie-0.2.0-1.x86_64.rpm")
        );
        assert_eq!(pick(InstallKind::Unmanaged(String::new()), "x86_64"), None);
        assert_eq!(pick(InstallKind::Deb, "riscv64"), None);
        assert_eq!(
            pick_asset(&InstallKind::Msi, "0.3.0", "x86_64", &assets),
            None,
            "a release without this version's installer offers nothing"
        );
    }

    #[test]
    fn verifies_the_signed_checksums() {
        let signing = SigningKey::from_bytes(&[7; 32]);
        let key = signing.verifying_key();
        let sums = b"abc  Skie-0.2.0-x86_64.msi\n";
        let sig = BASE64.encode(signing.sign(sums).to_bytes());
        assert_eq!(verify_checksums(&key, sums, sig.as_bytes()), Ok(()));
        assert_eq!(
            verify_checksums(&key, sums, format!("{sig}\n").as_bytes()),
            Ok(()),
            "a trailing newline is fine"
        );
        assert!(verify_checksums(&key, b"tampered", sig.as_bytes()).is_err());
        let other = SigningKey::from_bytes(&[8; 32]).verifying_key();
        assert!(verify_checksums(&other, sums, sig.as_bytes()).is_err());
        assert!(verify_checksums(&key, sums, b"not base64!").is_err());
        assert!(verify_checksums(&key, sums, BASE64.encode([0; 10]).as_bytes()).is_err());
    }

    #[test]
    fn parses_the_public_key_file() {
        let key = SigningKey::from_bytes(&[7; 32]).verifying_key();
        let file = format!("# Skie release key\n\n{}\n", BASE64.encode(key.to_bytes()));
        assert_eq!(parse_public_key(&file), Some(key));
        assert_eq!(parse_public_key("# no key yet\n"), None);
        assert_eq!(parse_public_key("not-base64"), None);
        assert_eq!(parse_public_key(&BASE64.encode([1; 31])), None);
    }

    #[test]
    fn reads_hashes_from_sha256sum_output() {
        let h = "a".repeat(64);
        let sums = format!(
            "{h}  Skie-0.2.0-x86_64.msi\n{}  *skie_0.2.0_amd64.deb\n",
            "B".repeat(64)
        );
        assert_eq!(listed_hash(&sums, "Skie-0.2.0-x86_64.msi"), Some(h));
        assert_eq!(
            listed_hash(&sums, "skie_0.2.0_amd64.deb"),
            Some("b".repeat(64))
        );
        assert_eq!(listed_hash(&sums, "missing"), None);
        assert_eq!(listed_hash("xyz  f\n", "f"), None, "not a SHA-256");
    }

    #[test]
    fn hashes_files() {
        let dir = std::env::temp_dir().join(format!("skie-hash-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Larger than one read, and not a multiple of it (the FIPS 180 million-'a' vector).
        fs::write(&file, vec![b'a'; 1_000_000]).unwrap();
        assert_eq!(
            sha256_file(&file).unwrap(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unmanaged_installs_are_never_prepared() {
        let info = UpdateInfo {
            version: "0.2.0".into(),
            url: String::new(),
            assets: release_assets(),
        };
        let err = prepare(
            &info,
            &InstallKind::Unmanaged("dev build".into()),
            Path::new("/nonexistent"),
        );
        assert_eq!(err, Err(UpdateError::Unsupported("dev build".into())));
    }

    #[cfg(unix)]
    #[test]
    fn replaces_an_appimage_in_place() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("skie-appimage-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (target, new) = (dir.join("Skie.AppImage"), dir.join("new.AppImage"));
        fs::write(&target, b"old").unwrap();
        fs::write(&new, b"new").unwrap();
        replace_file(&target, &new).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert!(!target.with_extension("update").exists());
        fs::remove_dir_all(dir).ok();
    }
}
