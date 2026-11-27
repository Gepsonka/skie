//! Shared harness for the GPUI tests: a scripted fake Podman API on a unix socket, and helpers
//! that boot the real `Engine` / `Skie` views against it inside gpui's test platform.

use std::{
    io::{Read, Write},
    os::unix::net::UnixListener,
    path::PathBuf,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread,
    time::Duration,
};

use gpui::{App, AppContext as _, Entity, TestAppContext, VisualTestContext};
use gpui_component::Root;

use crate::{app::Skie, engine::Engine, extensions::Extensions, settings};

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
    stop: Arc<AtomicBool>,
}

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
        // Unix socket paths are limited to ~104 bytes on macOS, so keep this short.
        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let socket = std::env::temp_dir().join(format!("skie-g{}-{n}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).expect("bind fake podman socket");
        listener.set_nonblocking(true).unwrap();

        let requests = Arc::new(Mutex::new(Vec::new()));
        let bodies: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let routes: Arc<Mutex<Vec<Route>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (requests, bodies, routes, stop) = (
                requests.clone(),
                bodies.clone(),
                routes.clone(),
                stop.clone(),
            );
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((conn, _)) => {
                            conn.set_nonblocking(false).ok();
                            let (requests, bodies, routes) =
                                (requests.clone(), bodies.clone(), routes.clone());
                            thread::spawn(move || handle(conn, &requests, &bodies, &routes));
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
            stop,
        }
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
    mut conn: std::os::unix::net::UnixStream,
    requests: &Mutex<Vec<String>>,
    bodies: &Mutex<Vec<(String, String)>>,
    routes: &Mutex<Vec<Route>>,
) {
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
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
    let target = match target.strip_prefix("/v") {
        Some(rest) => rest.find('/').map_or(target, |i| &rest[i..]),
        None => target,
    };
    let line = format!("{method} {target}");
    let body = text
        .split_once("\r\n\r\n")
        .map_or("", |(_, b)| b)
        .to_owned();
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
pub fn init_app(cx: &mut TestAppContext, fake: &FakePodman) {
    isolate_environment();
    cx.executor().allow_parking();
    let socket = fake.socket.display().to_string();
    cx.update(|cx: &mut App| {
        gpui_component::init(cx);
        // Each app gets its own settings file, so tests that change preferences can't leak
        // into each other (they run in parallel and share one process).
        let n = NEXT_SOCKET.fetch_add(1, Ordering::SeqCst);
        let file = std::env::temp_dir()
            .join(format!("skie-gpui-tests-{}", std::process::id()))
            .join(format!("settings-{n}.json"));
        settings::init_at(cx, Some(file));
        crate::palette::bind_keys(cx);
        settings::update(cx, |s| s.socket_path = socket);
    });
}

/// Polls the executor until `done` holds. The engine does blocking socket I/O on background
/// threads, so a fixed number of ticks would be flaky; this waits (bounded) instead.
pub fn wait_until(
    cx: &mut TestAppContext,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    for _ in 0..400 {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        // Virtual time: lets timer-driven tasks (polling loops, event drains) make progress.
        cx.executor().advance_clock(Duration::from_millis(50));
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for: {what}");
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
    let engine = cx.new(Engine::new);
    let mut skie_slot = None;
    let window = cx.add_window(|window, cx| {
        let provider = engine.read(cx).client_provider();
        let extensions = cx.new(|cx| Extensions::new(provider, cx));
        let skie = cx.new(|cx| Skie::new(engine.clone(), extensions, window, cx));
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
            engine,
            skie: skie_slot.unwrap(),
        },
        vcx,
    )
}
