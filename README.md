# Skie

A native Podman desktop app written in Rust with [GPUI](https://gpui.rs). See [PLAN.md](PLAN.md) for the roadmap.

## Run

```bash
cargo run            # launches the GPUI app (default member)
cargo test --workspace
```

Requires Podman (`podman machine start` on macOS/Windows). The toolchain is pinned in `rust-toolchain.toml`.
GPUI is built with `runtime_shaders`, so no Xcode Metal Toolchain is needed to compile.

## Layout

- `crates/skie-podman` – libpod REST client over the unix socket, models, `podman machine` helpers
- `crates/skie-extensions` – QuickJS extension host
- `crates/skie-app` – GPUI application (engine state, pages, UI components)

Lists (containers, images, pods, volumes, networks) sort by clicking a column header and support multi-select with bulk start/stop/remove. Long-running operations appear on the Tasks page. The UI updates live from Podman's `/libpod/events` stream, with a slow fallback poll.

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|inspect]` / `SKIE_OPEN=run:<image>` open a view directly; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Extensions

JavaScript extensions (Podman Desktop-style `package.json` + CommonJS entry) load from `~/.skie/extensions`. See [docs/extensions.md](docs/extensions.md).
