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

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|inspect]` / `SKIE_OPEN=run:<image>` / `SKIE_OPEN=build` / `SKIE_OPEN=image:<ref>` (tag & push) open a view directly; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Image workflows

- **Pull** shows per-layer byte progress (streamed from the Docker-compatible `/images/create` endpoint, the one that reports sizes).
- **Tag / Push** (Images → row action): add a name to an image, or push it to a registry with progress. Optional username/password are sent as `X-Registry-Auth` for that push only and never stored; leave them empty to use the engine's `podman login` credentials. "Skip TLS verification" is for plain-HTTP/self-signed registries such as a local `registry:2`.
- **Build** (Images → Build image): choose a context folder (native picker or a typed path), optional Containerfile path, tags, build args, target stage, platform and `--no-cache`. The context is tarred to a temp file (honouring `.containerignore`/`.dockerignore`) and POSTed to `/libpod/build`; the log streams into the page.
- **Run** form: ports, env, command, volumes (`/host/path:/ctr[:ro]` bind or `name:/ctr` named), network (default/host/none/any user network), restart policy, memory and CPU limits, remove-on-exit.

All of these stream through `skie-podman`'s own incremental reader (`stream.rs`), separate from the buffered request client in `http.rs`.

## Extensions

JavaScript extensions (Podman Desktop-style `package.json` + CommonJS entry) load from `~/.skie/extensions`. See [docs/extensions.md](docs/extensions.md).
