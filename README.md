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

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|inspect]` / `SKIE_OPEN=run:<image>` open a view directly; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Compose, registries, stats

- **Compose** page: containers are grouped by their `com.docker.compose.project` / `io.podman.compose.project` label. Start, stop, restart and remove use the API; Up and Down run `podman compose` (needs `docker-compose` or `podman-compose` installed).
- **Registries** page: search Docker Hub / Quay and pull from the results; save registry credentials in the system keychain (only the registry/username index lives in `~/.skie/registries.json`). Stored credentials are sent as `X-Registry-Auth` on pulls. On Linux the keychain backend is the kernel keyutils store for now.
- **Stats**: CPU, memory and network charts on a running container's Summary tab, and engine-wide usage on the Dashboard. Sampled every 2 s from `/libpod/containers/stats?stream=false` while those pages are open.

Live tests against a real Podman (create `skie-live-*` throwaway resources and remove them): `cargo test -p skie-podman --test live -- --ignored --test-threads=1`.

## Extensions

JavaScript extensions (Podman Desktop-style `package.json` + CommonJS entry) load from `~/.skie/extensions`. See [docs/extensions.md](docs/extensions.md).
