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
│   └── (later)
│       ├── skie-engine/     engine abstraction (Podman, Docker-compat, Kubernetes) + event stream
│       ├── skie-terminal/   PTY + terminal emulator view (exec / shell into containers)
│       └── skie-extensions/ extension host (WASM) for third-party providers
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
connection state (`Connecting | NoPodman | MachineStopped | Running | Error`) and a poll loop.
Actions spawn background work, then trigger an immediate refresh. Later, polling is replaced by
the `/libpod/events` stream.

## Milestones

### M0 — Foundation ✅/🚧
- [x] git repo, cargo workspace, toolchain pin
- [x] `skie-podman`: HTTP-over-unix-socket client, models, machine helpers, tests
- [ ] GPUI app shell: window, sidebar navigation, theme tokens
- [ ] Engine model with polling + connection states
- [ ] Containers, Images, Pods, Volumes, Networks list pages (read-only) + Dashboard
- [ ] Start/stop/restart/remove container actions

### M1 — Daily-driver basics
- [ ] Podman machine management: start/stop, create/remove, resources (CPU/RAM/disk), set default
- [ ] Container details: summary, inspect, logs (streaming), terminal (exec), kube YAML view
- [ ] Pull image (with progress), delete, tag, push, build from Containerfile
- [ ] Run image dialog: name, ports, env vars, volumes, network, command
- [ ] Search/filter, sort, multi-select with bulk actions on every list
- [ ] Toasts / task manager for long-running operations
- [ ] Events stream instead of polling

### M2 — Parity with Podman Desktop core
- [ ] Pods: create, start/stop, details; "Generate Kube" / "Play Kube"
- [ ] Volumes & networks: create, inspect, prune
- [ ] Compose: detect `compose` projects, group containers, up/down
- [ ] Registries: credentials (system keychain), search Docker Hub / Quay, pull from search
- [ ] Container stats (CPU/mem charts) and dashboard resource usage
- [ ] Kubernetes: contexts, deploy pod to cluster, list resources
- [ ] Settings: appearance (light/dark/system), engine paths, proxy, preferences persistence
- [ ] Onboarding: detect/install Podman, create the first machine
- [ ] Docker compatibility mode status/toggle

### M3 — Polish & distribution
- [ ] Light + dark themes, keyboard shortcuts, command palette
- [ ] Accessibility pass, scalable text
- [ ] App bundle + code signing + notarization (macOS), `.deb`/`.rpm`/AppImage (Linux), MSI (Windows)
- [ ] Auto-update, crash reporting (opt-in)
- [ ] Extension API (WASM) for third-party providers (Kind, Minikube, Lima, …)

## Platform notes

- **macOS (primary dev target):** GPUI renders with Metal; the Xcode *Metal Toolchain* component must
  be installed (`xcodebuild -downloadComponent MetalToolchain`). Podman runs inside a `podman machine`
  VM; its API socket is forwarded to a path under `$TMPDIR` that we discover via `podman machine inspect`.
- **Linux:** GPUI uses Vulkan (blade) + Wayland/X11. Podman socket is `$XDG_RUNTIME_DIR/podman/podman.sock`
  (enable with `systemctl --user enable --now podman.socket`).
- **Windows:** GPUI/Direct3D works; Podman uses named pipes, so `skie-podman` needs a named-pipe transport
  behind the same `Client` API (not started).

## Risks / open questions

- **GPUI maturity.** Public `gpui` on crates.io lags Zed's main; API churn is expected. We pin `gpui` and
  upgrade deliberately. If we need widgets (text input, tables, virtual lists) we'll evaluate
  `gpui-component` once it can share our `gpui` version, rather than hand-rolling everything.
- **Text input & terminal emulation** are the biggest UI-side costs (no built-in text field; terminal needs a VT parser
  such as `alacritty_terminal`).
- **Windows named pipes** and **extension ABI** are deferred until the macOS/Linux core is solid.
