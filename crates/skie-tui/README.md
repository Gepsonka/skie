# skie-tui

Terminal UI for [Skie](https://github.com/Gepsonka/skie), a Podman and Kubernetes manager.
Built with [ratatui](https://ratatui.rs).

## Setup

skie-tui is a crate in the [Skie](https://github.com/Gepsonka/skie) workspace and shares its
engine, Kubernetes and Quadlet clients (`skie-podman`, `skie-kube`, `skie-quadlet`) with the GUI:

```sh
git clone https://github.com/Gepsonka/skie
cd skie
cargo run -p skie-tui                        # or: cargo build --release -p skie-tui
cargo install --path crates/skie-tui --locked  # puts skie-tui on PATH (~/.cargo/bin)
```

Building it needs none of the GUI's system libraries. Prebuilt archives: see [Updates](#updates).

Podman must be installed and, on macOS and Windows, a machine must be running. The engine is
found the same way as in the GUI (`CONTAINER_HOST`, then the default machine's socket, then the
native Linux sockets).

## Using it

| Key                              | Action                                  |
| -------------------------------- | --------------------------------------- |
| `Tab`/`Shift-Tab`, `h`/`l`       | Switch page                             |
| `1`-`8`                          | Jump to a page                          |
| `j`/`k`, arrows, `g`/`G`         | Move in a list                          |
| `s` / `x` / `r`                  | Start / stop / restart a container (`r`: not pods); start / stop a pod or machine |
| `d`, then `y`                    | Remove the selected row (asks first)    |
| `Enter`/`o`, `i`                 | Open a container's logs / inspect; inspect a pod, volume or network |
| `n`                              | New: run a container, create a pod, volume or network |
| `Enter`/`r` (Images)             | Run a container from the selected image |
| `P` (Volumes, Networks)          | Prune everything unused (asks first)    |
| `/`                              | Filter (`Enter` keeps it, `Esc` clears) |
| `R`, `F5`                        | Refresh now                             |
| `p` (Images)                     | Pull an image (type a reference, `Enter`) |
| `L` (Images)                     | Load the image into the local Kubernetes cluster |
| `?`                              | Key reference for the current page      |
| `U`                              | Check for a newer skie-tui; press again to install it (see [Updates](#updates)) |
| `q`, `Esc`, `Ctrl-C`             | Quit                                    |

In a container's detail view: `Tab` (or `l`/`i`) switches between logs and inspect, `j`/`k`,
`PgUp`/`PgDn`, `g`/`G` scroll, `f` toggles following the log, `q`/`Esc` goes back. Logs stream live
(last 1000 lines first, 5000 kept) and have terminal escape codes stripped.

All eight pages are implemented (list, filter, create, inspect and the actions above). Removing a pod removes its containers too (the prompt says
so). Removing an image, volume or network is not forced, so one that is still in use is refused
with a message. Pruning volumes deletes their data, which the prompt says.

Forms (`n`): `Tab`/`Shift-Tab` or arrows move between fields, `Space` flips a toggle, `Ctrl-U`
clears a field, `Enter` submits and `Esc` cancels. A mistake is shown in red and the form stays
open. Lists are comma-separated (`8080:80, 9090:90`, `KEY=value, OTHER=value`, `/host:/ctr:ro,
name:/ctr`). Running a container pulls its image first if the engine does not have it. The list updates
live from Podman's event stream, with a 30 s fallback refresh.

## Layout

| Module       | Role                                                                       |
| ------------ | -------------------------------------------------------------------------- |
| `engine`     | Background threads that talk to Podman; the UI only sees messages.         |
| `app`        | State and event handling; the only place state changes.                    |
| `list`       | Selection, filter and prompts shared by every list page (pure).            |
| `containers`, `images`, `pods`, `volumes`, `networks` | Each page's rows and actions (pure, no terminal needed). |
| `local_cluster`, `cluster_worker` | The local k3s card's state and keys, and the thread that runs it. |
| `quadlets`, `quadlet_worker` | The Quadlets page's rows and keys, and the thread that runs `skie-quadlet`. |
| `editor`     | Edits text in `$VISUAL` / `$EDITOR` on a private temporary file.           |
| `fmt`        | Sizes and ages for display.                                                |
| `form`, `forms` | Generic form state; the concrete forms and their parsing (pure).      |
| `ui`         | Pure rendering from state to widgets, tested on `TestBackend`.             |
| `event`      | Merges terminal input and engine reports into one stream.                  |
| `page`       | The top-level pages shown in the tab bar.                                  |
| `update`     | Release check, signature/checksum verification and self-replacement.      |
| `cli`        | The command line (`update`, `update-checks`, `--version`).                 |
| `main.rs`    | Error reporting, thread and terminal setup, and the update subcommands.    |

Everything but `main.rs` is testable without a TTY or an engine.

## Lints and checks

skie-tui follows the workspace's toolchain (`rust-toolchain.toml`), formatting and lint policy
(`[workspace.lints]` in the root `Cargo.toml`, `clippy.toml`, `deny.toml`); see the root
[README](../../README.md#linting). From the repository root:

```sh
cargo fmt --all --check
cargo clippy -p skie-tui --all-targets --locked -- -D warnings
cargo test -p skie-tui --locked
```

A test against a real Podman is opt-in: `cargo test -p skie-tui --test live -- --ignored`.
Stray prints would corrupt the screen, so `print_stdout` is flagged outside tests, as are
panicking constructs (`unwrap`, `expect`, `panic!`, indexing).

## Updates

A release has one archive per platform, `skie-tui-<version>-<target>.tar.gz` (`.zip` on
Windows) for `x86_64`/`aarch64-unknown-linux-gnu`, `x86_64`/`aarch64-apple-darwin` and
`x86_64-pc-windows-msvc`, each holding a `skie-tui-<version>-<target>/` folder with the executable
and this README, plus `SHA256SUMS.txt` and its signature `SHA256SUMS.txt.sig`.

Skie's release workflow (`.github/workflows/release.yml`) builds these archives next to the
desktop installers, so a Skie release and a skie-tui release are the same thing, with the same
version. Copies built before the move into this repository check the former
[Gepsonka/skie-tui](https://github.com/Gepsonka/skie-tui/releases) repository instead.

**Checking** is off by default. Press `U` to check once, or turn on the check at startup:

```sh
skie-tui update-checks on     # saved as {"check_updates": true} in ~/.skie/tui.json
SKIE_TUI_CHECK_UPDATES=1 skie-tui   # or 0: overrides the file for one run
```

A check is one `GET https://api.github.com/repos/Gepsonka/skie/releases/latest` through `curl`
(no TLS library is linked; `SKIE_TUI_UPDATE_REPO=owner/name` points it elsewhere). Drafts and
prereleases are ignored. A newer release shows as a note in the top-right corner, and nothing is
downloaded until you ask.

**Installing**: press `U` again (or run `skie-tui update` outside the UI; `skie-tui update
--check` only reports). skie-tui downloads `SHA256SUMS.txt`, its signature and the archive for
the target it was built for, checks the Ed25519 signature against the public key compiled in from
`crates/skie-release/update-key.pub`, checks the archive's SHA-256 against the signed list, unpacks it with the system
`tar` and replaces its own executable: renamed over on Linux and macOS; on Windows the running
`skie-tui.exe` is renamed to `skie-tui.exe.old` (deleted at the next start) and the new one moved
in. The new version runs from the next start. It refuses, and says why, when:

- the build has no public key in `crates/skie-release/update-key.pub` (it then only reports new releases);
- the executable belongs to a package manager (dpkg, rpm, pacman, Homebrew, Nix, snap, Scoop,
  winget, Chocolatey) or to `cargo install`, or is a development build under `target/`;
- the executable or its folder is not writable by you.

**Signing key**: skie-tui uses the desktop app's key, `crates/skie-release/update-key.pub` (base64
of the 32 raw Ed25519 bytes), so one signed `SHA256SUMS.txt` covers both apps. While that file
holds no key, copies only report new releases. Setting it up is in `packaging/README.md`
("Automatic updates"). Changing the key later strands every installed copy on its version, so
treat the private key like a code-signing certificate.

## Kubernetes

The Kubernetes page works through `kubectl`, so every kind of auth your kubeconfig supports works.
It reads `$KUBECONFIG` (or `~/.kube/config`) when first shown and lists the contexts; **nothing
contacts a cluster until you press `Enter` on one**, and every call names its context explicitly
(kubectl's own "current context" is never used or changed). It works with Podman down.

Inside a context: `[` / `]` cycle pods, deployments, jobs, cron jobs, services, ingresses, config
maps, secrets, volume claims, nodes and namespaces; `Enter` on a namespace selects it, on a pod or
a job opens its logs, on anything else its description; `i` describes, `y` shows YAML (a secret's
values are left out), `a` toggles all namespaces, `d` (then `y`) deletes (never nodes, `default` or
`kube-*`), `+` / `-` scale a deployment, `r` rolling-restarts it, `b` goes back to the contexts.
Needs `kubectl` on `PATH`.

### Local cluster

Above the contexts, a card manages Skie's own single-node Kubernetes (k3s), which runs in a
container inside the Podman machine. `e` creates it (or starts it again), `x` stops it keeping its
data, and `D` (then `y`) deletes it with its data and context. Enabling pulls the k3s image the
first time, waits until the API answers, and adds a `skie` context to your kubeconfig without
changing your current context. If the machine does not yet delegate the `cpuset` cgroup controller
the card asks first, because fixing that restarts the machine and stops its running containers.
The API listens on `127.0.0.1:6443` only. On the Images page `L` loads the selected image into the
cluster, so pods can use it with `imagePullPolicy: Never` and no registry. Like the Machines page it
needs no Podman API, only a running machine.


## Machines

On macOS and Windows Podman runs in a VM. The Machines page (`7`) lists them with their state and
size, and `s` / `x` start and stop one, `n` creates one (CPU, memory and disk are checked before
anything runs) and `d` deletes one with its disk. Machines are managed with `podman machine`, not
the API, so the page works exactly when you need it: with Podman down. When the VM is stopped the
status line says so and points here. Each operation runs on its own thread and the engine
connection is retried when it finishes, so the other pages come back by themselves.

## Quadlets

Quadlets are `.container`, `.pod`, `.volume`, `.network`, `.kube`, `.image` and `.build` files that
Podman turns into systemd services. The Quadlets page (`8`) manages them through `skie-quadlet`:
on Linux it runs against this computer's user systemd, and on macOS and Windows inside the running
Podman machine (the host's Podman client has no `quadlet` command). Like Machines and Kubernetes it
does not need the Podman API.

`s` / `x` / `r` start, stop and restart a quadlet's unit. `Enter` shows the file, `u` the unit
Podman generates from it (or why it generates none), `t` its `systemctl status` and `o` its
journal. `n` creates one from a starter template for its kind (`web.container`, `data.volume`, …),
`e` edits it and `d` (then `y`) stops the unit and deletes the file.

`e` hands the terminal to `$VISUAL`, else `$EDITOR`, else `vi` (arguments work: `code -w`), then
saves what you wrote and reloads systemd. The text goes through a `0600` temporary file that is
removed afterwards. An editor that exits with an error, or leaves the text unchanged, saves nothing.
