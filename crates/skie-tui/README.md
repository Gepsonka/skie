# skie-tui

Terminal UI for [Skie](https://github.com/Gepsonka/skie), a Podman and Kubernetes manager.
Built with [ratatui](https://ratatui.rs).

## Setup

skie-tui is a crate in the [Skie](https://github.com/Gepsonka/skie) workspace and shares its
engine, Kubernetes and Quadlet clients and extension host (`skie-podman`, `skie-kube`,
`skie-quadlet`, `skie-extensions`) with the GUI:

```sh
git clone https://github.com/Gepsonka/skie
cd skie
cargo run -p skie-tui                        # or: cargo build --release -p skie-tui
cargo install --path crates/skie-tui --locked  # puts skie-tui on PATH (~/.cargo/bin)
```

Building it needs a C compiler (for the JavaScript engine extensions run in) but none of the GUI's
system libraries. Prebuilt archives: see [Updates](#updates).

Podman must be installed and, on macOS and Windows, a machine must be running. The engine is
found the same way as in the GUI (`CONTAINER_HOST`, then the default machine's socket, then the
native Linux sockets).

## Using it

Everything works with the keyboard alone, and nothing has to be learned by heart:

- `?` lists the keys of the current page, `m` opens a menu of everything the page (or the open
  detail view) can do, and the bottom line shows the most useful keys.
- `:` (or `Ctrl-K`) goes to a page, a container, a pod, an image, a volume or a network by name, or
  does something by name.

| Key                              | Everywhere                                        |
| -------------------------------- | ------------------------------------------------- |
| `Tab` / `Shift-Tab`, `h` / `l`   | Next / previous page                              |
| `0`-`9`                          | One of the first ten pages                        |
| `U`                              | Check for a newer skie-tui; again to install it (see [Updates](#updates)) |
| `Esc`                            | Close what is open                                |
| `q`, `Ctrl-C`                    | Quit; `q` asks first if that would cut something off |

| Key                              | In a list                                         |
| -------------------------------- | ------------------------------------------------- |
| `j` / `k`, arrows, `g` / `G`     | Move                                              |
| `/`                              | Filter (`Enter` keeps it, `Esc` clears it)        |
| `S` / `O`                        | Sort by the next column / the other way around    |
| `Space`, `Ctrl-A`                | Mark a row / all rows, to remove several at once (containers and pods: also start, stop and restart) |
| `R`, `F5`                        | Refresh now                                       |

The pages, with the keys that are not obvious from the bottom line:

| Page            | What it does                                                               |
| --------------- | -------------------------------------------------------------------------- |
| Dashboard       | What there is, how busy it is and what it takes up; `P` removes what is not in use |
| Containers      | Start, stop, restart, pause (`z`), kill (`K`), rename (`e`), a shell (`t`), attach to its main process (`T`), open a port in the browser (`b`), health check (`H`), networks (`N` / `D`), save as an image (`c`), change its limits (`L`), copy files out of it (`f`) and into it (`F`), export (`E`), move into a pod (`a`) |
| Pods            | Create, start, stop, play Kubernetes YAML (`Y`), deploy to a cluster (`D`) |
| Images          | Run, pull, search a registry (`f`) and choose a tag of what it finds, list the tags of any image to pull one (`T`), build (`b`), push (`u`), tag (`t`), save and load archives (`w` / `o`), import (`I`), load into the local cluster (`L`) |
| Volumes, Networks, Secrets | Create, look at, remove; export and import volumes; change a network's DNS servers (`e`) |
| Kubernetes      | See [Kubernetes](#kubernetes)                                              |
| Machines        | See [Machines](#machines)                                                  |
| Quadlets        | See [Quadlets](#quadlets)                                                  |
| Compose         | Projects among the containers: start, stop, up (`u`), down (`D`)           |
| Connections     | Saved SSH Podman engines: use (`Enter`), local (`L`), add/edit/remove (`n`/`e`/`d`), startup default (`D`) |
| Registries      | Logins, kept in the system's keychain and shared with the desktop app      |
| Docker          | Who answers `docker` commands, and how to make it Podman                   |
| Tools           | The `docker-compose` and `kubectl` in use: look for newer versions (`u`), install or update Skie's own copy (`i`), remove it (`d`), copy the line that puts it on your `PATH` (`c`) |
| Troubleshooting | Why Podman cannot be reached, and a report to copy or save                 |
| Tasks           | Pulls, builds and the like, with their output                              |
| Extensions      | See [Extensions](#extensions)                                              |
| Settings        | Proxy, colours, first page; shared with the desktop app but the update check |

`Enter` opens a row. A detail view has tabs (`Tab`): a summary that keeps itself current, logs,
processes, history, what extensions that check images found, Kubernetes YAML and `inspect`, depending
on what it is about. `/` finds text in it, `c` copies it, `w` saves it to a file and `f` follows a log. Copying uses the system's own
clipboard program, or asks the terminal (OSC 52) when there is none and over SSH.

In a form, `Tab` or the arrows move between fields, `Space` flips a toggle, `→` at the end of a path
completes it, `Enter` submits and `Esc` cancels. A mistake is shown in red and the form stays open.
Lists are comma-separated (`8080:80, 9090:90`, `KEY=value, OTHER=value`, `/host:/ctr:ro, name:/ctr`).

What takes a while runs in the background and is listed on the Tasks page, so you can go on. Removing
asks first and says what goes with it. The lists follow Podman's events, with a refresh every 30 s in
case one is missed.

The Connections page uses Podman on another machine through the system's OpenSSH client, which has to
have `podman` and its socket there (`systemctl --user enable --now podman.socket`). Everything works
as it does locally: lists, live logs, events, shells, builds and Compose.

- **Key:** a key file, or the SSH agent and OpenSSH's default keys. A key with a passphrase asks for it.
- **Password:** asked for when connecting. `Remember it in the system keychain` saves it there once it
  has worked; it is never in a file, on a command line or in an environment variable, and is only ever
  given to the server it belongs to.
- **A new server** shows the fingerprint of its key and is only used, and added to `known_hosts`, once
  you trust it. A server whose key has changed is refused.
- **Changes:** an engine is read-only until you turn on `Allow changes` (`e`). A read-only engine
  refuses everything else, whichever program asks.

After a wrong password Skie waits for you instead of trying again, so that it does not lock the
account. Engines are shared with the desktop app in `~/.skie/connections.json`. Local Podman remains
the default unless you choose a startup engine with `D`.

## Extensions

The Extensions page runs the same extensions as the desktop app, from the same folder
(`~/.skie/extensions`, or `$SKIE_EXTENSIONS_DIR`); [docs/extensions.md](../../docs/extensions.md)
says how to write one. `n` installs one from a folder and `p` from an image, `s` turns one off and on,
`e` changes its settings, `x` runs one of its commands, starts and stops what it provides, or signs
you in and out of the accounts it keeps, and `Enter` shows everything about it, with what it printed.

What extensions add to the desktop app is here too: entries for containers and images are in the `m`
menu, commands (and items for the status bar and the tray) are in the `:` palette, providers and
status texts are on the Dashboard, `s` on the Registries page logs in to a registry one suggests, and
`n` there asks who keeps the login if an extension can. Logins from extensions are listed and used,
but only the extension can change them.
An extension installed in one app shows up in the other after a reload (`R`) or restart.

## Layout

| Module       | Role                                                                       |
| ------------ | -------------------------------------------------------------------------- |
| `app`        | State, key routing and engine reports; the only place state changes.       |
| `engine`     | Background threads that talk to Podman; the UI only sees messages.         |
| `ops`, `load`, `watch` | What takes a while, what a page reads, and what is read again and again while it shows. |
| `list`       | Selection, marks, sorting, filter and prompts shared by every list page.   |
| `containers`, `images`, `pods`, `volumes`, `networks`, `compose`, `connections`, `secrets`, `registries`, `tasks`, `machines`, `quadlets`, `kube`, `extensions` | Each page's rows and keys (pure, no terminal needed). |
| `info`, `trouble` | The pages that are text.                                              |
| `detail`, `describe` | Detail views, and the text of their tabs.                          |
| `help`       | What every key does; the help, the menu, the palette and the hints come from it. |
| `picker`     | The menu, the palette and other choices.                                   |
| `form`, `forms` | Generic form state; the concrete forms and their parsing.               |
| `kube_worker`, `cluster_worker`, `quadlet_worker`, `ext_worker` | The threads for `kubectl`, the local cluster, `skie-quadlet` and extensions. |
| `local`, `desktop`, `editor`, `settings` | The clipboard, the browser, `$EDITOR` and the settings file. |
| `ui`         | Pure rendering from state to widgets, tested on `TestBackend`.             |
| `event`, `page`, `fmt` | One stream of input and reports; the pages; sizes and ages.      |
| `update`, `cli` | Release check and self-replacement; the command line.                   |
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

## Colours

The terminal app wears the desktop app's colours, and follows the same **Appearance** setting
(Settings page, `e`): System, Light, Dark or Pastel neon. *System* asks the desktop whether it is
dark when the app starts, and takes the dark colours where nobody can tell, such as on a server.

Terminals that show any colour (they set `COLORTERM=truecolor`, or are known to) get the exact
ones, others the nearest of 256 or their own 16. With `NO_COLOR` set there are none, and bold and
reversed text mark what matters.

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
(kubectl's own "current context" is never used, and only changed when you press `u` on one). It works with Podman down.

In the list of contexts, `r` changes the name or default namespace of one, `c` copies it, and `d`
(then `y`) deletes it. This edits the kubeconfig, through kubectl; the cluster and user a deleted
context named stay in the file.

Inside a context: `[` / `]` cycle pods, deployments, jobs, cron jobs, services, ingresses, config
maps, secrets, volume claims, nodes and namespaces; `Enter` on a namespace selects it, on a pod or
a job opens its logs, on anything else its description; `o` offers the logs of one container of a
pod, or from before its last restart (why it crashed); `i` describes, `y` shows YAML (a secret's
values are left out; `v` shows them), `N` chooses the namespace, `a` toggles all namespaces, `e`
edits it as YAML in your editor and saves it to the cluster (what is refused is kept, so you can go on), `A`
applies YAML from a file or your editor, `t` opens a shell in a pod (it asks for the container if
there are several), `f` forwards a port to this computer (`F` lists the open ones, which end with
skie-tui), `d` (then `y`) deletes (never nodes, `default` or `kube-*`), `+` / `-`
scale a deployment, `r` rolling-restarts it, `b` goes back to the contexts. Needs `kubectl` on
`PATH`.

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
size: `s` / `x` / `r` start, stop and restart one, `n` creates one (CPU, memory and disk are checked
before anything runs), `e` changes what one may use, `u` makes one the default and `d` deletes one
with its disk. A new machine can start from an image of your own: a file, a URL or an image in a
registry (`quay.io/podman/machine-os:5.8`). Machines are managed with `podman machine`, not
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
