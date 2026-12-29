# Skie — Podman Desktop, rebuilt in Rust + GPUI

Goal: a fast, native, GPU-rendered desktop app for managing Podman (containers, images, pods,
volumes, networks, machines) that reaches feature parity with the core of
[Podman Desktop](https://podman-desktop.io), without Electron, Node, or a web view.

Skie is a clean-room reimplementation: we match behaviour and UX, we do not copy upstream code.

## Principles

- **Native and light.** One Rust binary, GPUI rendering, no embedded browser. Target: cold start < 500 ms, idle RAM < 150 MB.
- **UI never blocks.** All engine I/O runs on background executors; views render from a cached snapshot.
- **Talk to the engine, not the CLI,** wherever the REST API can do it. The CLI is only used for `podman machine` lifecycle and for features the API lacks.
- **Testable core.** Everything that is not pixels lives in `skie-podman` (and future non-UI crates) and is unit-tested against a fake socket.

## Architecture

```
skie/
├── crates/
│   ├── skie-podman/   libpod REST client (blocking, unix socket), models, `podman machine` helpers
│   ├── skie-app/      GPUI binary: window, navigation, views, theme, app state
│   ├── skie-extensions/ extension host: QuickJS (JS) + WASM, install/enable, config, providers
│   ├── skie-kube/     kubeconfig parser, resource summaries, kubectl runner
│   ├── skie-wasm/     wasmtime component host + WIT API (`wit/extension.wit`)
│   └── (later)
│       ├── skie-engine/     engine abstraction (Podman, Docker-compat, Kubernetes) + event stream
│       └── skie-terminal/   PTY + terminal emulator view (exec / shell into containers)
└── PLAN.md
```

### Data flow

```
 Podman socket ──► skie-podman::Client (blocking, on background executor)
                        │ snapshots
                        ▼
              Engine model (gpui Entity)  ◄── user actions (start/stop/remove…)
                        │ cx.notify()
                        ▼
                 Views (GPUI Render)
```

`Engine` is a single GPUI entity that owns the latest snapshot (`containers`, `images`, …), the
connection state (`Connecting | NoPodman | NoMachine | MachineStopped | Running | Error`) and a poll loop.
Actions run as tracked tasks (`Engine::run_task`) on a background thread, then trigger a refresh.
A dedicated thread keeps `/libpod/events` open (`skie_podman::events::watch`, reconnecting with
backoff); events are debounced into one refresh, and polling only runs every 30 s as a safety net
(every 3 s while the stream is down).

## Milestones

### M0 — Foundation ✅
- [x] git repo, cargo workspace, toolchain pin
- [x] `skie-podman`: HTTP-over-unix-socket client, models, machine helpers, tests
- [x] GPUI app shell: window, sidebar navigation, theme tokens (gpui-component 0.5.1 for inputs/icons)
- [x] Engine model with polling + connection states
- [x] Dashboard, Containers, Images, Pods, Volumes, Networks, Podman Machines pages
- [x] Start/stop/restart/remove for containers and pods; remove for images, volumes, networks

### M1 — Daily-driver basics 🚧
- [x] Search/filter on every list
- [x] Container details: summary, logs, inspect JSON
- [x] Pull image (blocking, with in-band error reporting)
- [x] Run image form: name, ports, env vars, command
- [x] Extension host (QuickJS, Podman Desktop-style API subset) + Extensions page — see docs/extensions.md
- [x] Podman machine create/remove, resources (CPU/RAM/disk), set default
- [x] Container terminal (exec) and streaming logs (follow) — `skie-terminal`; logs follow with auto-scroll, copy and reattach on restart; terminal has colors, scrollback, selection, paste, resize
- [x] Attach to the main process of a container that has a terminal (Attach tab; `T` in the terminal app); leaving it never stops it
- [x] Pull with per-layer progress, tag, push (with progress, optional credentials), build from Containerfile (context tar, build args, streamed log)
- [x] Run form: volumes (bind/named), network, restart policy, memory/CPU limits
- [x] Run form, more options: interactive terminal, entrypoint, working directory, user, hostname, DNS, extra hosts, capabilities, read-only, privileged (`run_options.rs`)
- [x] Sort (name/status/age/size) and multi-select with bulk start/stop/remove on every list
- [x] Task manager for long-running operations (Tasks page, sidebar indicator, failure toasts)
- [x] Events stream (`/libpod/events`) with reconnect; polling demoted to a 30 s fallback

### M2 — Parity with Podman Desktop core
- [x] Pods: create (name, ports, adopt existing containers), details (containers, inspect), "Generate Kube" (view / copy / save), "Play Kube" (paste or open a file)
- [x] Image page (summary, history, inspect); save one or more images, load archives, export a container, import a filesystem (`archives.rs`, `skie-podman/src/archive.rs`)
- [x] Multi-platform images: build for several platforms, view, push, delete (`manifests.rs`)
- [x] Secrets: list, create (typed or from a file), replace, delete, use in the run form (`secrets.rs`)
- [x] Rename and commit containers, list their processes (`container_tools.rs`); disk usage on the dashboard (`disk.rs`)
- [x] Kubernetes YAML of a single container (Kube tab)
- [x] Networks of a container: connect, disconnect, addresses; its health check; published ports open in the browser (`connections.rs`)
- [x] Volume sizes in the volume list and on the volume page, measured when asked (`disk.rs`)
- [x] Troubleshooting page: checks each step of the way to the engine, restarts the machine, writes a report (`trouble.rs`, `skie-podman/src/diagnostics.rs`)
- [x] Pause, resume and kill containers (container page and palette); start, stop and restart work on paused ones
- [x] Prune on every list: stopped containers and pods, untagged or all unused images, unused volumes and networks (`prune.rs`)
- [x] Volumes & networks: create, details (inspect, used-by containers), prune
- [x] Change a network's DNS servers, and choose them when it is created (`networks.rs`)
- [x] CLI Tools page: install, update and remove Skie's own `docker-compose` and `kubectl`, checked against their published SHA-256 (`tools.rs`)
- [x] Change a container's memory and CPU limits and restart policy (`limits.rs`)
- [x] Copy files and folders between this computer and a container (`files.rs`)
- [x] Volumes: export to a tar file and import from one (`archive.rs`, Podman 5.6)
- [x] Compose: detect `compose` projects from labels, group containers, up/down (via `podman compose`) and start/stop/restart/remove (API)
- [x] Registries: credentials (system keychain), `X-Registry-Auth` for pull/push, search Docker Hub / Quay, pull from search
- [x] Container stats (CPU/mem/network charts) and dashboard resource usage (polled)
- [x] Kubernetes: contexts, deploy pod to cluster, list resources (`skie-kube`, `kubectl`-backed; see README)
- [x] Kubernetes jobs, cron jobs, ingresses, config maps, secrets (values hidden until asked) and volume claims (`skie-kube/src/objects.rs`)
- [x] Shell in a Kubernetes pod (Terminal view of a pod; `t` in the terminal app), in any of its containers, through `kubectl exec` in a pseudo-terminal
- [x] Edit a Kubernetes object's YAML and save it to the cluster, in both apps
- [x] Choose the container of a pod's logs, and read those from before its last restart, in both apps
- [x] Edit, copy and delete kubeconfig contexts (name and default namespace), in both apps
- [x] Kubernetes manager: inspect YAML / describe / logs, delete, scale, rolling restart, namespaces, apply YAML with dry run
- [x] Local Kubernetes cluster (k3s in the Podman machine): enable/start/stop/delete, `skie` kubeconfig context, cgroup delegation fix, load local images, port-forward services to localhost (`skie-kube::cluster`, `portforward`)
- [x] Quadlet manager (`skie-quadlet`): list, create from templates, edit with lint, start/stop/restart, delete, generated unit, status, logs; Linux locally, macOS/Windows inside the Podman machine
- [x] Settings: appearance (light/dark/system), engine paths, proxy, preferences persistence (`settings.json` in the OS config dir; polling interval + startup page too)
- [x] Docker compatibility mode status/guidance + real Docker engine detection (`skie_podman::docker_compat`); toggling stays manual (needs root)
- [x] Onboarding: detect/install Podman (install guidance), create the first machine
- [x] Extensions: providers API (Dashboard card), `contributes.configuration` (Settings UI, persisted), `contributes.menus` on container/image rows, clickable status area, enable/disable (persisted), install from folder or OCI image, uninstall
- [x] WASM extension kind (wasmtime component model + WIT host API, `skie-wasm`), alongside the JS host
- [x] Background mode: tray/menu bar icon with status and machine start/stop, keep running after the window closes, start at login (+ hidden), desktop notifications for finished/failed tasks (`background.rs`, `tray.rs`; on Linux a StatusNotifierItem)
- [x] One Skie per user: starting it again brings the running one forward (`instance.rs`)
- [x] `when` clauses in `contributes.menus` (`skie-extensions/src/when.rs`; documented in docs/extensions.md)
- [x] Extension tray items: `tray.registerMenuItem` (JS), shown in the tray menu, check items, click runs a command (docs/extensions.md)
- [x] WASM guests: tray items (`set-tray-item`) and config-change events (`configuration-changed`), WIT 0.2.0
- [x] zstd extension image layers (`ruzstd`, pure Rust, size-capped)
- [x] Extension registry suggestions (`registry.suggestRegistry`, Registries page; WASM `suggest-registry`)
- [x] Extensions follow-ups: authentication providers and registry credential providers (JS + opt-in WASM services WIT)
- [x] Remote Podman engines over SSH: one login (key, passphrase or password, through OpenSSH's askpass) behind a private local socket, so everything that works locally works remotely (`tunnel.rs`, `askpass.rs`); unknown servers are trusted by fingerprint; read-only until changes are allowed

### M3 — Polish & distribution
- [x] Light + dark themes (System follows the OS live), keyboard shortcuts, command palette (extension commands included)
- [x] Scalable text (cmd/ctrl `=`/`-`, reset with cmd/ctrl-shift-`0`, `SKIE_TEXT_SCALE`); accessibility audit with remaining gaps in [docs/accessibility.md](docs/accessibility.md) (keyboard focus and WCAG AA contrast are done and tested; screen-reader support depends on GPUI)
- [x] Packaging scripts in `packaging/`: macOS `Skie.app` (arm64/universal) + DMG + env-driven signing/notarization; Linux `.deb`/`.rpm` (nfpm), AppImage recipe, `.desktop`; Windows MSI (cargo-wix). Installer dry runs have exercised all three platforms on real runners. See [packaging/README.md](packaging/README.md)
- [x] GitHub Actions: CI (fmt, clippy `-D warnings`, tests on macOS + Linux + Windows) and a tag-driven release workflow with manual and pull-request packaging dry runs
- [x] Opt-in update checks and automatic installation (GitHub releases API, signed update manifests) and local panic logs (`crates/skie-release`); crash upload is a stub, off by default
- [x] GPUI test harness (`gpui_tests.rs` + `test_support.rs`): real `Engine`/`Skie` views against a fake Podman socket; covers navigation, shortcuts, palette, container/bulk actions, forms, settings, tasks
- [x] GPUI tests for the remaining pages: machines (a fake `podman` CLI in `test_support/fake_cli.rs` that records calls, so no test touches a real machine), the container terminal (a hijacked exec session on the fake engine, keystrokes round-trip) and the play-kube form; compose, extensions, Kubernetes, Quadlets and registries were covered already, and the Registries credentials tab now runs against an in-memory keychain (`keychain.rs`: save, remove, validation, pull sends the stored credential only to its registry)
- [x] Shortcuts reach every page: ⌘1–9, ⌘0 (10th), ⌘⇧1–8 (11th–18th)
- [x] Selectable text in container logs, inspect output, YAML, Quadlets and build output (`selection.rs`)
- [x] macOS menu bar (`menu.rs`): Skie, Edit, View, Go, Window and Help menus with the standard shortcuts (⌘W, ⌘M, ⌘H, ⌥⌘H, ⌃⌘F); items grey out when nothing handles them, and a test checks that none is dead
- [x] Windows named-pipe transport (`skie-podman/src/transport.rs`): builds and passes the workspace tests on Windows, and talks to a WSL Podman machine
- [x] Windows: MSI builds end to end with WiX 3 + cargo-wix (`dist/Skie-<v>-x86_64.msi`), CI job (clippy + tests), GUI subsystem with the icon embedded, no flashing child consoles
- [x] Custom title bar (drag, minimise, maximise/restore, close) on Windows/Linux; macOS keeps its traffic lights
- [x] Strict linting: clippy all/pedantic/nursery/cargo + restriction lints, rustdoc, cargo-deny, machete, typos, taplo, ruff, actionlint, shellcheck, PSScriptAnalyzer (see README)
- [x] Real icon artwork (`packaging/assets/gen_icon.py`: container cube + sparkle)
- [x] Choose a tag to pull from the ones the image has in its registry, newest versions first, in both apps
- [x] Registry logins from extensions are listed, used for pull/push/search, and can be made with a registry provider, in both apps
- [x] Accounts that extensions keep: who is signed in, signing in where another extension asks for it, signing out, in both apps
- [x] Proxy of the computer, typed or none, for Podman and every download, in both apps
- [x] New Podman machines from an image of your own, and with user-mode networking on Windows, in both apps
- [x] Image checks by extensions (`imageChecker`): a Checks tab on an image, in both apps
- [x] Terminal UI on par with the desktop app (`skie-tui`): every page (dashboard, containers, pods, images, volumes, networks, Kubernetes, machines, Quadlets, Compose, secrets, registries, Docker, troubleshooting, tasks, extensions, settings), an action menu, a command palette and a key reference made from one table of keys, so everything can be done from the keyboard; settings, registry logins and extensions are shared with the desktop app
- [ ] Real signing identities/secrets and a manual dry run of the release workflow on the release-candidate commit (`gh workflow run release.yml --ref main`; pushing a tag publishes immediately)
- [ ] Crash report uploader (opt-in; currently only local logs)

## Platform notes

- **macOS (primary dev target):** GPUI renders with Metal; the Xcode *Metal Toolchain* component must
  be installed (`xcodebuild -downloadComponent MetalToolchain`). Podman runs inside a `podman machine`
  VM; its API socket is forwarded to a path under `$TMPDIR` that we discover via `podman machine inspect`.
- **Linux:** GPUI uses Vulkan (blade) + Wayland/X11. Podman socket is `$XDG_RUNTIME_DIR/podman/podman.sock`
  (enable with `systemctl --user enable --now podman.socket`).
- **Windows:** GPUI/Direct3D works; Podman uses named pipes, so `skie-podman` needs a named-pipe transport
  behind the same `Client` API (done, see `transport.rs`). Design note below.

### Design note: Windows named-pipe transport (implemented)

As built: `Client` still holds a `PathBuf`; a `\\.\pipe\...` path is a named pipe. `transport::connect`
returns `Conn`, which is `UnixStream` on unix and, on Windows, an overlapped-I/O wrapper with
read/write timeouts, `try_clone` and a `shutdown` that cancels in-flight I/O and closes the pipe
(so the peer sees EOF, as with a socket). `transport::Listener` is the matching fake-engine server
for tests. `machine inspect` prefers `ConnectionInfo.PodmanPipe.Path`. The notes below are the
original plan.

`skie-podman` today hard-wires `std::os::unix::net::UnixStream` (`http.rs`) and a `PathBuf` socket in
`Client`, so the crate does not even compile on Windows. Plan:

1. Replace `socket: PathBuf` with `enum Endpoint { Unix(PathBuf), Pipe(String) }`; `Client::new`
   keeps accepting a path, `Endpoint::Pipe` is `cfg(windows)`-only. `http::request` takes an
   `Endpoint` and gets a `connect(&Endpoint) -> Result<impl Read + Write>` seam; everything above
   it (HTTP framing, streaming bodies, JSON models) is unchanged.
2. Connecting: a named pipe opened with `OpenOptions::new().read(true).write(true).open(r"\\.\pipe\podman-machine-default")`
   is a plain duplex byte stream, so no extra crates are needed for request/response. Retry on
   `ERROR_PIPE_BUSY` (231) with a short `WaitNamedPipe`/sleep loop.
3. Timeouts and cancellation: `File` handles have no read timeout, so reads run on a helper thread
   with a channel timeout (or switch to overlapped I/O via the `windows-sys` crate if that proves
   too coarse). Streaming endpoints (logs follow, events) need a way to close the handle from
   another thread to unblock the reader (`CancelIoEx`).
4. Discovery: `podman machine inspect` reports `ConnectionInfo.PodmanPipe.Path` (usually
   `\\.\pipe\podman-machine-default`); `machine_socket` should prefer it on Windows. There is no
   native engine on Windows, so `socket_candidates` returns only machine pipes.
5. Tests: the fake-server tests use unix sockets; add a `cfg(windows)` twin using
   `windows-sys` `CreateNamedPipeW`, or abstract the fake behind the same `Endpoint`.
6. Build the Windows MSI in `.github/workflows/release.yml` and run it on a real Windows runner
   (done; the job has no repository-variable gate). Also audit `HOME`, `$TMPDIR` and path
   assumptions (`~/.skie` already falls back to `USERPROFILE`).

## Risks / open questions

- **GPUI maturity.** Public `gpui` on crates.io lags Zed's main; API churn is expected. We pin `gpui` and
  upgrade deliberately. If we need widgets (text input, tables, virtual lists) we'll evaluate
  `gpui-component` once it can share our `gpui` version, rather than hand-rolling everything.
- **Terminal emulation** is the biggest remaining UI-side cost (needs a VT parser such as `alacritty_terminal`). Text input comes from `gpui-component`, pinned to 0.5.1, the last release that builds on `gpui` 0.2.x.
- **Extension compatibility.** Real Podman Desktop extensions bundle Node built-ins and Svelte webviews; the QuickJS host covers the API surface listed in docs/extensions.md, not Node.
- **Windows named pipes** are implemented and tested; **extension ABI compatibility** remains limited to the API surface documented above.
