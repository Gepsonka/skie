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

Dev helpers: `SKIE_PAGE=containers`, `SKIE_OPEN=container:<name>[:logs|inspect]` / `SKIE_OPEN=run:<image>` / `SKIE_OPEN=palette[:query]` open a view directly; `SKIE_CONFIG_DIR=<dir>` keeps settings out of your real config dir; `cargo run -p skie-podman --example probe [-- --write]` checks the engine.

## Extensions

JavaScript extensions (Podman Desktop-style `package.json` + CommonJS entry) load from `~/.skie/extensions`. See [docs/extensions.md](docs/extensions.md).

## Settings, themes and shortcuts

Preferences (appearance, Podman binary / API socket overrides, proxy, refresh interval, startup page) are edited on the **Settings** page and saved to `settings.json` in the OS config directory (`~/Library/Application Support/skie` on macOS, `~/.config/skie` on Linux). Appearance is *System* (follows the OS, live), *Light* or *Dark*; every color goes through `theme.rs` tokens, which resolve against the active palette.

| Shortcut (⌘ on macOS, Ctrl elsewhere) | Action |
| --- | --- |
| ⌘K / ⌘⇧P | Command palette: fuzzy search over pages, container/image actions, appearance, and extension commands (↑/↓, Enter, Esc) |
| ⌘1 … ⌘9 | Go to the n-th sidebar page |
| ⌘, | Settings |
| ⌘F | Focus the list search box |
| ⌘R | Refresh now |
| ⌘Q | Quit |
