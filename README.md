# Skie

A native Podman desktop app written in Rust with [GPUI](https://gpui.rs). See [PLAN.md](PLAN.md) for the roadmap.

## Run

```bash
cargo run            # launches the GPUI app (default member)
cargo test --workspace
```

Requires Podman. If it is missing, Skie shows install instructions; on macOS/Windows with no machine yet, it offers to create one (Podman Machines page: create, edit CPU/memory/disk, set default, remove). The toolchain is pinned in `rust-toolchain.toml`.
GPUI is built with `runtime_shaders`, so no Xcode Metal Toolchain is needed to compile.

## Layout

- `crates/skie-podman` – libpod REST client over the unix socket, models, `podman machine` helpers
- `crates/skie-extensions` – QuickJS extension host
- `crates/skie-app` – GPUI application (engine state, pages, UI components)

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|inspect]` / `SKIE_OPEN=run:<image>` open a view directly; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Extensions

JavaScript extensions (Podman Desktop-style `package.json` + CommonJS entry) load from `~/.skie/extensions`. See [docs/extensions.md](docs/extensions.md).
