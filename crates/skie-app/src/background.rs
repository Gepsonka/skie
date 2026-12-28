//! Background mode, the way Podman Desktop does it: a tray (menu bar) icon that reflects the
//! engine, keeps Skie running after the window closes, optional start at login, and desktop
//! notifications for tasks that finish while you are elsewhere.
//!
//! The `Engine` and `Extensions` entities live at app level (see [`Core`]), not inside the
//! window, so polling, the event stream and running tasks carry on with no window open and
//! "Show Skie" simply opens a fresh window onto the same engine.
//!
//! Everything decision-like (menu contents, notices, autostart files, quit policy) is a plain
//! function of plain data so it is unit-tested; the platform glue is thin.
//!
//! What differs per platform is what happens when the last window closes:
//!
//! - macOS keeps the app, as it does for every app.
//! - gpui ends the program on Windows, so an invisible second window ([`keep_alive`]) stays open.
//! - gpui ends its event loop on Linux and an invisible window is not to be had there, so Skie
//!   starts itself again without a window (`carry_on_hidden`). Work in progress would not survive
//!   that, so until it is done closing the window only minimises it ([`stays_open`]).

use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fmt::Write as _,
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Context, Entity, Global,
    IntoElement, Render, Window, WindowOptions, div,
};
use gpui_component::Root;
use skie_kube::portforward::Forwards;
use skie_podman::machine::Machine;

use crate::{
    engine::{Connection, Engine},
    extensions::{Extensions, TrayItem},
    fmt, instance, settings,
    tasks::{TaskRecord, TaskState},
    titlebar::FREEDESKTOP,
    transfers::{Status, Transfers},
    tray::Tray,
};

/// Passed by the login item when "Start hidden" is on: open straight into the tray.
pub const BACKGROUND_FLAG: &str = "--background";

/// A task that succeeded faster than this isn't worth a notification.
const NOTIFY_SUCCESS_AFTER: Duration = Duration::from_secs(5);

/// The long-lived entities every window is built on.
#[derive(Clone)]
pub struct Core {
    pub engine: Entity<Engine>,
    pub extensions: Entity<Extensions>,
    /// Pulls, pushes and builds.
    pub transfers: Entity<Transfers>,
    /// Kubernetes port-forwards.
    pub forwards: Entity<Forwards>,
}

impl Global for Core {}

impl Core {
    pub fn new(cx: &mut App) -> Self {
        let engine = cx.new(Engine::new);
        let provider = engine.read(cx).client_provider();
        let extensions = cx.new(|cx| Extensions::new(provider, cx));
        Self::with(engine, extensions, cx)
    }

    pub fn with(engine: Entity<Engine>, extensions: Entity<Extensions>, cx: &mut App) -> Self {
        Self {
            engine,
            extensions,
            transfers: cx.new(|_| Transfers::new()),
            forwards: cx.new(|_| Forwards::default()),
        }
    }

    /// Whether something runs that only this process keeps going.
    fn busy(&self, cx: &App) -> bool {
        self.engine.read(cx).tasks.running() > 0
            || self.transfers.read(cx).running() > 0
            || !self.forwards.read(cx).is_empty()
    }
}

// ---------------------------------------------------------------------------------------------
// Tray model
// ---------------------------------------------------------------------------------------------

/// What a tray menu entry does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayAction {
    Show,
    Quit,
    StartMachine(String),
    StopMachine(String),
    /// An entry an extension added through `tray.registerMenuItem`.
    Extension {
        extension: String,
        id: String,
    },
}

#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows")),
    allow(
        dead_code,
        reason = "the Linux tray menu carries the action itself (tests still use the ids)"
    )
)]
impl TrayAction {
    /// The menu item id carrying this action through the platform menu.
    pub fn id(&self) -> String {
        match self {
            Self::Show => "show".into(),
            Self::Quit => "quit".into(),
            Self::StartMachine(n) => format!("machine-start:{n}"),
            Self::StopMachine(n) => format!("machine-stop:{n}"),
            Self::Extension { extension, id } => format!("ext:{extension}:{id}"),
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        match id {
            "show" => Some(Self::Show),
            "quit" => Some(Self::Quit),
            _ => {
                if let Some(n) = id.strip_prefix("machine-start:") {
                    Some(Self::StartMachine(n.to_owned()))
                } else if let Some(rest) = id.strip_prefix("ext:") {
                    // Extension ids contain no colon; the item id after it may.
                    let (extension, id) = rest.split_once(':')?;
                    Some(Self::Extension {
                        extension: extension.to_owned(),
                        id: id.to_owned(),
                    })
                } else {
                    id.strip_prefix("machine-stop:")
                        .map(|n| Self::StopMachine(n.to_owned()))
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A disabled, informational line.
    Label(String),
    Item {
        label: String,
        action: TrayAction,
    },
    /// An extension's entry: may be disabled, and is a check item when `checked` is set.
    Extension {
        label: String,
        enabled: bool,
        checked: Option<bool>,
        action: TrayAction,
    },
    Separator,
}

/// One extension-contributed tray entry, as shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionEntry {
    pub extension: String,
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub checked: Option<bool>,
}

/// Everything the tray shows. Compared against the previous value so the platform menu is only
/// rebuilt when something visible changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayModel {
    /// One line: connection plus a count of running containers and tasks.
    pub status: String,
    /// Podman is up and answering (drives the filled/hollow icon).
    pub running: bool,
    /// `(name, running)` for every Podman machine.
    pub machines: Vec<(String, bool)>,
    /// Entries extensions registered, in extension then id order.
    pub extensions: Vec<ExtensionEntry>,
}

impl TrayModel {
    pub fn new(
        connection: &Connection,
        containers_running: usize,
        containers_total: usize,
        tasks_running: usize,
        machines: &[Machine],
    ) -> Self {
        let mut status = match connection {
            Connection::Running => format!(
                "Podman is running · {containers_running} of {} up",
                fmt::count(containers_total, "container")
            ),
            other => other.summary(),
        };
        if tasks_running > 0 {
            let _ = write!(status, " · {} running", fmt::count(tasks_running, "task"));
        }
        Self {
            status,
            running: *connection == Connection::Running,
            machines: machines
                .iter()
                .map(|m| (m.name.clone(), m.running))
                .collect(),
            extensions: Vec::new(),
        }
    }

    /// Adds the entries extensions registered with `tray.registerMenuItem`.
    pub fn with_extensions(mut self, items: &BTreeMap<(String, String), TrayItem>) -> Self {
        self.extensions = items
            .iter()
            .map(|((extension, id), item)| ExtensionEntry {
                extension: extension.clone(),
                id: id.clone(),
                label: item.label.clone(),
                enabled: item.enabled,
                checked: item.checked,
            })
            .collect();
        self
    }

    pub fn from_engine(engine: &Engine, transfers: &Transfers) -> Self {
        let s = &engine.snapshot;
        let up = s.containers.iter().filter(|c| c.state == "running").count();
        Self::new(
            &engine.connection,
            up,
            s.containers.len(),
            engine.tasks.running() + transfers.running(),
            &engine.machines,
        )
    }

    pub fn tooltip(&self) -> String {
        format!("Skie — {}", self.status)
    }

    /// The menu, top to bottom.
    pub fn entries(&self) -> Vec<Entry> {
        let mut out = vec![
            Entry::Label(self.status.clone()),
            Entry::Separator,
            Entry::Item {
                label: "Show Skie".into(),
                action: TrayAction::Show,
            },
        ];
        if !self.machines.is_empty() {
            out.push(Entry::Separator);
            for (name, running) in &self.machines {
                out.push(if *running {
                    Entry::Item {
                        label: format!("Stop {name}"),
                        action: TrayAction::StopMachine(name.clone()),
                    }
                } else {
                    Entry::Item {
                        label: format!("Start {name}"),
                        action: TrayAction::StartMachine(name.clone()),
                    }
                });
            }
        }
        if !self.extensions.is_empty() {
            out.push(Entry::Separator);
            out.extend(self.extensions.iter().map(|e| Entry::Extension {
                label: e.label.clone(),
                enabled: e.enabled,
                checked: e.checked,
                action: TrayAction::Extension {
                    extension: e.extension.clone(),
                    id: e.id.clone(),
                },
            }));
        }
        out.push(Entry::Separator);
        out.push(Entry::Item {
            label: "Quit Skie".into(),
            action: TrayAction::Quit,
        });
        out
    }
}

/// RGBA pixels of the tray glyph: a ring, filled in the middle while Podman is running.
/// macOS draws it as a template (tinted by the menu bar), so it is plain black there.
pub fn icon_rgba(running: bool) -> (Vec<u8>, u32, u32) {
    const N: u16 = 44;
    let [red, green, blue] = if cfg!(target_os = "macos") {
        [0, 0, 0]
    } else {
        // The logo's violet (the app accent).
        [0x7c, 0x5c, 0xff]
    };
    let mut px = Vec::with_capacity(usize::from(N) * usize::from(N) * 4);
    let center = (f32::from(N) - 1.0) / 2.0;
    for y in 0..N {
        for x in 0..N {
            let dist = (f32::from(x) - center).hypot(f32::from(y) - center);
            // Anti-aliased coverage of a shape whose edge sits at `edge`.
            let inside = |edge: f32| (edge + 0.5 - dist).clamp(0.0, 1.0);
            let ring = inside(19.0) - inside(14.5);
            let dot = if running { inside(9.0) } else { 0.0 };
            let alpha = (ring + dot).clamp(0.0, 1.0);
            px.extend_from_slice(&[red, green, blue, unit_to_byte(alpha)]);
        }
    }
    (px, u32::from(N), u32::from(N))
}

/// Maps a coverage in `0.0..=1.0` to a channel byte.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to 0..=255 and rounded first"
)]
fn unit_to_byte(unit: f32) -> u8 {
    (unit.clamp(0.0, 1.0) * 255.0).round() as u8
}

// ---------------------------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
}

/// A finished task's notification: failures always, successes only if they took a while.
pub fn task_notice(task: &TaskRecord) -> Option<Notice> {
    match &task.state {
        TaskState::Running => None,
        TaskState::Failed(err) => Some(Notice {
            title: "Task failed".into(),
            body: format!("{}: {}", task.title, first_line(err)),
        }),
        TaskState::Succeeded => (task.elapsed() >= NOTIFY_SUCCESS_AFTER).then(|| Notice {
            title: "Task finished".into(),
            body: task.title.clone(),
        }),
    }
}

/// A notification for the engine going away or coming up, if the change deserves one.
pub fn connection_notice(before: &Connection, after: &Connection) -> Option<Notice> {
    match (before, after) {
        (
            Connection::Running,
            Connection::MachineStopped(_) | Connection::Unreachable(_) | Connection::NoPodman,
        ) => Some(Notice {
            title: "Podman stopped".into(),
            body: "Skie lost the connection to Podman.".into(),
        }),
        (Connection::MachineStarting(n), Connection::Running) => Some(Notice {
            title: "Podman is ready".into(),
            body: format!("Machine {n} has started."),
        }),
        _ => None,
    }
}

fn first_line(s: &str) -> &str {
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or(s).trim()
}

/// The notice for a pull, push or build that has just ended. Always one: they take a while.
pub fn transfer_notice(title: &str, status: &Status) -> Option<Notice> {
    match status {
        Status::Running => None,
        Status::Succeeded => Some(Notice {
            title: "Task finished".into(),
            body: title.to_owned(),
        }),
        Status::Failed(err) => Some(Notice {
            title: "Task failed".into(),
            body: format!("{title}: {}", first_line(err)),
        }),
    }
}

/// Remembers what has already been announced, so each task and state change notifies once.
pub struct Alerts {
    seen: HashSet<u64>,
    connection: Connection,
    /// Which of [`Transfers::jobs`] were running at the last look.
    transferring: [bool; 3],
}

impl Alerts {
    pub fn new(engine: &Engine) -> Self {
        Self {
            // Whatever already finished before we started watching is old news.
            seen: engine
                .tasks
                .newest_first()
                .filter(|t| !t.is_running())
                .map(|t| t.id)
                .collect(),
            connection: engine.connection.clone(),
            transferring: [false; 3],
        }
    }

    /// The notices for transfers that ended since the last call.
    pub fn scan_transfers(&mut self, transfers: &Transfers) -> Vec<Notice> {
        let mut out = Vec::new();
        for (was_running, job) in self.transferring.iter_mut().zip(transfers.jobs()) {
            let running = job.is_some_and(|(_, status)| status.is_running());
            if *was_running
                && !running
                && let Some((title, status)) = job
            {
                out.extend(transfer_notice(title, status));
            }
            *was_running = running;
        }
        out
    }

    /// The notices that became due since the last call.
    pub fn scan(&mut self, engine: &Engine) -> Vec<Notice> {
        let mut out = Vec::new();
        for t in engine.tasks.newest_first() {
            if !t.is_running()
                && self.seen.insert(t.id)
                && let Some(n) = task_notice(t)
            {
                out.push(n);
            }
        }
        let live: HashSet<u64> = engine.tasks.newest_first().map(|t| t.id).collect();
        self.seen.retain(|id| live.contains(id));
        if self.connection != engine.connection {
            out.extend(connection_notice(&self.connection, &engine.connection));
            self.connection = engine.connection.clone();
        }
        out
    }
}

/// Shows a desktop notification. Fire and forget: it never blocks the UI thread and a missing
/// helper just means no notification.
pub fn deliver(notice: &Notice) {
    let notice = notice.clone();
    std::thread::spawn(move || {
        if let Err(e) = post(&notice) {
            eprintln!("skie: no notification: {e}");
        }
    });
}

#[cfg(target_os = "macos")]
fn post(notice: &Notice) -> Result<(), String> {
    std::process::Command::new("osascript")
        .args(["-e", &applescript(notice)])
        .output()
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Through a shell that does not wait for it, so a notification service that hangs holds nothing
/// up, and this also works right before [`carry_on_hidden`] replaces the process.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn post(notice: &Notice) -> Result<(), String> {
    std::process::Command::new("sh")
        .args([
            "-c",
            "notify-send --app-name=Skie --icon=skie -- \"$1\" \"$2\" >/dev/null 2>&1 &",
            "sh",
            &notice.title,
            &notice.body,
        ])
        .status()
        .map(drop)
        .map_err(|e| e.to_string())
}

/// A toast. Windows wants to know which app it is from; an app without an installer package says
/// so in the registry, under the current user.
#[cfg(windows)]
fn post(notice: &Notice) -> Result<(), String> {
    use std::sync::LazyLock;

    use tauri_winrt_notification::Toast;

    static REGISTERED: LazyLock<Result<(), String>> = LazyLock::new(|| {
        let key = format!(r"HKCU\Software\Classes\AppUserModelId\{APP_ID}");
        let mut cmd = std::process::Command::new("reg");
        skie_podman::process::no_console(&mut cmd);
        cmd.args([
            "add",
            &key,
            "/v",
            "DisplayName",
            "/t",
            "REG_SZ",
            "/d",
            "Skie",
            "/f",
        ]);
        match cmd.output() {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_owned()),
            Err(e) => Err(e.to_string()),
        }
    });
    REGISTERED.clone()?;
    Toast::new(APP_ID)
        .title(&notice.title)
        .text1(&notice.body)
        .show()
        .map_err(|e| e.to_string())
}

/// The `AppleScript` that posts `notice`. Both strings are escaped for `AppleScript` literals.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "only the macOS notifier calls it; tests cover it everywhere"
    )
)]
pub fn applescript(notice: &Notice) -> String {
    let esc = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', " ")
    };
    format!(
        "display notification \"{}\" with title \"{}\"",
        esc(&notice.body),
        esc(&notice.title)
    )
}

// ---------------------------------------------------------------------------------------------
// Start at login
// ---------------------------------------------------------------------------------------------

/// Skie's name towards the system: the login item on macOS, notifications on Windows.
const APP_ID: &str = "io.skie.app";

/// Where the login item file lives; `SKIE_AUTOSTART_DIR` overrides it (tests, packaging).
/// `None` on Windows, which uses the registry instead.
pub fn autostart_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SKIE_AUTOSTART_DIR") {
        return Some(PathBuf::from(d));
    }
    if cfg!(target_os = "macos") {
        dirs::home_dir().map(|h| h.join("Library/LaunchAgents"))
    } else if cfg!(windows) {
        None
    } else {
        dirs::config_dir().map(|c| c.join("autostart"))
    }
}

fn autostart_file(dir: &Path) -> PathBuf {
    dir.join(if cfg!(target_os = "macos") {
        format!("{APP_ID}.plist")
    } else {
        "skie.desktop".to_owned()
    })
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A launchd agent that runs Skie at login.
pub fn launch_agent(exe: &Path, hidden: bool) -> String {
    let mut args = format!(
        "    <string>{}</string>\n",
        xml_escape(&exe.to_string_lossy())
    );
    if hidden {
        let _ = writeln!(args, "    <string>{BACKGROUND_FLAG}</string>");
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
  <key>Label</key>\n  <string>{APP_ID}</string>\n\
  <key>ProgramArguments</key>\n  <array>\n{args}  </array>\n\
  <key>RunAtLoad</key>\n  <true/>\n\
  <key>ProcessType</key>\n  <string>Interactive</string>\n\
</dict>\n\
</plist>\n"
    )
}

/// An XDG autostart entry that runs Skie at login.
pub fn desktop_entry(exe: &Path, hidden: bool) -> String {
    let exe = exe.to_string_lossy().replace(' ', "\\ ");
    let flag = if hidden {
        format!(" {BACKGROUND_FLAG}")
    } else {
        String::new()
    };
    format!(
        "[Desktop Entry]\nType=Application\nName=Skie\nComment=Podman desktop\nExec={exe}{flag}\nX-GNOME-Autostart-enabled=true\nTerminal=false\n"
    )
}

/// What to start at login. An `AppImage` runs from a folder that is gone when it ends, and says
/// where the file itself is in `$APPIMAGE`.
fn login_program(app_image: Option<OsString>) -> Result<PathBuf, String> {
    app_image.filter(|_| FREEDESKTOP).map_or_else(
        || std::env::current_exe().map_err(|e| e.to_string()),
        |file| Ok(PathBuf::from(file)),
    )
}

/// Writes or removes the login item. `exe` is the binary to launch.
pub fn set_autostart(enabled: bool, hidden: bool, exe: &Path) -> Result<(), String> {
    #[cfg(windows)]
    if autostart_dir().is_none() {
        return windows_autostart(enabled, hidden, exe);
    }
    let dir = autostart_dir().ok_or("No login-items folder on this platform")?;
    set_autostart_in(&dir, enabled, hidden, exe)
}

fn set_autostart_in(dir: &Path, enabled: bool, hidden: bool, exe: &Path) -> Result<(), String> {
    let file = autostart_file(dir);
    if !enabled {
        return match std::fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Could not remove {}: {e}", file.display())),
        };
    }
    let body = if cfg!(target_os = "macos") {
        launch_agent(exe, hidden)
    } else {
        desktop_entry(exe, hidden)
    };
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&file, body))
        .map_err(|e| format!("Could not write {}: {e}", file.display()))
}

#[cfg(windows)]
fn windows_autostart(enabled: bool, hidden: bool, exe: &Path) -> Result<(), String> {
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    let mut cmd = std::process::Command::new("reg");
    skie_podman::process::no_console(&mut cmd);
    if enabled {
        let value = format!(
            "\"{}\"{}",
            exe.display(),
            if hidden {
                format!(" {BACKGROUND_FLAG}")
            } else {
                String::new()
            }
        );
        cmd.args(["add", KEY, "/v", "Skie", "/t", "REG_SZ", "/d", &value, "/f"]);
    } else {
        cmd.args(["delete", KEY, "/v", "Skie", "/f"]);
    }
    match cmd.output() {
        Ok(o) if o.status.success() || !enabled => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether the login item is currently installed.
pub fn autostart_installed() -> bool {
    autostart_dir().is_some_and(|d| autostart_file(&d).exists())
}

// ---------------------------------------------------------------------------------------------
// Lifecycle policy
// ---------------------------------------------------------------------------------------------

/// What happens once the last window has closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterClose {
    Quit,
    /// Stay without a window. `tell` when nothing on the screen would show it.
    Stay {
        tell: bool,
    },
}

/// Background mode needs a way back: a tray icon, the macOS dock, or starting Skie again, which
/// reaches the running one if it is `reachable`.
pub const fn after_close(
    run_in_background: bool,
    tray_active: bool,
    reachable: bool,
) -> AfterClose {
    let dock = cfg!(target_os = "macos");
    if run_in_background && (dock || tray_active || reachable) {
        AfterClose::Stay {
            tell: !dock && !tray_active,
        }
    } else {
        AfterClose::Quit
    }
}

/// Whether this start was asked to open no window (the login item with "Start hidden" on).
pub fn asked_to_hide(args: &[String]) -> bool {
    args.iter().any(|a| a == BACKGROUND_FLAG)
}

/// Whether to skip the window: only if there is a way to get one later.
pub fn start_hidden(args: &[String], cx: &App) -> bool {
    asked_to_hide(args) && (cfg!(target_os = "macos") || tray_active(cx) || instance::serving(cx))
}

/// Skie's window, if it is open. Not [`keep_alive`]'s.
pub fn main_window(cx: &App) -> Option<AnyWindowHandle> {
    cx.windows()
        .into_iter()
        .find(|w| w.downcast::<Root>().is_some())
}

/// Closes the window the way every close button should: see [`stays_open`].
pub fn close_window(window: &mut Window, cx: &App) {
    if !stays_open(window, cx) {
        window.remove_window();
    }
}

/// Closing the window on Linux starts Skie over (see the top of this file). While something runs
/// that would not survive it, the window is minimised instead, and this returns `true`.
pub fn stays_open(window: &Window, cx: &App) -> bool {
    let busy = FREEDESKTOP
        && settings::get(cx).run_in_background
        && cx.try_global::<Core>().is_some_and(|core| core.busy(cx));
    if busy {
        window.minimize_window();
    }
    busy
}

/// Call after a window has closed. Quits, or returns what to do to stay.
pub fn window_closed(cx: &mut App) -> Option<AfterClose> {
    if main_window(cx).is_some() {
        return None;
    }
    let s = settings::get(cx);
    let told = s.told_background || !s.notifications;
    match after_close(s.run_in_background, tray_active(cx), instance::serving(cx)) {
        AfterClose::Quit => {
            // On Linux gpui is already ending, and panics when asked to from in here.
            if !FREEDESKTOP {
                cx.quit();
            }
            Some(AfterClose::Quit)
        }
        AfterClose::Stay { tell } => {
            let tell = tell && !told;
            if tell {
                settings::update(cx, |s| s.told_background = true);
                // On Linux `carry_on_hidden` does it.
                if !FREEDESKTOP {
                    deliver(&still_running());
                }
            }
            Some(AfterClose::Stay { tell })
        }
    }
}

fn still_running() -> Notice {
    Notice {
        title: "Skie is still running".into(),
        body: "Start Skie again to get its window back. Settings has a switch to quit instead."
            .into(),
    }
}

/// Replaces this process with a Skie that has no window, for when gpui's event loop has ended
/// because the last one closed. Returns only if that fails.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn carry_on_hidden(tell: bool) {
    use std::os::unix::process::CommandExt as _;

    if tell && let Err(e) = post(&still_running()) {
        eprintln!("skie: no notification: {e}");
    }
    match std::env::current_exe() {
        Ok(exe) => {
            let e = std::process::Command::new(on_disk(&exe))
                .arg(BACKGROUND_FLAG)
                .exec();
            eprintln!("skie: could not stay in the background: {e}");
        }
        Err(e) => eprintln!("skie: could not stay in the background: {e}"),
    }
}

/// Linux names a program that an update has replaced meanwhile "/usr/bin/skie (deleted)".
#[cfg_attr(
    any(target_os = "macos", target_os = "windows"),
    allow(
        dead_code,
        reason = "only Linux starts itself again; tests cover it everywhere"
    )
)]
fn on_disk(exe: &Path) -> PathBuf {
    exe.to_str()
        .and_then(|e| e.strip_suffix(" (deleted)"))
        .map_or_else(|| exe.to_owned(), PathBuf::from)
}

struct KeepAlive;

impl Render for KeepAlive {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
    }
}

/// Opens a window nobody sees, so that closing the visible one is not closing the last one.
pub fn keep_alive(cx: &mut App) {
    let opened = cx.open_window(
        WindowOptions {
            show: false,
            focus: false,
            ..Default::default()
        },
        |_, cx| cx.new(|_| KeepAlive),
    );
    if let Err(e) = opened {
        eprintln!("skie: background mode will not work: {e}");
    }
}

// ---------------------------------------------------------------------------------------------
// Platform glue
// ---------------------------------------------------------------------------------------------

/// Live background state: the tray (when shown) and the notification bookkeeping.
struct Background {
    tray: Option<Tray>,
    alerts: Alerts,
}

impl Global for Background {}

/// Installs the shared entities and starts the background machinery. Call once, from `main`,
/// before opening the first window.
pub fn init(cx: &mut App, core: Core) {
    let engine = core.engine.clone();
    let extensions = core.extensions.clone();
    let transfers = core.transfers.clone();
    let forwards = core.forwards.clone();
    let alerts = Alerts::new(engine.read(cx));
    cx.set_global(core);
    cx.set_global(Background { tray: None, alerts });
    reconcile_tray(cx);

    // They are processes of their own and would stay behind.
    cx.on_app_quit(move |cx| {
        forwards.update(cx, |f, _| f.stop_all());
        async {}
    })
    .detach();

    cx.observe(&extensions, |_, cx| refresh_tray(cx)).detach();

    cx.observe(&transfers, |transfers, cx| {
        refresh_tray(cx);
        let notices = cx
            .update_global::<Background, _>(|bg, cx| bg.alerts.scan_transfers(transfers.read(cx)));
        deliver_if_away(&notices, cx);
    })
    .detach();

    cx.observe(&engine, |engine, cx| {
        let model = current_model(cx);
        let notices = cx.update_global::<Background, _>(|bg, cx| {
            if let Some(tray) = &mut bg.tray {
                tray.update(&model);
            }
            bg.alerts.scan(engine.read(cx))
        });
        deliver_if_away(&notices, cx);
    })
    .detach();

    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let actions = Tray::drain_actions();
            if actions.is_empty() {
                continue;
            }
            if cx
                .update(|cx| actions.into_iter().for_each(|a| run_action(a, cx)))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

/// Only interrupts when you aren't already looking at Skie.
fn deliver_if_away(notices: &[Notice], cx: &App) {
    if settings::get(cx).notifications && cx.active_window().is_none() {
        notices.iter().for_each(deliver);
    }
}

/// What the tray should show right now: the engine's state plus the extensions' entries.
fn current_model(cx: &App) -> TrayModel {
    let core = cx.global::<Core>();
    TrayModel::from_engine(core.engine.read(cx), core.transfers.read(cx))
        .with_extensions(&core.extensions.read(cx).tray_items)
}

/// Pushes the current model into the tray (the engine observer does this for engine changes).
fn refresh_tray(cx: &mut App) {
    let model = current_model(cx);
    cx.update_global::<Background, _>(|bg, _| {
        if let Some(tray) = &mut bg.tray {
            tray.update(&model);
        }
    });
}

/// Creates or removes the tray to match the settings.
fn reconcile_tray(cx: &mut App) {
    let want = settings::get(cx).show_tray_icon;
    let model = current_model(cx);
    cx.update_global::<Background, _>(|bg, _| match (want, bg.tray.is_some()) {
        (true, false) => bg.tray = Tray::new(&model),
        (false, true) => bg.tray = None,
        _ => {}
    });
}

/// Whether a tray icon can be seen. A Linux desktop may have no place for one.
pub fn tray_active(cx: &App) -> bool {
    cx.try_global::<Background>()
        .is_some_and(|b| b.tray.as_ref().is_some_and(Tray::shows))
}

/// Applies changed background settings: tray visibility and the login item. Returns what went
/// wrong, if anything, for the settings page to show.
pub fn settings_changed(cx: &mut App) -> Result<(), String> {
    if !cx.has_global::<Background>() {
        return Ok(());
    }
    reconcile_tray(cx);
    let s = settings::get(cx);
    let (login, hidden) = (s.start_at_login, s.start_hidden);
    let exe = login_program(std::env::var_os("APPIMAGE"))?;
    if autostart_installed() || login {
        set_autostart(login, hidden, &exe)?;
    }
    Ok(())
}

fn run_action(action: TrayAction, cx: &mut App) {
    match action {
        TrayAction::Show => show_window(cx),
        TrayAction::Quit => cx.quit(),
        TrayAction::StartMachine(name) => set_machine(name, true, cx),
        TrayAction::StopMachine(name) => set_machine(name, false, cx),
        TrayAction::Extension { extension, id } => {
            let extensions = cx.global::<Core>().extensions.clone();
            extensions.update(cx, |e, cx| e.run_tray_item(&extension, &id, cx));
        }
    }
}

fn set_machine(name: String, start: bool, cx: &mut App) {
    let engine = cx.global::<Core>().engine.clone();
    engine.update(cx, |e, cx| e.set_machine_running(name, start, cx));
}

/// Brings the main window forward, opening it first if it was closed.
pub fn show_window(cx: &mut App) {
    if let Some(window) = main_window(cx) {
        let _ = window.update(cx, |_, window, _| window.activate_window());
    } else {
        crate::open_main_window(cx);
    }
    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::TaskLog;

    fn machine(name: &str, running: bool) -> Machine {
        serde_json::from_value(serde_json::json!({
            "Name": name, "Running": running, "Default": true,
        }))
        .unwrap()
    }

    #[test]
    fn menu_ids_round_trip() {
        for a in [
            TrayAction::Show,
            TrayAction::Quit,
            TrayAction::StartMachine("podman-machine-default".into()),
            TrayAction::StopMachine("dev:1".into()),
            TrayAction::Extension {
                extension: "acme.demo".into(),
                id: "toggle:fast".into(),
            },
        ] {
            assert_eq!(TrayAction::parse(&a.id()), Some(a));
        }
        assert_eq!(TrayAction::parse("nonsense"), None);
    }

    #[test]
    fn status_line_describes_the_engine() {
        let m = |c, up, total, tasks| TrayModel::new(&c, up, total, tasks, &[]).status;
        assert_eq!(
            m(Connection::Running, 2, 5, 0),
            "Podman is running · 2 of 5 containers up"
        );
        assert_eq!(
            m(Connection::Running, 1, 1, 2),
            "Podman is running · 1 of 1 container up · 2 tasks running"
        );
        assert_eq!(
            m(Connection::MachineStopped("dev".into()), 0, 0, 0),
            "Machine dev is stopped"
        );
        assert_eq!(
            m(Connection::NoPodman, 0, 0, 1),
            "Podman is not installed · 1 task running"
        );
    }

    #[test]
    fn extension_items_sit_between_the_machines_and_quit() {
        let item = |label: &str, enabled, checked| TrayItem {
            label: label.into(),
            enabled,
            checked,
            command: "cmd".into(),
        };
        let mut items = BTreeMap::new();
        items.insert(
            ("b.ext".to_owned(), "two".to_owned()),
            item("Two", false, None),
        );
        items.insert(
            ("a.ext".to_owned(), "one".to_owned()),
            item("One", true, Some(true)),
        );
        let model = TrayModel::new(&Connection::Running, 0, 0, 0, &[machine("m", false)])
            .with_extensions(&items);

        let entries = model.entries();
        let shown: Vec<String> = entries
            .iter()
            .filter_map(|e| match e {
                Entry::Item { label, .. } | Entry::Extension { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect();
        // Extension entries come in extension-then-id order, before Quit.
        assert_eq!(shown, ["Show Skie", "Start m", "One", "Two", "Quit Skie"]);

        let one = entries
            .iter()
            .find_map(|e| match e {
                Entry::Extension {
                    label,
                    enabled,
                    checked,
                    action,
                } if label == "One" => Some((*enabled, *checked, action.clone())),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            one,
            (
                true,
                Some(true),
                TrayAction::Extension {
                    extension: "a.ext".into(),
                    id: "one".into()
                }
            )
        );
        // No extension items: the menu is unchanged.
        let plain = TrayModel::new(&Connection::Running, 0, 0, 0, &[]);
        assert!(
            plain
                .entries()
                .iter()
                .all(|e| !matches!(e, Entry::Extension { .. }))
        );
        assert_ne!(
            plain, model,
            "a new entry makes the model differ, so the tray is rebuilt"
        );
    }

    #[test]
    fn menu_lists_machine_toggles_between_show_and_quit() {
        let model = TrayModel::new(
            &Connection::Running,
            0,
            0,
            0,
            &[machine("a", true), machine("b", false)],
        );
        let labels: Vec<String> = model
            .entries()
            .into_iter()
            .filter_map(|e| match e {
                Entry::Item { label, .. } => Some(label),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Show Skie", "Stop a", "Start b", "Quit Skie"]);
        assert!(model.running);
        assert!(matches!(model.entries()[0], Entry::Label(_)));

        // No machines (Linux): just Show and Quit.
        let bare = TrayModel::new(&Connection::NoPodman, 0, 0, 0, &[]);
        let n = bare
            .entries()
            .iter()
            .filter(|e| matches!(e, Entry::Item { .. }))
            .count();
        assert_eq!(n, 2);
        assert!(!bare.running);
    }

    #[test]
    fn icon_is_a_ring_and_filled_only_while_running() {
        let (hollow, w, h) = icon_rgba(false);
        let (filled, ..) = icon_rgba(true);
        assert_eq!((w, h), (44, 44));
        assert_eq!(hollow.len(), (w * h * 4) as usize);
        let alpha = |px: &[u8], x: u32, y: u32| px[((y * w + x) * 4 + 3) as usize];
        // The middle is clear when stopped, solid when running; the ring is there either way.
        assert_eq!(alpha(&hollow, 22, 22), 0);
        assert_eq!(alpha(&filled, 22, 22), 255);
        assert_eq!(alpha(&hollow, 22, 22 - 17), 255);
        assert_eq!(alpha(&filled, 0, 0), 0);
    }

    fn log_with(f: impl FnOnce(&mut TaskLog)) -> TaskLog {
        let mut log = TaskLog::default();
        f(&mut log);
        log
    }

    #[test]
    fn failed_tasks_always_notify_but_quick_successes_do_not() {
        let log = log_with(|l| {
            let a = l.start("Pull nginx");
            l.finish(a, Ok(()));
            let b = l.start("Remove volume data");
            l.finish(b, Err("volume is in use\nmore detail".into()));
            l.start("Still going");
        });
        let notices: Vec<_> = log.newest_first().map(task_notice).collect();
        // Newest first: running, failed, quick success.
        assert_eq!(notices[0], None);
        assert_eq!(
            notices[1],
            Some(Notice {
                title: "Task failed".into(),
                body: "Remove volume data: volume is in use".into()
            })
        );
        assert_eq!(notices[2], None);
    }

    #[test]
    fn slow_successes_notify() {
        let mut log = TaskLog::default();
        let id = log.start("Build image app");
        log.finish(id, Ok(()));
        let mut t = log.newest_first().next().unwrap().clone();
        t.started -= Duration::from_secs(30);
        assert_eq!(
            task_notice(&t),
            Some(Notice {
                title: "Task finished".into(),
                body: "Build image app".into()
            })
        );
    }

    #[test]
    fn connection_notices_only_for_meaningful_changes() {
        use Connection::*;
        assert!(connection_notice(&Running, &Unreachable("x".into())).is_some());
        assert!(connection_notice(&Running, &MachineStopped("m".into())).is_some());
        assert!(connection_notice(&MachineStarting("m".into()), &Running).is_some());
        assert_eq!(connection_notice(&Connecting, &Running), None);
        assert_eq!(connection_notice(&Running, &Running), None);
        assert_eq!(connection_notice(&Running, &Connecting), None);
    }

    #[test]
    fn applescript_escapes_quotes_and_newlines() {
        let n = Notice {
            title: "Task \"failed\"".into(),
            body: "a\\b\nc".into(),
        };
        assert_eq!(
            applescript(&n),
            "display notification \"a\\\\b c\" with title \"Task \\\"failed\\\"\""
        );
    }

    #[test]
    fn launch_agent_runs_at_load_and_passes_the_hidden_flag() {
        let exe = Path::new("/Applications/Skie & Co.app/Contents/MacOS/skie");
        let plain = launch_agent(exe, false);
        assert!(plain.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(plain.contains("Skie &amp; Co.app"));
        assert!(!plain.contains(BACKGROUND_FLAG));
        assert!(launch_agent(exe, true).contains("<string>--background</string>"));
    }

    #[test]
    fn desktop_entry_escapes_spaces_and_adds_the_flag() {
        let e = desktop_entry(Path::new("/opt/my apps/skie"), true);
        assert!(e.contains("Exec=/opt/my\\ apps/skie --background\n"));
        assert!(!desktop_entry(Path::new("/usr/bin/skie"), false).contains("--background"));
    }

    #[test]
    fn autostart_writes_and_removes_the_login_item() {
        let dir = std::env::temp_dir().join(format!("skie-autostart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = Path::new("/usr/local/bin/skie");
        let file = autostart_file(&dir);

        set_autostart_in(&dir, true, true, exe).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("/usr/local/bin/skie") && text.contains("--background"));

        // Re-enabling without the flag rewrites the entry.
        set_autostart_in(&dir, true, false, exe).unwrap();
        assert!(
            !std::fs::read_to_string(&file)
                .unwrap()
                .contains("--background")
        );

        set_autostart_in(&dir, false, false, exe).unwrap();
        assert!(!file.exists());
        // Removing again is not an error.
        set_autostart_in(&dir, false, false, exe).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_the_window_quits_or_stays() {
        let stay = |tell| AfterClose::Stay { tell };
        let dock = cfg!(target_os = "macos");
        // Background mode off: closing the window always quits.
        assert_eq!(after_close(false, true, true), AfterClose::Quit);
        // A tray icon shows that Skie is still there.
        assert_eq!(after_close(true, true, true), stay(false));
        // Without one it has to be said, except on macOS, where the dock shows it.
        assert_eq!(after_close(true, false, true), stay(!dock));
        // With no way back at all, a process nobody can reach must not stay behind.
        let alone = after_close(true, false, false);
        assert_eq!(alone, if dock { stay(false) } else { AfterClose::Quit });
    }

    #[test]
    fn an_app_image_starts_from_its_file_at_login() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(login_program(None), Ok(exe.clone()));
        let file = PathBuf::from("/home/me/Skie.AppImage");
        assert_eq!(
            login_program(Some(file.clone().into())),
            Ok(if FREEDESKTOP { file } else { exe })
        );
    }

    #[test]
    fn a_replaced_program_is_found_again() {
        assert_eq!(
            on_disk(Path::new("/usr/bin/skie (deleted)")),
            Path::new("/usr/bin/skie")
        );
        assert_eq!(
            on_disk(Path::new("/opt/my skie")),
            Path::new("/opt/my skie")
        );
    }

    #[test]
    fn transfers_notify_when_they_end() {
        let title = "Pulling nginx";
        assert_eq!(transfer_notice(title, &Status::Running), None);
        let failed = transfer_notice(title, &Status::Failed("no such image\nmore".into())).unwrap();
        assert_eq!(failed.body, "Pulling nginx: no such image");
        assert_eq!(
            transfer_notice(title, &Status::Succeeded).unwrap().title,
            "Task finished"
        );
    }

    #[test]
    fn a_hidden_start_needs_the_flag() {
        assert!(asked_to_hide(&["skie".into(), BACKGROUND_FLAG.into()]));
        assert!(!asked_to_hide(&["skie".into()]));
    }
}
