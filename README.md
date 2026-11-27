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
- `crates/skie-extensions` – extension host (QuickJS for JS extensions; install, enable/disable, settings, providers)
- `crates/skie-wasm` – wasmtime host and WIT API for WASM extensions
- `crates/skie-app` – GPUI application (engine state, pages, UI components)

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|inspect]` / `SKIE_OPEN=run:<image>` open a view directly; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Extensions

JavaScript (QuickJS) and WASM (wasmtime component) extensions use a Podman Desktop-style `package.json` and load from `~/.skie/extensions`. Install them from a folder or an OCI image, enable/disable them and edit their settings on the Extensions page. See [docs/extensions.md](docs/extensions.md).
