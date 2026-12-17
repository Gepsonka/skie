# Packaging & release

Everything here builds from a clean checkout and never needs credentials unless you ask it to
sign. Outputs land in `dist/` (git-ignored). The version comes from `[workspace.package]` in the
root `Cargo.toml`.

| Platform | Artifact | Entry point |
| --- | --- | --- |
| macOS | `Skie.app`, `Skie-<v>-<arch>.dmg`, `Skie-<v>-<arch>.pkg` | `macos/build-app.sh`, `macos/make-dmg.sh`, `macos/make-pkg.sh`, `macos/sign-notarize.sh` |
| Linux | `.deb`, `.rpm` (nfpm), `.AppImage`, `.desktop` + AppStream metainfo | `linux/build-packages.sh`, `linux/build-appimage.sh` |
| Windows | `.msi` (cargo-wix) | `windows/build-msi.ps1`, `crates/skie-app/wix/main.wxs` |

`assets/gen_icon.py` renders the Skie logo (an isometric container cube under a sparkle, on the app's
violet) with the standard library only: `python packaging/assets/gen_icon.py --all` rewrites
`assets/skie-1024.png`, `assets/skie-512.png`, `assets/skie.ico` and `assets/skie.svg`, which are the
checked-in output. The SVG is generated from the same geometry, so edit the script, not the outputs.
After changing the icon also copy `assets/skie.ico` to `crates/skie-app/wix/skie.ico` (the MSI's copy);
`crates/skie-app/build.rs` embeds `assets/skie.ico` in the Windows executable.

## macOS

```bash
packaging/macos/build-app.sh                  # dist/Skie.app, native arm64 build
ARCH=universal packaging/macos/build-app.sh   # arm64 + x86_64 via lipo (needs the x86_64 rust target)
packaging/macos/sign-notarize.sh app          # sign (+ notarize if credentials are set)
packaging/macos/make-dmg.sh                   # dist/Skie-<v>-<arch>.dmg
packaging/macos/sign-notarize.sh dmg          # sign (+ notarize + staple) the disk image
packaging/macos/make-pkg.sh                   # dist/Skie-<v>-<arch>.pkg, installs to /Applications
packaging/macos/sign-notarize.sh pkg          # sign with Developer ID Installer (+ notarize + staple)
```

The `.pkg` is signed with a separate **Developer ID Installer** certificate. Without one it is left
unsigned (and so not notarized); macOS then asks the user to allow it in System Settings.

With no environment variables set, `sign-notarize.sh` applies an **ad-hoc** signature so the bundle
launches on the build machine, and skips notarization. A downloaded ad-hoc build will be blocked by
Gatekeeper; only a Developer ID build that is notarized and stapled opens cleanly elsewhere.

Environment variables (all optional):

| Variable | Meaning |
| --- | --- |
| `APPLE_SIGNING_IDENTITY` | `Developer ID Application: Name (TEAMID)`. Unset/`-` = ad-hoc. |
| `APPLE_INSTALLER_IDENTITY` | `Developer ID Installer: Name (TEAMID)` for the `.pkg`; auto-detected from the imported certificates. |
| `APPLE_INSTALLER_CERTIFICATE`, `APPLE_INSTALLER_CERTIFICATE_PASSWORD` | CI: base64 `.p12` of the installer certificate, if it is not in `APPLE_CERTIFICATE`. |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD` | CI: base64 `.p12` and its password. A temporary keychain is created and deleted again. |
| `APPLE_API_KEY_PATH`, `APPLE_API_KEY_ID`, `APPLE_API_ISSUER` | Notarize with an App Store Connect API key (preferred). |
| `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_PASSWORD` | Notarize with an Apple ID and app-specific password. |
| `NOTARIZE=0` | Sign only. |
| `ARCH`, `BUNDLE_ID`, `SKIP_BUILD`, `BUILD_NUMBER`, `DIST_DIR` | Build-script knobs; see the script headers. |

Hardened-runtime entitlements live in `macos/entitlements.plist` (currently empty: Skie needs no
JIT, sandbox exceptions or library-validation opt-outs).

## Linux

```bash
packaging/linux/build-packages.sh    # needs nfpm; builds dist/*.deb and dist/*.rpm
packaging/linux/build-appimage.sh    # needs appimagetool; builds dist/Skie-<v>-<arch>.AppImage
```

`linux/nfpm.yaml` declares the runtime libraries GPUI loads (Vulkan loader, xkbcommon, Wayland,
fontconfig) and recommends `podman`. The AppImage bundles only the binary; graphics libraries come
from the host on purpose. Install the `.desktop` file and icon from `linux/` and `assets/` if you
package for a distro yourself.

## Windows

```powershell
cargo install cargo-wix --locked
.\packaging\windows\build-msi.ps1
```

The WiX source is at `crates/skie-app/wix/main.wxs` (cargo-wix's expected location). cargo-wix needs
the **WiX 3** toolset (`candle`/`light`); the release workflow installs WiX 3.14 with Chocolatey when
the runner lacks it. Set `WINDOWS_CERTIFICATE_PFX_BASE64` and `WINDOWS_CERTIFICATE_PASSWORD` to sign
the MSI with Authenticode; `signtool` is found in the Windows SDK if it is not on `PATH`.

## GitHub Actions

Linux jobs run on [Ubicloud](https://www.ubicloud.com/docs/github-actions-integration/quickstart)
runners (`ubicloud-standard-2` for light jobs, `ubicloud-standard-8` for anything that compiles the
workspace; the release builds use the Ubuntu 22.04 images, x64 and arm64, so the packages work on
older distributions). They need the **Ubicloud Managed Runners** GitHub App installed for this
repository; until it is, those jobs wait in the queue. Ubicloud has no macOS or Windows runners:
Windows jobs stay on GitHub-hosted runners, and macOS jobs run on a self-hosted Mac for trusted
events and on GitHub-hosted runners for fork pull requests (see "Self-hosted macOS runner" below).
New labels must also be added to `.github/actionlint.yaml`.

- `.github/workflows/ci.yml`: rustfmt, clippy (`-D warnings`) and tests on macOS, Linux and Windows
  for every push to `main` and every pull request.
- `.github/workflows/release.yml`: on a `v*` tag, checks the tag against the Cargo.toml version,
  then builds the universal macOS DMG and `.pkg`, Linux `.deb`/`.rpm`/AppImage (x86_64 and aarch64)
  and the Windows `.msi`, checks each package's contents, and creates a GitHub release with all of
  them and `SHA256SUMS.txt` (a prerelease when the version has a hyphen, e.g. `0.2.0-rc.1`). Pull
  requests that touch packaging run it as a dry run, as does a manual run (Actions › Release › Run
  workflow, or `gh workflow run release.yml --ref <branch>`): every installer is built and uploaded
  as a workflow artifact, and no release is created.

To release: bump `version` in `[workspace.package]`, commit, then `git tag v<version> && git push origin v<version>`.

Repository secrets used by the macOS job (all optional; map 1:1 to the variables above):
`APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_INSTALLER_IDENTITY`,
`APPLE_INSTALLER_CERTIFICATE`, `APPLE_INSTALLER_CERTIFICATE_PASSWORD`, `APPLE_API_KEY_P8`
(contents of the `.p8`), `APPLE_API_KEY_ID`, `APPLE_API_ISSUER`, `APPLE_ID`, `APPLE_TEAM_ID`,
`APPLE_APP_PASSWORD`. Windows signing: `WINDOWS_CERTIFICATE_PFX_BASE64`, `WINDOWS_CERTIFICATE_PASSWORD`.

The Linux and Windows pipelines, and the universal macOS build, have not been exercised on real
runners from this repository yet; treat the first tagged dry run as the test.

### Self-hosted macOS runner

GitHub's hosted Apple Silicon runners often cannot be acquired ("The job was not acquired by
Runner of type hosted… capacity constraints"), so the macOS jobs (`clippy + test (macos)` in
`ci.yml` and `macos` in `release.yml`) run on the maintainer's own Mac, registered as a
self-hosted runner with the labels `self-hosted`, `macOS` and `ARM64`.

**Which jobs use it.** The repository is public, so the Mac only takes *trusted* events: pushes to
`main`, `v*` tag pushes, manual runs (`workflow_dispatch`) and pull requests whose branch lives in
this repository (`github.event.pull_request.head.repo.full_name == github.repository`). A pull
request from a fork falls back to GitHub-hosted `macos-latest`. The choice is a `runs-on`
expression in each job; keep it on any new macOS job.

**What that expression does not stop.** A `pull_request` run uses the workflow files *from the pull
request*, so a fork could edit `runs-on` to ask for the Mac directly. The real gate is the
repository setting **Settings › Actions › General › Fork pull request workflows › Require approval
for all outside collaborators** (newer settings pages call them "external contributors"). Turn it on, and never approve a
fork run without reading what it changes under `.github/`, `build.rs`, `packaging/` or any
`Cargo.toml` first. Two more precautions limit the damage of a mistake: run the runner as a
dedicated macOS user account with no access to your own files, and keep no secrets on that account
beyond what the jobs need.

**While the Mac is offline** (asleep, shut down, runner stopped), trusted macOS jobs wait in the
queue and start as soon as the runner comes back; a job that waits more than 24 hours fails, and a
runner that stays offline for 14 days is removed from the repository (register it again). Fork pull
requests are unaffected, because they use hosted runners. To make a tagged release
without the Mac, start the runner first: the `publish` job needs the `macos` job.

**Hygiene.** The runner keeps its machine between jobs, and the workflows are written for that:
`actions/checkout` runs `git clean -ffdx` (which also empties `target/` and `dist/`) and the release
job deletes `dist/` again before building, the pinned toolchain is installed only when it is missing
(`rustup show active-toolchain || rustup toolchain install`), `sign-notarize.sh` signs from a
temporary keychain that it deletes on exit, and the notarization key is written to `$RUNNER_TEMP`
and removed. Register **one** runner per Mac: a runner process runs one job at a time, so jobs never
share the workspace, `~/.cargo` or the keychain search list concurrently.

#### Setting up the runner

Run all of this yourself, on the Mac, as the account the runner should use (ideally a dedicated
standard user). The registration token is a short-lived secret: do not paste it anywhere else.

1. **Prerequisites.** The Xcode command line tools (`codesign`, `lipo`, `xcrun notarytool`,
   `xcrun stapler`; `hdiutil`, `pkgbuild` and `security` come with macOS), rustup, and Homebrew only for the GitHub CLI if you use it for step 3:

   ```bash
   xcode-select --install
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none
   ```

   Open a new terminal so `~/.cargo/bin` is on `PATH`, and check it with `rustup --version`. The
   jobs install the toolchain from `rust-toolchain.toml` and the `x86_64-apple-darwin` target for
   the universal build themselves. If `brew` is missing, install it from <https://brew.sh>, then
   `brew install gh` and `gh auth login`.

2. **Download the runner** from GitHub's official
   [actions/runner releases](https://github.com/actions/runner/releases) and check its SHA-256
   against the one in the release notes:

   ```bash
   mkdir ~/actions-runner && cd ~/actions-runner
   v="$(gh api repos/actions/runner/releases/latest -q .tag_name | sed 's/^v//')"
   curl -fLO "https://github.com/actions/runner/releases/download/v$v/actions-runner-osx-arm64-$v.tar.gz"
   shasum -a 256 "actions-runner-osx-arm64-$v.tar.gz"   # must match "osx-arm64" in the release notes
   tar xzf "actions-runner-osx-arm64-$v.tar.gz"
   ```

   (Without `gh`, copy the version and the commands from the release page or from **Settings ›
   Actions › Runners › New self-hosted runner › macOS › ARM64**.)

3. **Get a registration token** (an owner of the repository; it expires after an hour):

   ```bash
   gh api -X POST repos/Gepsonka/skie/actions/runners/registration-token -q .token
   ```

   The **New self-hosted runner** page shows one too.

4. **Register the runner**, from the same shell that has `~/.cargo/bin` (and `/opt/homebrew/bin`)
   on `PATH`, because the service keeps the `PATH` captured here (in `~/actions-runner/.path`).
   Accept the defaults for the runner group and the work folder:

   ```bash
   ./config.sh --url https://github.com/Gepsonka/skie --token <token> --labels self-hosted,macOS,ARM64 --name <mac-name>
   ```

5. **Install and start it as a launchd service**, so it runs whenever this account is logged in
   and comes back after a restart:

   ```bash
   ./svc.sh install && ./svc.sh start
   ./svc.sh status
   ```

   The service is a LaunchAgent: it runs only while this user is logged in (a dedicated account can
   stay logged in in the background with fast user switching). The GPUI tests and signing need
   that login session. Keep the Mac from sleeping while it should take jobs (System Settings ›
   Energy, or `caffeinate`).

The runner should now be **Idle** under **Settings › Actions › Runners**, and queued macOS jobs
start on it. To update the runner, let it update itself (it does so between jobs). To remove it:
`./svc.sh stop && ./svc.sh uninstall`, then `./config.sh remove --token <token>` with a removal token
from `gh api -X POST repos/Gepsonka/skie/actions/runners/remove-token -q .token`.

## Updates and crash logs (opt-in)

`crates/skie-release` provides both, gated by `~/.skie/privacy.json` (everything off by default;
`SKIE_CHECK_UPDATES=1` / `SKIE_CRASH_REPORTS=1` override for testing):

```json
{ "check_updates": false, "crash_reports": false }
```

- **Update check** (`check_updates`): one `GET https://api.github.com/repos/<repo>/releases/latest`
  at startup (via `curl`; no TLS stack linked). If a newer non-draft, non-prerelease tag exists, a
  toast shows the version and release URL. Nothing is downloaded or installed. The repository
  defaults to `Gepsonka/skie`, where the release workflow publishes; override with
  `SKIE_UPDATE_REPO=owner/name`.
- **Crash logs**: panics are *always* written to `~/.skie/crashes/panic-<time>-<pid>.log` (version,
  OS/arch, thread, location, message, backtrace; the newest 20 are kept) and still print to stderr.
  Nothing is uploaded. `crash_reports` is reserved for a future uploader and currently has no
  effect on network behaviour.
