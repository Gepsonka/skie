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

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|inspect]` / `run:<image>` / `volume:<name>` / `network:<name>` / `pod-create` / `play-kube` / `volume-create` / `network-create` open a view directly; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Pods, volumes and networks

- **Pods** – create (name, port mappings, and optionally move existing containers in: Podman can't re-parent a container, so each is recreated inside the pod with its image, command, env, labels and mounts, then the original is removed — volumes are kept). The pod page lists its containers, shows `inspect`, and generates Kubernetes YAML (optionally with a Service) that you can copy or save. **Play Kube** creates pods from pasted YAML or a file.
- **Volumes** – create (name, driver, labels), details with the containers using the volume, `inspect`, and *Prune unused* (click twice to confirm).
- **Networks** – create (name, driver, subnet/gateway, DNS, internal, IPv6, labels), details with attached containers, `inspect`, and *Prune unused*.

## Extensions

JavaScript extensions (Podman Desktop-style `package.json` + CommonJS entry) load from `~/.skie/extensions`. See [docs/extensions.md](docs/extensions.md).
