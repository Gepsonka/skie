# Skie

A native Podman desktop app written in Rust with [GPUI](https://gpui.rs). See [PLAN.md](PLAN.md) for the roadmap.

## Run

```bash
cargo run            # launches the GPUI app (default member)
cargo run -p skie-tui  # launches the terminal UI
cargo test --workspace
```

Requires Podman. If it is missing, Skie shows install instructions; on macOS/Windows with no machine yet, it offers to create one (Podman Machines page: create, also from an image of your own, edit CPU/memory/disk, set default, remove). The toolchain is pinned in `rust-toolchain.toml`.
GPUI is built with `runtime_shaders`, so no Xcode Metal Toolchain is needed to compile.

## Terminal UI

`skie-tui` is the same app for the terminal, built with [ratatui](https://ratatui.rs) on the same
engine, Kubernetes, Quadlet and extension crates as the GUI. It has every page the GUI has, works
entirely with the keyboard, shares the GUI's settings, registry logins and extensions, and needs none
of the GUI's system libraries to build.

```bash
cargo run -p skie-tui                          # run it from the checkout
cargo install --path crates/skie-tui --locked  # or install it as ~/.cargo/bin/skie-tui
```

Switch pages with `Tab` or `0`-`9`, move with `j`/`k` and filter with `/`. `m` opens a menu of
everything a page can do, `:` goes to anything by name, `?` lists the keys and `q` quits. Key reference, updates and the page-by-page guide:
[crates/skie-tui/README.md](crates/skie-tui/README.md).

## Linting

The project is linted as strictly as is practical, in CI and locally. `./scripts/lint.sh` (or
`.\scripts\lint.ps1` on Windows) runs everything below; `--fix` / `-Fix` also applies the formatters.
Tools that are not installed are skipped with a note (CI installs them all).

| Check | What it enforces | Config |
| --- | --- | --- |
| `cargo clippy -D warnings` | clippy `all`, `pedantic`, `nursery`, `cargo` plus selected restriction lints (`unwrap_used`, `expect_used`, `panic`, `indexing_slicing`, `print_stdout`, `undocumented_unsafe_blocks`, `unseparated_literal_suffix`, ...) and strict rustc lints | `[workspace.lints]` in `Cargo.toml`, `clippy.toml` |
| `cargo fmt --check` | formatting | `rustfmt.toml` |
| `cargo doc` with `-D warnings` | broken or private intra-doc links, bad doc markup | |
| `cargo deny check` | known vulnerabilities, yanked crates, licence allow-list, banned or unknown sources | `deny.toml` |
| `cargo machete` | unused dependencies | |
| `typos` | spelling in code, docs and configs | `.typos.toml` |
| `taplo` | TOML formatting and validity | `.taplo.toml` |
| `actionlint` | GitHub Actions workflow syntax and expressions | |
| `shellcheck` | the packaging shell scripts | |
| `PSScriptAnalyzer` | the PowerShell scripts | `PSScriptAnalyzerSettings.psd1` |
| `ruff` | the Python icon generator (all rules, minus a short documented ignore list) | `ruff.toml` |

CI runs the first two on macOS, Linux and Windows (`ci.yml`) and everything else in `lint.yml`.
`.editorconfig` and `.gitattributes` pin line endings and whitespace; Dependabot proposes weekly
dependency and Actions updates.

Every deliberate exception is an `allow` with a `reason = "..."`, either in the workspace table (taste
lints that don't catch bugs) or next to the code (for example the terminal grid indexing). Tests may
unwrap, index and panic. Unsafe code is denied except in the Windows named-pipe FFI
(`skie-podman/src/transport.rs`), where every block carries a `// SAFETY:` comment.

## Layout

- `crates/skie-podman` – libpod REST client over the unix socket (incl. streaming/followed logs and hijacked exec connections), models, `podman machine` helpers
- `crates/skie-extensions` – extension host (QuickJS for JS extensions; install, enable/disable, settings, providers)
- `crates/skie-wasm` – wasmtime host and WIT API for WASM extensions
- `crates/skie-kube` – kubeconfig parsing and editing, resource summaries, `kubectl` runner (list, inspect, delete, scale, restart, namespaces, apply), the local k3s cluster lifecycle and port-forwarding
- `crates/skie-quadlet` – Quadlet manager: list, edit, lint, save and run Podman Quadlet units, locally or inside a Podman machine
- `crates/skie-terminal` – interactive container terminal: libpod exec session or attached main process, or a local program such as `kubectl exec` in a pty (`portable-pty`); VT emulation (`alacritty_terminal`), GPUI view
- `crates/skie-app` – GPUI application (engine state, pages, UI components)
- `crates/skie-release` – opt-in update check and local crash logs
- `crates/skie-tui` – terminal UI (ratatui) on the same engine, Kubernetes, Quadlet and extension crates; see [its README](crates/skie-tui/README.md)
- `packaging/` – macOS app/DMG, Linux deb/rpm/AppImage, Windows MSI; see [packaging/README.md](packaging/README.md)

Lists (containers, images, pods, volumes, networks) sort by clicking a column header and support multi-select with bulk start/stop/remove. **Prune…** on each of them removes what is not in use, after asking: stopped containers and pods, untagged or all unused images, unused volumes and networks. Long-running operations appear on the Tasks page. The UI updates live from Podman's `/libpod/events` stream, with a slow fallback poll.

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|processes|kube|inspect|terminal]` / `SKIE_OPEN=run:<image>` / `SKIE_OPEN=palette[:query]` / `SKIE_OPEN=build` / `SKIE_OPEN=image:<ref>` (tag & push) / `image-detail:<ref>` / `image-load` / `volume:<name>` / `network:<name>` / `pod-create` / `play-kube` / `volume-create` / `network-create` / `setup` (the first-run checklist) / `troubleshooting` open a view directly; `SKIE_CONFIG_DIR=<dir>` keeps settings out of your real config dir; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Troubleshooting

When Podman cannot be reached, **Troubleshoot** (also in Settings, the Help menu and the command palette) checks every step of the way to it: the `podman` program, the machine and each socket. It names the first thing that is wrong and offers what helps, such as starting or restarting the machine. The report below it can be copied or saved for an issue; Skie sends it nowhere.

## Containers

A container's page can **Pause** it (its processes freeze but keep their memory), **Resume** it, and **Kill** it when it does not react to Stop. Start, stop and restart work on a paused container too. **Rename** changes its name, **Save as image** keeps its files and settings (not its volumes) as a new image, **Limits** changes its memory and CPU limits and its restart policy, **Copy files** copies files and folders out of it and into it (running or not; nothing is replaced unless you ask for it), the **Processes** tab lists what runs in it, and the **Kube** tab has it as Kubernetes YAML to copy or save.

A published port is a link that opens it in the browser, in the list and on the container's page. The page also lists the **networks** the container is in, with its address in each; it can be connected to others and disconnected while it runs, unless it uses the engine's own network or shares its pod's. A container with a **health check** shows Healthy, Unhealthy or Starting instead of Running, and its page says what the check runs, what it last printed and how often it failed; **Check now** runs it.

The dashboard's **Disk** card shows how full the engine's disk is. **Measure** adds what images, containers and volumes take up, and how much of that nothing uses.

**Secrets** keeps passwords, tokens and keys out of images and container settings. Create one from a typed value or a file, then name it in the run form under More options: `NAME` gives the container the file `/run/secrets/NAME`, `VARIABLE=NAME` an environment variable. Values cannot be shown again, only replaced. Existing containers keep the old value in files and get the new one in variables when they next start; after a secret is deleted, containers with it in a variable cannot start.

**Attach** (a tab on containers that were started with a terminal; `T` in `skie-tui`) shows the main process itself, where **Terminal** opens a new shell next to it. Its recent output comes first, every key goes to it, and leaving the page leaves it running.

## Image workflows

- **Pull** shows per-layer byte progress (streamed from the Docker-compatible `/images/create` endpoint, the one that reports sizes).
- **Tag / Push** (Images → row action): add a name to an image, or push it to a registry with progress. Optional username/password are sent as `X-Registry-Auth` for that push only and never stored; leave them empty to use the credentials saved on the Registries page (system keychain), else the engine's `podman login` credentials. "Skip TLS verification" is for plain-HTTP/self-signed registries such as a local `registry:2`.
- **Image page** (click an image's name): names and the containers using it, **History** (the build steps, with what each added) and the inspect JSON.
- **Save** (image page, or select several in the list): writes a `docker-archive` file that Skie, `podman load` and `docker load` read. All names of an image are kept.
- **Load / Import** (Images): load such archives, or turn a tar of files into a one-layer image. **Export** on a container's page writes that tar (without its volumes).
- Archives are streamed, so size does not matter, and written to a temporary file first: a failed save never leaves half a file or replaces a good one.
- **Build** (Images → Build image): choose a context folder (native picker or a typed path), optional Containerfile path, tags, build args, target stage, platform and `--no-cache`. The context is tarred to a temp file (honouring `.containerignore`/`.dockerignore`) and POSTed to `/libpod/build`; the log streams into the page.
- **Multi-platform images**: give Build several platforms (`linux/arm64, linux/amd64`) to get one image for all of them. Its page lists the platforms, and pushing it sends every one. Building steps that run programs of another architecture needs emulation in the engine; a Podman machine on Apple silicon has it for amd64. Such an image cannot be saved to a file.
- **Run** form: ports, env, command, volumes (`/host/path:/ctr[:ro]` bind or `name:/ctr` named), network (default/host/none/any user network), restart policy, memory and CPU limits, interactive terminal, remove-on-exit. **More options** adds entrypoint, working directory, user, hostname, DNS servers, extra hosts, secrets, capabilities, read-only filesystem, no-new-privileges and privileged.

All of these stream through `skie-podman`'s own incremental reader (`stream.rs`), separate from the buffered request client in `http.rs`.

## Pods, volumes and networks

- **Pods** – create (name, port mappings, and optionally move existing containers in: Podman can't re-parent a container, so each is recreated inside the pod with its image, command, env, labels and mounts, then the original is removed — volumes are kept). The pod page lists its containers, shows `inspect`, and generates Kubernetes YAML (optionally with a Service) that you can copy or save. **Play Kube** creates pods from pasted YAML or a file.
- **Volumes** – create (name, driver, labels), **Measure sizes** (Podman reads every file for it, so only when asked) with sorting by size, details with the containers using the volume, `inspect`, **Export** to a tar file and **Import** from one (needs Podman 5.6; files with the same names are replaced, after asking), and *Prune unused* (click twice to confirm).
- **Networks** – create (name, driver, subnet/gateway, DNS and its servers, internal, IPv6, labels), change the DNS servers later (running containers use new ones at once), details with attached containers, `inspect`, and *Prune unused*.

## Compose, registries, stats

- **Compose** page: containers are grouped by their `com.docker.compose.project` / `io.podman.compose.project` label. Start, stop, restart and remove use the API; Up and Down run `podman compose` (needs `docker-compose` or `podman-compose`; Skie can download the former).
- **CLI Tools** page: shows which `docker-compose` and `kubectl` Skie uses and their versions, and installs, updates and removes copies of its own in `~/.skie/bin`. They come from the projects' own download servers over HTTPS and are only installed if they match the SHA-256 published there. Skie uses its own copy before any other, never changes programs installed outside that folder, and asks for the newest versions only when you press **Check for updates** or install one.
- **Choose tag…** next to **Pull image**, and **Tags…** on a search result, list the tags the image has in its registry (any registry, with your login if you saved one): `latest`, then the newest versions, then variants and pre-releases. Type to filter, click one to pull it.
- **Registries** page: search Docker Hub / Quay and pull from the results; save registry credentials in the system keychain (only the registry/username index lives in `~/.skie/registries.json`). An extension can keep logins too: pick it next to **Keep it in**, or let it bring its own; for a registry with both, yours is used. Stored credentials are sent as `X-Registry-Auth` on pulls. On Linux the keychain backend is the kernel keyutils store for now.
- **SSH engines**: use Podman on another machine through the system's OpenSSH client, from the **Connections** page of either app. Log in with a key (a file, with or without a passphrase, or the SSH agent) or a password. Everything works as it does locally: lists, live logs, events, shells, builds and Compose. A new server is trusted by its fingerprint, and an engine is read-only until you allow changes. `~/.skie/connections.json` stores where the engines are and which key file they use, never a password or key; passwords and passphrases can be remembered in the system keychain. The [terminal app's README](crates/skie-tui/README.md) has the details.
- **Stats**: CPU, memory and network charts on a running container's Summary tab, and engine-wide usage on the Dashboard. Sampled every 2 s from `/libpod/containers/stats?stream=false` while those pages are open.

Live tests against a real Podman (create `skie-live-*` throwaway resources and remove them): `cargo test -p skie-podman --test live -- --ignored --test-threads=1`.

## Extensions

JavaScript (QuickJS) and WASM (wasmtime component) extensions use a Podman Desktop-style `package.json` and load from `~/.skie/extensions`. Install them from a folder or an OCI image, enable/disable them, edit their settings, and sign in and out of the accounts they keep on the Extensions page. An extension can also check images for problems, shown on the image's page. See [docs/extensions.md](docs/extensions.md).

## Distribution

```bash
packaging/macos/build-app.sh && packaging/macos/make-dmg.sh   # dist/Skie.app and a DMG
```

Linux (`.deb`/`.rpm`/AppImage), Windows (MSI), signing/notarization env vars and the GitHub Actions
workflows are described in [packaging/README.md](packaging/README.md). CI runs fmt, clippy and tests on
macOS and Linux; pushing a `v*` tag builds and attaches release artifacts.

## Privacy: updates and crash logs

Skie makes no network requests of its own except those you trigger. Two opt-ins live in
`~/.skie/privacy.json` (both default to `false`): `check_updates` asks GitHub's releases API whether a
newer version exists and only shows a notice (nothing is downloaded or installed), and `crash_reports`
is reserved for a future uploader. Panics are always written to `~/.skie/crashes/` locally.

## Accessibility

Text scales with cmd/ctrl `=` / `-` and resets with cmd/ctrl-shift-`0` (or `SKIE_TEXT_SCALE=1.25`). Everything clickable is reachable with Tab and activated with Enter or Space, and text colours meet WCAG AA in both themes (checked by tests). Known gaps are listed in
[docs/accessibility.md](docs/accessibility.md).
## Kubernetes

Skie runs its own **local Kubernetes cluster**, like OrbStack: press **Enable Kubernetes** on the Kubernetes page and it starts a single-node [k3s](https://k3s.io) in a privileged container inside your Podman machine (or directly on Linux). The API is published on `127.0.0.1:6443` only, state lives in the `skie-k3s-data` volume (so Stop/Start keep your workloads), and a `skie` context is merged into your kubeconfig (`$KUBECONFIG`'s first file, else `~/.kube/config`; a one-time `.skie-backup` copy is kept and your `current-context` is never changed). Delete removes the container, its data and the context.

- **First run:** pulls the k3s image (~80 MB). Rootless Podman machines don't delegate the `cpuset` cgroup controller to the user session, which Kubernetes needs, so Skie asks once (*"Update machine and restart"*), adds it to the machine's `user@.service.d` drop-in and restarts the machine. Running containers stop during that restart; it is not needed again.
- **Local images:** the image page has **Load into Kubernetes**, which streams the image into the cluster's containerd, so pods can use it with `imagePullPolicy: IfNotPresent` (or `Never`) and no registry.
- **Services on localhost:** the Services tab has **Forward**, which runs `kubectl port-forward` on `127.0.0.1` (port 80 becomes 8080, 443 becomes 8443, a busy port falls back to a free one). Active forwards are listed with **Open** and **Stop** and end when you quit Skie.

The page also browses and manages **any** cluster in your kubeconfig, but only after you click its context. It drives clusters through `kubectl` (so exec plugins, OIDC and cloud auth work as usual); every call pins `--context=<your choice>` and the object's own namespace, nothing polls, and Skie never uses kubectl's implicit current context. "Make default" runs `kubectl config use-context` on request. Needs `kubectl` on `PATH` (or in `/usr/local/bin`, `/opt/homebrew/bin`), or from the CLI Tools page.

- **Browse:** pods, deployments, jobs, cron jobs, services, ingresses, config maps, secrets, volume claims, nodes and namespaces.
- **Contexts:** **Edit** gives a context another name or default namespace, saves it as a copy, or deletes it (its cluster and user stay in the kubeconfig). kubectl makes the change, so other tools see it too. **Make default** sets kubectl's own current context.
- **Edit:** the YAML of any object can be edited and saved to the cluster, which refuses it if somebody else changed the object meanwhile. A secret can be edited while its values are shown.
- **Inspect:** click any name for its YAML, `describe` output (with events) or, for pods and jobs, the last 500 log lines of all containers. A pod's logs can be narrowed to one container, and **Before the last restart** shows why a crashing one crashed. A pod also has a **Terminal**: a shell through `kubectl exec`, in any of its containers. A secret's values are left out of its YAML until you press **Show values** (they are base64, as Kubernetes keeps them).
- **Manage:** delete anything listed except nodes (a second click confirms), scale a deployment with − / +, rolling-restart it, create namespaces. `default` and `kube-*` namespaces can't be deleted from here, nodes are read-only, and object names are validated so they can never be read as flags.
- **Apply YAML:** paste any manifest, pick a namespace, **Dry run** (`--dry-run=server`), then **Apply** with a confirming click.
- **Deploy a Podman pod:** pick a pod (YAML comes from `/libpod/generate/kube`), pick a namespace, optionally dry run, then deploy with a second click.

## Quadlets

The **Quadlets** page manages [Podman Quadlets](https://docs.podman.io/en/latest/markdown/podman-systemd.unit.5.html): the `.container`, `.pod`, `.volume`, `.network`, `.kube`, `.image` and `.build` files that systemd turns into services. It lists every quadlet with its unit and live state (`active/running`, `failed`…), and lets you start, stop, restart and delete them, create one from a starter template, edit the file with live linting, and read its **Generated unit** (what Podman's generator produces), `systemctl status` and journal logs.

Quadlets live where systemd runs. On Linux that is your own user session (`~/.config/containers/systemd`); on macOS and Windows the host's Podman client has no `quadlet` command, so Skie runs the same operations inside the running Podman machine over `podman machine ssh`. Saving writes the file and runs `systemctl --user daemon-reload`, then asks Podman's generator for any complaints about it. Nothing polls: the list reloads when you open the page, after each action and on Refresh.

## Docker compatibility

The **Docker Compatibility** page probes `$DOCKER_HOST`, `/var/run/docker.sock` and the usual Docker Desktop / Colima / Rancher Desktop / OrbStack sockets with `GET /version` and tells you whether `docker` talks to Podman, a real Docker engine, or nothing, with copy-paste steps (`sudo podman-mac-helper install` on macOS, `podman.socket` + `podman-docker` on Linux). Detection is read-only; real Docker daemons are collected in `docker_compat::Compat::docker_engines()` so the engine abstraction can target them later.
## Background mode

Like Podman Desktop, Skie can keep working with its window closed. A tray (menu bar) icon shows Podman's status — hollow ring when the engine is down, filled when it is running — with a menu to show the window, start or stop each Podman machine, and quit. Closing the window leaves Skie running: the engine, pulls, pushes, builds and Kubernetes port-forwards carry on, and reopening the window shows them again.

To get the window back, use the tray, the dock on macOS, or start Skie again: there is only ever one Skie per user, and starting it a second time brings the first one forward.

Optional **start at login** installs a launchd agent (macOS), an XDG autostart entry (Linux) or a `Run` registry value (Windows), with **start hidden** to open no window (`skie --background`). While Skie isn't focused you get a desktop notification when a long task finishes or fails and when Podman stops. All of it is under **Settings → Background**.

Two things are different on Linux:

- The tray icon is a StatusNotifierItem, which KDE, Xfce, Cinnamon and others show. GNOME needs its AppIndicator extension. Without a tray Skie still runs in the background and says so the first time; start it again to get the window back.
- The UI library ends its event loop with the last window, so Skie restarts itself without one. A task, transfer or port-forward would not survive that, so while one runs, closing the window minimises it instead.

## Settings, themes and shortcuts

Preferences (appearance, Podman binary / API socket overrides, proxy, refresh interval, startup page, background mode) are edited on the **Settings** page and saved to `settings.json` in the OS config directory (`~/Library/Application Support/skie` on macOS, `~/.config/skie` on Linux). Appearance is *System* (follows the OS, live), *Light*, *Dark* or *Pastel neon*, and the terminal UI follows it too; every color goes through `theme.rs` tokens, which resolve against the active palette.

**Proxy** has three choices, in both apps. *System* uses the proxy from the environment Skie was started in, else the one set on this computer (macOS, Windows and GNOME; a proxy script cannot be used). *Manual* uses the addresses you type, and *No proxy* connects directly. It applies to the `podman` commands Skie runs and to Skie's own downloads. Podman copies it into a machine when the machine starts, so restart a running one from Skie after a change.

| Shortcut (⌘ on macOS, Ctrl elsewhere) | Action |
| --- | --- |
| ⌘K / ⌘⇧P | Command palette: fuzzy search over pages, container/image actions, appearance, and extension commands (↑/↓, Enter, Esc) |
| ⌘1 … ⌘9, ⌘0, ⌘⇧1 … ⌘⇧8 | Go to the 1st–9th, 10th and 11th–18th sidebar page |
| ⌘, | Settings |
| ⌘F | Focus the list search box |
| ⌘R | Refresh now |
| ⌘A, ⌘C | Select all, copy the selection (in logs, inspect output and other text blocks) |
| ⌘Q | Quit |
| ⌘W, ⌘M, ⌃⌘F (macOS) | Close, minimise, or toggle full screen for the window |
| ⌘H, ⌥⌘H (macOS) | Hide Skie, hide the other apps |

On macOS the menu bar offers all of these, plus the Edit menu (which also works in the container terminal), a **Go** menu with every page, and **Window › Show Skie**. **Settings…** and **Show Skie** also work while Skie runs in the background with no window.

## Tests

`cargo test --workspace` runs the logic tests plus GPUI tests in `crates/skie-app/src/gpui_tests.rs`. Those boot the real `Engine` and `Skie` views on gpui's test platform against a scripted fake Podman API on a unix socket (`test_support.rs`), so they click real elements (found through `debug_selector`), type into inputs, send shortcuts, and assert on the requests the fake saw. They never touch your Podman, `~/.skie` or settings.
