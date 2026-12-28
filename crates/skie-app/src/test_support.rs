//! Shared harness for the GPUI tests: a scripted fake Podman API on a unix socket, and helpers
//! that boot the real `Engine` / `Skie` views against it inside gpui's test platform.

#![allow(
    unsafe_code,
    reason = "test setup sets process environment variables once, before any test thread reads them; see the SAFETY comments"
)]

use std::{
    io::{Read as _, Write as _},
    path::PathBuf,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gpui::{App, AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;

use crate::{app::Skie, engine::Engine, settings};

/// One scripted response. `path` matches as a suffix of the request path with the API version
/// prefix removed, so `"/libpod/containers/json"` is the container list.
#[derive(Clone)]
struct Route {
    method: &'static str,
    path: String,
    status: u16,
    body: String,
}

pub struct FakePodman {
    pub socket: PathBuf,
    /// Every request seen, as `"METHOD /path?query"` with the version prefix removed.
    requests: Arc<Mutex<Vec<String>>>,
    /// Request bodies, as `("METHOD /path", body)`.
    bodies: Arc<Mutex<Vec<(String, String)>>>,
    routes: Arc<Mutex<Vec<Route>>>,
    /// Bytes clients sent over upgraded (hijacked) connections, e.g. keystrokes in a terminal.
    typed: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
}

pub mod fake_cli;

static NEXT_SOCKET: AtomicU32 = AtomicU32::new(0);

pub const CONTAINERS_JSON: &str = r#"[
  {"Id":"aaaaaaaaaaaa0000","Names":["web"],"Image":"docker.io/library/nginx:alpine","State":"running","IsInfra":false},
  {"Id":"bbbbbbbbbbbb1111","Names":["db"],"Image":"docker.io/library/postgres:16","State":"exited","IsInfra":false},
  {"Id":"cccccccccccc2222","Names":["pod-infra"],"Image":"localhost/podman-pause:5.0","State":"running","IsInfra":true}
]"#;

pub const IMAGES_JSON: &str =
    r#"[{"Id":"img1","RepoTags":["docker.io/library/nginx:alpine"],"Size":12345678}]"#;

impl FakePodman {
    /// A healthy engine with two containers (plus a hidden infra one) and one image.
    pub fn healthy() -> Self {
        let fake = Self::empty();
        fake.route("GET", "/libpod/_ping", 200, "OK");
        fake.route(
            "GET",
            "/libpod/info",
            200,
            r#"{"host":{"hostname":"fake"},"version":{"Version":"5.0.0","APIVersion":"5.0.0"}}"#,
        );
        fake.route("GET", "/libpod/containers/json", 200, CONTAINERS_JSON);
        fake.route("GET", "/libpod/images/json", 200, IMAGES_JSON);
        fake.route("GET", "/libpod/pods/json", 200, "[]");
        fake.route("GET", "/libpod/volumes/json", 200, "[]");
        fake.route("GET", "/libpod/networks/json", 200, "[]");
        fake
    }

    pub fn empty() -> Self {
        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let socket = skie_podman::transport::test_endpoint(&format!("g{n}"));
        let listener =
            skie_podman::transport::Listener::bind(&socket).expect("bind fake podman socket");
        listener.set_nonblocking(true).unwrap();

        let requests = Arc::new(Mutex::new(Vec::new()));
        let bodies: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let routes: Arc<Mutex<Vec<Route>>> = Arc::default();
        let typed: Arc<Mutex<Vec<u8>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (requests, bodies, routes, typed, stop) = (
                Arc::clone(&requests),
                Arc::clone(&bodies),
                Arc::clone(&routes),
                Arc::clone(&typed),
                Arc::clone(&stop),
            );
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((conn, _)) => {
                            conn.set_nonblocking(false).ok();
                            let (requests, bodies, routes, typed) = (
                                Arc::clone(&requests),
                                Arc::clone(&bodies),
                                Arc::clone(&routes),
                                Arc::clone(&typed),
                            );
                            thread::spawn(move || {
                                handle(conn, &requests, &bodies, &routes, &typed);
                            });
                        }
                        Err(_) => thread::sleep(Duration::from_millis(2)),
                    }
                }
            });
        }
        Self {
            socket,
            requests,
            bodies,
            routes,
            typed,
            stop,
        }
    }

    /// Scripts an upgraded connection, like `exec/{id}/start` for a terminal: the engine answers
    /// `101 Upgrade`, sends `greeting`, then echoes whatever the client types (recorded in
    /// [`FakePodman::typed`]) until the client hangs up.
    pub fn hijack(&self, method: &'static str, path: &str, greeting: &str) {
        self.route(method, path, 101, greeting);
    }

    /// Everything clients typed over hijacked connections.
    pub fn typed(&self) -> String {
        String::from_utf8_lossy(&self.typed.lock().unwrap()).into_owned()
    }

    /// Adds or replaces a scripted response.
    pub fn route(&self, method: &'static str, path: &str, status: u16, body: &str) {
        let mut routes = self.routes.lock().unwrap();
        routes.retain(|r| !(r.method == method && r.path == path));
        routes.push(Route {
            method,
            path: path.to_owned(),
            status,
            body: body.to_owned(),
        });
    }

    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// The body of the first request whose `"METHOD /path"` starts with `prefix`.
    pub fn body_of(&self, prefix: &str) -> Option<String> {
        self.bodies
            .lock()
            .unwrap()
            .iter()
            .find(|(r, _)| r.starts_with(prefix))
            .map(|(_, b)| b.clone())
    }

    /// The `X-Registry-Auth` header (URL-safe base64 of the auth JSON) sent with the first request
    /// whose `"METHOD /path"` starts with `prefix`.
    pub fn registry_auth_of(&self, prefix: &str) -> Option<String> {
        self.body_of(&format!("X-Registry-Auth {prefix}"))
    }

    /// Every recorded body (or header value) whose key starts with `prefix`.
    pub fn bodies_matching(&self, prefix: &str) -> Vec<String> {
        self.bodies
            .lock()
            .unwrap()
            .iter()
            .filter(|(r, _)| r.starts_with(prefix))
            .map(|(_, b)| b.clone())
            .collect()
    }

    /// Whether a request starting with `"METHOD /path"` has been seen.
    pub fn saw(&self, prefix: &str) -> bool {
        self.requests().iter().any(|r| r.starts_with(prefix))
    }
}

impl Drop for FakePodman {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn handle(
    mut conn: skie_podman::transport::Conn,
    requests: &Mutex<Vec<String>>,
    bodies: &Mutex<Vec<(String, String)>>,
    routes: &Mutex<Vec<Route>>,
    typed: &Mutex<Vec<u8>>,
) {
    let mut raw = Vec::new();
    let mut buf = [0_u8; 4096];
    loop {
        let Ok(n) = conn.read(&mut buf) else { return };
        if n == 0 {
            return;
        }
        raw.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&raw);
        if let Some(head_end) = text.find("\r\n\r\n") {
            let len = text[..head_end]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            if raw.len() >= head_end + 4 + len {
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let mut first = text.lines().next().unwrap_or("").split_whitespace();
    let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    // Drop `/v5.0.0` so routes are written the way the client methods read.
    let target = target
        .strip_prefix("/v")
        .map_or(target, |rest| rest.find('/').map_or(target, |i| &rest[i..]));
    let line = format!("{method} {target}");
    let body = text
        .split_once("\r\n\r\n")
        .map_or("", |(_, b)| b)
        .to_owned();
    // The credentials header is kept next to the bodies, under `"X-Registry-Auth METHOD /path"`.
    if let Some(auth) = text.lines().find_map(|l| {
        l.split_once(':')
            .filter(|(k, _)| k.eq_ignore_ascii_case("x-registry-auth"))
            .map(|(_, v)| v.trim().to_owned())
    }) {
        bodies
            .lock()
            .unwrap()
            .push((format!("X-Registry-Auth {line}"), auth));
    }
    bodies.lock().unwrap().push((line.clone(), body));
    requests.lock().unwrap().push(line);

    let path = target.split('?').next().unwrap_or(target);
    let route = routes
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.method == method && path == r.path)
        .cloned();
    let (status, body) = match route {
        Some(r) => (r.status, r.body),
        None => (404, r#"{"message":"no such route in the fake"}"#.to_owned()),
    };
    if status == 101 {
        // An upgraded connection: greet, then echo what the client types until it hangs up.
        let _ = write!(
            conn,
            "HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n{body}"
        );
        let _ = conn.flush();
        let mut chunk = [0_u8; 1024];
        while let Ok(n) = conn.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let received = chunk.get(..n).unwrap_or_default();
            typed.lock().unwrap().extend_from_slice(received);
            if conn.write_all(received).is_err() {
                break;
            }
        }
        return;
    }
    let reason = if status < 300 { "OK" } else { "Error" };
    let _ = write!(
        conn,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// Points the extension directory at a throwaway location so tests never read or write the
/// developer's real `~/.skie`. Runs once per test process.
fn isolate_environment() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("skie-gpui-tests-{}", std::process::id()));
        let hello = dir.join("extensions").join("skie.hello");
        std::fs::create_dir_all(&hello).unwrap();
        // One real extension (the extension host's own test fixture) for the Extensions page tests.
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../skie-extensions/tests/fixtures/hello");
        for file in ["package.json", "extension.js"] {
            std::fs::copy(fixture.join(file), hello.join(file)).unwrap();
        }
        // A kubeconfig with one context pointing nowhere, so the Kubernetes page has something
        // to list without ever contacting a cluster.
        let kubeconfig = dir.join("kubeconfig.yaml");
        std::fs::write(
            &kubeconfig,
            "apiVersion: v1\nkind: Config\nclusters:\n- name: nowhere\n  cluster:\n    server: https://127.0.0.1:1\n\
             users:\n- name: nobody\n  user: {}\ncontexts:\n- name: test-ctx\n  context:\n    cluster: nowhere\n    user: nobody\n\
             current-context: test-ctx\n",
        )
        .unwrap();
        // SAFETY: runs once before any test thread reads the environment through our code.
        unsafe {
            std::env::set_var("KUBECONFIG", &kubeconfig);
            std::env::set_var("SKIE_EXTENSIONS_DIR", dir.join("extensions"));
            // Never touch the real login items.
            std::env::set_var("SKIE_AUTOSTART_DIR", dir.join("autostart"));
        }
    });
}

/// Global setup every GPUI test needs: UI library, settings (with the Podman socket override
/// pointing at the fake), and permission to wait on real threads (the event stream, sockets).
pub fn init_app(cx: &TestAppContext, fake: &FakePodman) {
    init_app_with(cx, fake, true);
}

/// [`init_app`]; `setup_done = false` starts from a settings file that has never left the
/// first-run setup screen.
pub fn init_app_with(cx: &TestAppContext, fake: &FakePodman, setup_done: bool) {
    isolate_environment();
    cx.executor().allow_parking();
    let socket = fake.socket.display().to_string();
    cx.update(|cx: &mut App| {
        gpui_component::init(cx);
        crate::a11y::init(cx);
        // Each app gets its own settings file, so tests that change preferences can't leak
        // into each other (they run in parallel and share one process).
        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let file = std::env::temp_dir()
            .join(format!("skie-gpui-tests-{}", std::process::id()))
            .join(format!("settings-{n}.json"));
        // The fake `podman` (see `fake_cli`): no test runs, or depends on, the host's real one.
        // The path goes into the settings file *before* `init_at` loads it, because `init_at`
        // applies it to a process-wide override. Setting it afterwards would leave a window, while
        // other tests initialise in parallel, where the override is unset and `podman` resolves
        // to the real thing.
        let initial = settings::Settings {
            podman_path: fake_cli::executable().display().to_string(),
            setup_done,
            ..settings::Settings::default()
        };
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).expect("create the test settings directory");
        }
        initial
            .save_to(&file)
            .expect("write the test settings file");
        crate::keychain::use_memory_store();
        settings::init_at(cx, Some(file));
        crate::palette::bind_keys(cx);
        crate::selection::bind_keys(cx);
        settings::update(cx, |s| s.socket_path = socket);
    });
}

/// Fails the test, instead of running it, when Skie would use any `podman` but the fake one.
/// Call it before anything that creates, starts or removes machines.
pub fn assert_fake_podman() {
    assert_eq!(
        skie_podman::machine::find_podman(),
        Some(fake_cli::executable()),
        "refusing to continue: this test would run the real podman"
    );
}

/// Polls the executor until `done` holds. The engine does blocking socket I/O on background
/// threads, so a fixed number of ticks would be flaky; this waits (bounded) instead.
pub fn wait_until(
    cx: &mut TestAppContext,
    what: &str,
    done: impl FnMut(&mut TestAppContext) -> bool,
) {
    wait_until_explained(cx, what, done, String::new);
}

/// [`wait_until`], adding `explain()` to the timeout message (say, what did happen instead).
pub fn wait_until_explained(
    cx: &mut TestAppContext,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
    explain: impl FnOnce() -> String,
) {
    // A real-time deadline, not an iteration count: the fake CLI runs as real processes,
    // and a busy Windows runner can take several seconds to start each one.
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        // Virtual time: lets timer-driven tasks (polling loops, event drains) make progress.
        cx.executor().advance_clock(Duration::from_millis(50));
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for: {what}\n{}", explain());
}

pub fn wait_connected(cx: &mut TestAppContext, engine: &Entity<Engine>) {
    wait_until(cx, "engine to connect", |cx| {
        cx.read_entity(engine, |e, _| e.is_running())
    });
}

/// Creates an `Engine` talking to the fake and waits for its first snapshot.
pub fn connected_engine(cx: &mut TestAppContext, fake: &FakePodman) -> Entity<Engine> {
    init_app(cx, fake);
    let engine = cx.new(Engine::new);
    wait_connected(cx, &engine);
    engine
}

pub struct Harness {
    pub core: crate::background::Core,
    pub engine: Entity<Engine>,
    pub skie: Entity<Skie>,
}

/// Opens the full `Skie` root view (inside `Root`, as in `main`) connected to the fake engine.
pub fn open_skie(cx: &mut TestAppContext, fake: &FakePodman) -> (Harness, VisualTestContext) {
    open_skie_with(cx, fake, true)
}

/// Like [`open_skie`]; `wait_for_engine = false` is for fakes that never connect.
pub fn open_skie_with(
    cx: &mut TestAppContext,
    fake: &FakePodman,
    wait_for_engine: bool,
) -> (Harness, VisualTestContext) {
    init_app(cx, fake);
    open_window(cx, wait_for_engine)
}

/// Opens Skie as on its very first launch: settings that never finished the setup screen.
pub fn open_skie_first_run(
    cx: &mut TestAppContext,
    fake: &FakePodman,
) -> (Harness, VisualTestContext) {
    init_app_with(cx, fake, false);
    open_window(cx, true)
}

fn open_window(cx: &mut TestAppContext, wait_for_engine: bool) -> (Harness, VisualTestContext) {
    let core = cx.update(crate::background::Core::new);
    let engine = core.engine.clone();
    let mut skie_slot = None;
    let window = cx.add_window(|window, cx| {
        let skie = cx.new(|cx| Skie::new(core.clone(), window, cx));
        skie_slot = Some(skie.clone());
        Root::new(skie, window, cx)
    });
    let vcx = VisualTestContext::from_window(window.into(), cx);
    if wait_for_engine {
        wait_connected(cx, &engine);
    } else {
        cx.run_until_parked();
    }
    (
        Harness {
            core: core.clone(),
            engine,
            skie: skie_slot.unwrap(),
        },
        vcx,
    )
}

/// An in-memory stand-in for the quadlet shell (systemd + the quadlet directory).
pub mod fake_quadlets {
    use std::{collections::BTreeMap, sync::Mutex};

    use skie_quadlet::{Result, Shell, shell::Output};

    #[derive(Default)]
    pub struct FakeShell {
        /// file name -> (content, active)
        pub files: Mutex<BTreeMap<String, (String, bool)>>,
        pub scripts: Mutex<Vec<String>>,
    }

    impl FakeShell {
        pub fn with(files: &[(&str, &str, bool)]) -> Self {
            let s = Self::default();
            for (n, c, a) in files {
                s.files
                    .lock()
                    .unwrap()
                    .insert((*n).to_owned(), ((*c).to_owned(), *a));
            }
            s
        }

        pub fn saw(&self, needle: &str) -> bool {
            self.scripts
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.contains(needle))
        }

        pub fn content(&self, name: &str) -> Option<String> {
            self.files.lock().unwrap().get(name).map(|(c, _)| c.clone())
        }
    }

    /// The first single-quoted token after `after` in `script`.
    fn quoted(script: &str, after: &str) -> Option<String> {
        let rest = &script[script.find(after)? + after.len()..];
        let start = rest.find('\'')? + 1;
        let end = start + rest[start..].find('\'')?;
        Some(rest[start..end].to_owned())
    }

    fn success(stdout: impl Into<String>) -> Output {
        Output {
            ok: true,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn failure(msg: &str) -> Output {
        Output {
            ok: false,
            stdout: String::new(),
            stderr: msg.into(),
        }
    }

    impl Shell for FakeShell {
        fn sh(&self, script: &str, stdin: Option<&str>) -> Result<Output> {
            self.scripts.lock().unwrap().push(script.to_owned());
            let mut files = self.files.lock().unwrap();
            if script.starts_with("podman quadlet list") {
                let items: Vec<_> = files
                    .iter()
                    .map(|(name, (_, active))| {
                        serde_json::json!({
                            "Name": name,
                            "UnitName": crate::quadlets::unit_name(name),
                            "Path": format!("/q/{name}"),
                            "Status": if *active { "active/running" } else { "inactive/dead" },
                            "App": "",
                        })
                    })
                    .collect();
                return Ok(success(serde_json::to_string(&items).unwrap()));
            }
            if let Some(unit) = quoted(script, "systemctl --user start ") {
                for (name, (_, active)) in files.iter_mut() {
                    if crate::quadlets::unit_name(name) == unit {
                        *active = true;
                    }
                }
                return Ok(success(""));
            }
            if script.starts_with("systemctl --user stop ")
                && !script.contains("rm -f")
                && let Some(unit) = quoted(script, "systemctl --user stop ")
            {
                for (name, (_, active)) in files.iter_mut() {
                    if crate::quadlets::unit_name(name) == unit {
                        *active = false;
                    }
                }
                return Ok(success(""));
            }
            if script.starts_with("cat ") {
                let name = quoted(script, "/").unwrap_or_default();
                return match files.get(&name) {
                    Some((c, _)) => Ok(success(c.clone())),
                    None => Ok(failure("No such file")),
                };
            }
            if script.contains("cat > ") {
                let name = quoted(script, "cat > ").unwrap_or_default();
                if script.starts_with("[ ! -e") && files.contains_key(&name) {
                    return Ok(failure(&format!("{name} already exists")));
                }
                files.insert(name, (stdin.unwrap_or_default().to_owned(), false));
                return Ok(success(""));
            }
            if script.contains("rm -f") {
                // `rm -f "$DIR"/'name'`
                let name = script.split("rm -f").nth(1).and_then(|r| quoted(r, "/"));
                files.remove(&name.unwrap_or_default());
                return Ok(success(""));
            }
            drop(files);
            if script.contains("journalctl") {
                return Ok(success("Nov 27 demo log line"));
            }
            Ok(success(""))
        }
    }
}

/// A scripted `kubectl`: records every call and answers from canned cluster state.
pub mod fake_kube {
    use std::sync::Mutex;

    use skie_kube::{Result, Runner};

    #[derive(Default)]
    pub struct FakeKubectl {
        pub calls: Mutex<Vec<(Vec<String>, Option<String>)>>,
    }

    impl FakeKubectl {
        /// Whether some call's arguments contained all of `words`, in order.
        pub fn saw(&self, words: &[&str]) -> bool {
            self.calls.lock().unwrap().iter().any(|(args, _)| {
                let mut it = args.iter();
                words.iter().all(|w| it.any(|a| a == w || a.starts_with(w)))
            })
        }

        pub fn stdin_of(&self, word: &str) -> Option<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .find(|(a, _)| a.iter().any(|x| x == word))
                .and_then(|(_, s)| s.clone())
        }
    }

    const POD: &str = r#"{"items":[{"metadata":{"name":"api-0","namespace":"web","creationTimestamp":"2026-01-01T00:00:00Z"},"spec":{"nodeName":"n1","containers":[{"name":"c"},{"name":"log"}]},"status":{"phase":"Running","containerStatuses":[{"name":"c","ready":true,"restartCount":0,"state":{"running":{}}},{"name":"log","ready":true,"restartCount":0,"state":{"running":{}}}]}}]}"#;
    const DEPLOY: &str = r#"{"items":[{"metadata":{"name":"api","namespace":"web","creationTimestamp":"2026-01-01T00:00:00Z"},"spec":{"replicas":2},"status":{"replicas":2,"readyReplicas":2,"updatedReplicas":2,"availableReplicas":2}}]}"#;
    const SERVICE: &str = r#"{"items":[{"metadata":{"name":"web","namespace":"web","creationTimestamp":"2026-01-01T00:00:00Z"},"spec":{"type":"ClusterIP","clusterIP":"10.43.0.9","ports":[{"port":80,"protocol":"TCP"}]}}]}"#;
    const JOBS: &str = r#"{"items":[{"metadata":{"name":"migrate","namespace":"web","creationTimestamp":"2026-01-01T00:00:00Z"},"spec":{"completions":1},"status":{"succeeded":1,"conditions":[{"type":"Complete","status":"True"}]}}]}"#;
    const SECRETS: &str = r#"{"items":[{"metadata":{"name":"db","namespace":"web","creationTimestamp":"2026-01-01T00:00:00Z"},"type":"Opaque","data":{"password":"aHVudGVyMg=="}}]}"#;
    const SECRET_YAML: &str = "data:\n  password: aHVudGVyMg==\nkind: Secret\n";
    const NAMESPACES: &str = r#"{"items":[{"metadata":{"name":"default"},"status":{"phase":"Active"}},{"metadata":{"name":"web"},"status":{"phase":"Active"}}]}"#;

    impl Runner for FakeKubectl {
        fn run(&self, args: &[String], stdin: Option<&str>) -> Result<String> {
            self.calls
                .lock()
                .unwrap()
                .push((args.to_vec(), stdin.map(str::to_owned)));
            let has = |w: &str| args.iter().any(|a| a == w);
            Ok(if has("get") && has("namespaces") {
                NAMESPACES.into()
            } else if has("get") && has("pods") {
                POD.into()
            } else if has("get") && has("deployments") {
                DEPLOY.into()
            } else if has("get") && has("services") {
                SERVICE.into()
            } else if has("yaml") && has("secret") {
                SECRET_YAML.into()
            } else if has("get") && has("job.batch") && has("json") {
                JOBS.into()
            } else if has("get") && has("secret") {
                SECRETS.into()
            } else if has("get") && has("json") {
                r#"{"items":[]}"#.into()
            } else if has("yaml") {
                "apiVersion: v1\nkind: Pod\nmetadata:\n  name: api-0\nstatus:\n  phase: Running\n"
                    .into()
            } else if has("describe") {
                "Name: api-0\nEvents: none\n".into()
            } else if has("logs") {
                "2026-01-01T00:00:00Z hello from the pod\n".into()
            } else {
                "done\n".into()
            })
        }
    }
}

/// A scripted `podman` + VM for the local Kubernetes cluster card.
pub mod fake_cluster {
    use std::sync::Mutex;

    use skie_kube::{Error, Result, cluster::Podman};
    use skie_quadlet::{Shell, shell::Output};

    pub struct FakeCluster {
        /// "none" | "running" | "exited"
        pub container: Mutex<&'static str>,
        pub calls: Mutex<Vec<String>>,
        /// What the VM's cgroup check answers ("ok" or "missing").
        pub prereq: Mutex<&'static str>,
    }

    impl Default for FakeCluster {
        fn default() -> Self {
            Self {
                container: Mutex::new("none"),
                calls: Mutex::default(),
                prereq: Mutex::new("ok"),
            }
        }
    }

    pub const K3S_YAML: &str = "apiVersion: v1\nclusters:\n- cluster: {server: 'https://127.0.0.1:6443', certificate-authority-data: Q0E=}\n  name: default\nusers:\n- name: default\n  user: {client-certificate-data: Q0VSVA==, client-key-data: S0VZ}\ncontexts:\n- context: {cluster: default, user: default}\n  name: default\ncurrent-context: default\n";

    impl FakeCluster {
        pub fn saw(&self, prefix: &str) -> bool {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.starts_with(prefix))
        }

        pub fn state(&self) -> &'static str {
            *self.container.lock().unwrap()
        }
    }

    impl Podman for FakeCluster {
        fn import_image(&self, reference: &str) -> Result<String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("import {reference}"));
            Ok("imported".into())
        }

        fn run(&self, args: &[String]) -> Result<String> {
            let line = args.join(" ");
            self.calls.lock().unwrap().push(line.clone());
            let mut st = self.container.lock().unwrap();
            if line.starts_with("container inspect") {
                return match *st {
                    "none" => Err(Error::Podman {
                        command: "container".into(),
                        stderr: "no such container".into(),
                    }),
                    s => Ok(s.to_owned()),
                };
            }
            if line.starts_with("exec skie-k3s sh -c") {
                return if *st == "running" {
                    Ok(String::new())
                } else {
                    Err(Error::Invalid("not ready".into()))
                };
            }
            if line.starts_with("exec skie-k3s cat") {
                return Ok(K3S_YAML.into());
            }
            if line.starts_with("run ") || line.starts_with("start ") {
                *st = "running";
            } else if line.starts_with("stop ") {
                *st = "exited";
            } else if line.starts_with("rm ") {
                *st = "none";
            }
            drop(st);
            Ok(String::new())
        }
    }

    /// The VM side: answers the cgroup prerequisite check.
    pub struct FakeVm(pub std::sync::Arc<FakeCluster>);

    impl Shell for FakeVm {
        fn sh(&self, script: &str, stdin: Option<&str>) -> skie_quadlet::Result<Output> {
            self.0
                .calls
                .lock()
                .unwrap()
                .push(format!("vm: {}", script.lines().next().unwrap_or_default()));
            let _ = stdin;
            Ok(Output {
                ok: true,
                stdout: format!("{}\n", self.0.prereq.lock().unwrap()),
                stderr: String::new(),
            })
        }
    }

    /// `Podman` for an `Arc<FakeCluster>`, so the same fake can sit behind the VM shell too.
    pub struct Shared(pub std::sync::Arc<FakeCluster>);

    impl Podman for Shared {
        fn run(&self, args: &[String]) -> Result<String> {
            self.0.run(args)
        }

        fn import_image(&self, reference: &str) -> Result<String> {
            self.0.import_image(reference)
        }
    }
}
