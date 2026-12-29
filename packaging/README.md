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
repository; until it is, those jobs wait in the queue. Ubicloud has no macOS or Windows runners, so
those jobs stay on GitHub-hosted runners. New labels must also be added to `.github/actionlint.yaml`.

- `.github/workflows/ci.yml`: rustfmt, clippy (`-D warnings`) and tests on macOS, Linux and Windows
  for every push to `main` and every pull request.
- `.github/workflows/release.yml`: on a `v*` tag, checks the tag against the Cargo.toml version,
  then builds the universal macOS DMG and `.pkg`, Linux `.deb`/`.rpm`/AppImage (x86_64 and aarch64)
  and the Windows `.msi`, plus the terminal UI's `skie-tui-<version>-<target>` archives (`.tar.gz`
  for x86_64/aarch64 Linux and macOS, `.zip` for Windows), checks each package's contents, and
  creates a GitHub release with all of them and `SHA256SUMS.txt` (a prerelease when the version has a hyphen, e.g. `0.2.0-rc.1`). Pull
  requests that touch packaging run it as a dry run, as does a manual run (Actions › Release › Run
  workflow, or `gh workflow run release.yml --ref <branch>`): every installer is built and uploaded
  as a workflow artifact, and no release is created.

To release: bump `version` in `[workspace.package]`, commit, then `git tag v<version> && git push origin v<version>`.
A tag push is the publication step, not a dry run; use manual dispatch to rehearse a build without
creating a release.

Repository secrets used by the macOS job (all optional; map 1:1 to the variables above):
`APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `APPLE_SIGNING_IDENTITY`, `APPLE_INSTALLER_IDENTITY`,
`APPLE_INSTALLER_CERTIFICATE`, `APPLE_INSTALLER_CERTIFICATE_PASSWORD`, `APPLE_API_KEY_P8`
(contents of the `.p8`), `APPLE_API_KEY_ID`, `APPLE_API_ISSUER`, `APPLE_ID`, `APPLE_TEAM_ID`,
`APPLE_APP_PASSWORD`. Windows signing: `WINDOWS_CERTIFICATE_PFX_BASE64`, `WINDOWS_CERTIFICATE_PASSWORD`.

Packaging pull-request runs have exercised the Linux and Windows pipelines and the universal macOS
build on real runners. Before a release, run a manual dry run on the release-candidate commit with
`gh workflow run release.yml --ref main`, then download and inspect its installer artifacts. This
does not create a tag or GitHub release.

## Automatic updates

With **Settings › Updates › Install updates automatically** on (`auto_update` in
`~/.skie/privacy.json`, or `SKIE_AUTO_UPDATE=1`), Skie downloads a newer release in the background,
verifies it and offers **Restart to update**. Updates that need no password (macOS app bundle,
AppImage) are also installed when Skie quits. `crates/skie-release/src/autoupdate.rs` holds the logic:

| Installed as | Update installed by |
| --- | --- |
| macOS `Skie.app` | swapping the bundle with the one from the new `.dmg` (same Team ID required when signed) |
| Windows MSI (`Program Files\Skie`) | `msiexec /i … /passive` after Skie exits (UAC prompt), then restart |
| AppImage (`$APPIMAGE`) | replacing the file |
| `.deb` / `.rpm` | `pkexec dpkg -i` / `pkexec rpm -U` (password prompt) |
| anything else (`cargo run`, a copied binary) | nothing: only the notice is shown |

**Trust.** The release workflow signs `SHA256SUMS.txt` with an Ed25519 key and publishes
`SHA256SUMS.txt.sig`. Skie installs an update only if that signature verifies against the public key
compiled in from `crates/skie-release/update-key.pub` *and* the installer's SHA-256 is the signed one.
Until a key is set up, builds refuse to install anything (the notice still works). One-time setup:

```bash
openssl genpkey -algorithm ed25519 -out skie-update.pem         # keep this file secret and backed up
openssl pkey -in skie-update.pem -pubout -outform DER | tail -c 32 | base64 >> crates/skie-release/update-key.pub
gh secret set SKIE_UPDATE_SIGNING_KEY < skie-update.pem          # the release workflow signs with it
```

Commit `update-key.pub`. `skie-tui` compiles in the same file and checks the same signed
`SHA256SUMS.txt`, so this one key covers both apps' updates. The publish job refuses to release if the key file and the secret don't
match, so a release can never ship checksums that installed copies would reject. Changing the key
later strands every installed copy on its current version, so treat the private key like a signing
certificate.

## Updates and crash logs (opt-in)

`crates/skie-release` provides both, gated by `~/.skie/privacy.json` (everything off by default;
`SKIE_CHECK_UPDATES=1` / `SKIE_CRASH_REPORTS=1` override for testing):

```json
{ "check_updates": false, "auto_update": false, "crash_reports": false }
```

- **Update check** (`check_updates`): one `GET https://api.github.com/repos/<repo>/releases/latest`
  at startup (via `curl`; no TLS stack linked). If a newer non-draft, non-prerelease tag exists, a
  toast shows the version and release URL. Nothing is downloaded or installed unless
  `auto_update` is also on (see "Automatic updates"). The repository
  defaults to `Gepsonka/skie`, where the release workflow publishes; override with
  `SKIE_UPDATE_REPO=owner/name`.
- **Crash logs**: panics are *always* written to `~/.skie/crashes/panic-<time>-<pid>.log` (version,
  OS/arch, thread, location, message, backtrace; the newest 20 are kept) and still print to stderr.
  Nothing is uploaded. `crash_reports` is reserved for a future uploader and currently has no
  effect on network behaviour.
