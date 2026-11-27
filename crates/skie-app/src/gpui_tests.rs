//! GPUI tests: the real `Engine` and `Skie` views, driven on gpui's test platform against a
//! scripted fake Podman API (see `test_support`). They cover state flow (connect, actions,
//! failures), routing, keyboard shortcuts, the command palette, and clicks on real elements.

use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext};

use crate::{
    app::{Page, Route},
    engine::Connection,
    tasks::TaskState,
    test_support::{FakePodman, Harness, connected_engine, init_app, open_skie, wait_until},
};

const WEB: &str = "aaaaaaaaaaaa0000";
const DB: &str = "bbbbbbbbbbbb1111";

fn leak(s: impl Into<String>) -> &'static str {
    Box::leak(s.into().into_boxed_str())
}

/// Clicks the centre of the element registered under `selector` (see `debug_selector`).
fn click(vcx: &mut VisualTestContext, selector: &str) {
    let bounds = vcx
        .debug_bounds(leak(selector))
        .unwrap_or_else(|| panic!("no element with selector {selector:?} on screen"));
    vcx.simulate_click(bounds.center(), Modifiers::none());
}

fn route(h: &Harness, vcx: &mut VisualTestContext) -> Route {
    h.skie.read_with(vcx, |s, _| s.route.clone())
}

fn go(h: &Harness, vcx: &mut VisualTestContext, route: Route) {
    h.skie
        .update_in(vcx, |s, window, cx| s.go(route, window, cx));
    vcx.run_until_parked();
}

const CMD: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl"
};

// ---------------------------------------------------------------- Engine

#[gpui::test]
async fn engine_connects_and_hides_infra_containers(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let engine = connected_engine(cx, &fake);
    engine.read_with(cx, |e, _| {
        assert!(matches!(e.connection, Connection::Running));
        let names: Vec<&str> = e
            .snapshot
            .containers
            .iter()
            .map(|c| c.names[0].as_str())
            .collect();
        assert_eq!(names, ["web", "db"], "the pod infra container is hidden");
        assert_eq!(e.snapshot.images.len(), 1);
    });
    assert!(fake.saw("GET /libpod/containers/json"));
}

#[gpui::test]
async fn engine_is_not_running_when_the_api_is_unreachable(cx: &mut TestAppContext) {
    // Every route 404s, so the ping fails.
    let fake = FakePodman::empty();
    init_app(cx, &fake);
    let engine = cx.new(crate::engine::Engine::new);
    wait_until(cx, "the engine to give up connecting", |cx| {
        cx.read_entity(&engine, |e, _| e.connection != Connection::Connecting)
    });
    engine.read_with(cx, |e, _| assert!(!e.is_running()));
}

#[gpui::test]
async fn run_task_records_success_and_refreshes(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("POST", &format!("/libpod/containers/{DB}/start"), 204, "");
    let engine = connected_engine(cx, &fake);
    let before = fake
        .requests()
        .iter()
        .filter(|r| r.starts_with("GET /libpod/containers/json"))
        .count();

    engine.update(cx, |e, cx| {
        e.run_task("Start db", vec![format!("container:{DB}")], cx, |c| {
            c.start_container(DB)
        });
    });
    wait_until(cx, "the task to finish", |cx| {
        cx.read_entity(&engine, |e, _| {
            e.tasks
                .newest_first()
                .next()
                .is_some_and(|t| !t.is_running())
        })
    });

    engine.read_with(cx, |e, _| {
        let task = e.tasks.newest_first().next().unwrap();
        assert_eq!(task.title, "Start db");
        assert_eq!(task.state, TaskState::Succeeded);
    });
    assert!(fake.saw(&format!("POST /libpod/containers/{DB}/start")));
    wait_until(cx, "a refresh after the action", |_| {
        fake.requests()
            .iter()
            .filter(|r| r.starts_with("GET /libpod/containers/json"))
            .count()
            > before
    });
}

#[gpui::test]
async fn run_task_surfaces_the_api_error_message(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        &format!("/libpod/containers/{WEB}/stop"),
        500,
        r#"{"cause":"internal","message":"container is wedged","response":500}"#,
    );
    let engine = connected_engine(cx, &fake);
    engine.update(cx, |e, cx| {
        e.run_task("Stop web", vec![format!("container:{WEB}")], cx, |c| {
            c.stop_container(WEB)
        });
    });
    wait_until(cx, "the task to fail", |cx| {
        cx.read_entity(&engine, |e, _| e.tasks.failed() > 0)
    });
    engine.read_with(cx, |e, _| {
        match &e.tasks.newest_first().next().unwrap().state {
            TaskState::Failed(msg) => assert!(msg.contains("container is wedged"), "got {msg:?}"),
            other => panic!("expected a failure, got {other:?}"),
        }
    });
}

// ------------------------------------------------------------------ Views

#[gpui::test]
async fn skie_starts_on_the_dashboard_and_navigates(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Dashboard));

    go(&h, &mut vcx, Route::Page(Page::Images));
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Images));
    go(&h, &mut vcx, Route::Container(WEB.into()));
    assert_eq!(route(&h, &mut vcx), Route::Container(WEB.into()));
}

#[gpui::test]
async fn every_page_renders_and_shows_in_the_sidebar(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    for page in Page::ALL {
        go(&h, &mut vcx, Route::Page(page));
        vcx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        for p in Page::ALL {
            assert!(
                vcx.debug_bounds(leak(format!("nav-{}", p.label())))
                    .is_some(),
                "sidebar entry {:?} missing while on {page:?}",
                p.label()
            );
        }
    }
}

#[gpui::test]
async fn clicking_a_sidebar_entry_navigates(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.run_until_parked();
    click(&mut vcx, "nav-Containers");
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Containers));
    click(&mut vcx, "nav-Images");
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Images));
}

#[gpui::test]
async fn keyboard_shortcut_switches_pages(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.run_until_parked();
    vcx.simulate_keystrokes(&format!("{CMD}-2"));
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Containers));
    vcx.simulate_keystrokes(&format!("{CMD}-3"));
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Images));
}

#[gpui::test]
async fn command_palette_opens_filters_and_navigates(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.run_until_parked();
    assert!(h.skie.read_with(&vcx, |s, _| s.palette.is_none()));

    vcx.simulate_keystrokes(&format!("{CMD}-k"));
    assert!(
        h.skie.read_with(&vcx, |s, _| s.palette.is_some()),
        "cmd-k opens the palette"
    );

    vcx.simulate_input("networks");
    vcx.simulate_keystrokes("enter");
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Networks));
    assert!(
        h.skie.read_with(&vcx, |s, _| s.palette.is_none()),
        "running a command closes the palette"
    );
}

#[gpui::test]
async fn escape_closes_the_palette(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.run_until_parked();
    vcx.simulate_keystrokes(&format!("{CMD}-k"));
    assert!(h.skie.read_with(&vcx, |s, _| s.palette.is_some()));
    vcx.simulate_keystrokes("escape");
    assert!(h.skie.read_with(&vcx, |s, _| s.palette.is_none()));
}

#[gpui::test]
async fn clicking_start_on_a_stopped_container_calls_the_api(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("POST", &format!("/libpod/containers/{DB}/start"), 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Containers));

    click(&mut vcx, &format!("start-{DB}"));
    wait_until(cx, "the start request", |_| {
        fake.saw(&format!("POST /libpod/containers/{DB}/start"))
    });
    // The running container offers Stop instead of Start.
    assert!(vcx.debug_bounds(leak(format!("stop-{WEB}"))).is_some());
    assert!(vcx.debug_bounds(leak(format!("start-{WEB}"))).is_none());
    // The infra container never shows up.
    assert!(vcx.debug_bounds(leak("start-cccccccccccc2222")).is_none());
    assert!(vcx.debug_bounds(leak("stop-cccccccccccc2222")).is_none());
}

#[gpui::test]
async fn deleting_a_container_goes_through_the_task_manager(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "DELETE",
        &format!("/libpod/containers/{DB}?force=true"),
        200,
        "[]",
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Containers));

    click(&mut vcx, &format!("rm-{DB}"));
    wait_until(cx, "the delete request", |_| {
        fake.requests()
            .iter()
            .any(|r| r.starts_with("DELETE /libpod/containers/") && r.contains(DB))
    });
    wait_until(cx, "a task to be recorded", |cx| {
        cx.read_entity(&h.engine, |e, _| e.tasks.newest_first().next().is_some())
    });
    h.engine.read_with(&vcx, |e, _| {
        assert!(e.tasks.newest_first().next().unwrap().title.contains("db"));
    });
}

#[gpui::test]
async fn pulling_an_image_from_the_images_page_hits_the_engine(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/images/create",
        200,
        "{\"status\":\"Pulling\"}\n{\"status\":\"Download complete\"}\n",
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Images));

    h.skie.update_in(&mut vcx, |s, window, cx| {
        s.pull
            .update(cx, |input, cx| input.set_value("alpine:3.20", window, cx));
        s.pull_image(window, cx);
    });
    wait_until(cx, "the pull request", |_| fake.saw("POST /images/create"));
    assert!(
        fake.requests()
            .iter()
            .any(|r| r.starts_with("POST /images/create") && r.contains("alpine")),
        "requests: {:?}",
        fake.requests()
    );
    // The input is cleared once the pull starts.
    h.skie
        .read_with(&vcx, |s, cx| assert!(s.pull.read(cx).value().is_empty()));
}

#[gpui::test]
async fn offline_engine_shows_the_connection_state_instead_of_lists(cx: &mut TestAppContext) {
    let fake = FakePodman::empty();
    let (h, mut vcx) = open_skie_offline(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Containers));
    h.engine.read_with(&vcx, |e, _| assert!(!e.is_running()));
    // No container actions exist while offline.
    assert!(vcx.debug_bounds(leak(format!("start-{DB}"))).is_none());
}

#[gpui::test]
async fn typing_in_the_search_box_filters_the_container_list(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Containers));
    assert!(vcx.debug_bounds(leak(format!("start-{DB}"))).is_some());
    assert!(vcx.debug_bounds(leak(format!("stop-{WEB}"))).is_some());

    h.skie.update_in(&mut vcx, |s, window, cx| {
        s.filter
            .update(cx, |input, cx| input.set_value("web", window, cx));
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(leak(format!("stop-{WEB}"))).is_some());
    assert!(
        vcx.debug_bounds(leak(format!("start-{DB}"))).is_none(),
        "db no longer matches the filter"
    );

    // Navigating away clears the filter again.
    go(&h, &mut vcx, Route::Page(Page::Containers));
    assert!(vcx.debug_bounds(leak(format!("start-{DB}"))).is_some());
}

#[gpui::test]
async fn submitting_the_run_form_creates_and_starts_a_container(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/containers/create",
        201,
        r#"{"Id":"newcontainer01"}"#,
    );
    fake.route("POST", "/libpod/containers/newcontainer01/start", 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Run("alpine:3.20".into()));

    h.skie.update_in(&mut vcx, |s, window, cx| {
        let form = s.run.as_ref().expect("the run form opens");
        form.name
            .update(cx, |i, cx| i.set_value("web2", window, cx));
        form.ports
            .update(cx, |i, cx| i.set_value("8080:80", window, cx));
        form.env
            .update(cx, |i, cx| i.set_value("MODE=test", window, cx));
        s.submit_run(window, cx);
    });
    wait_until(cx, "the container to be started", |_| {
        fake.saw("POST /libpod/containers/newcontainer01/start")
    });

    let body = fake
        .body_of("POST /libpod/containers/create")
        .expect("create request recorded");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["name"], "web2");
    assert!(json["image"].as_str().unwrap().contains("alpine:3.20"));
    assert!(
        body.contains("8080") && body.contains("MODE"),
        "body: {body}"
    );
    // Submitting returns to the containers page.
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Containers));
}

#[gpui::test]
async fn an_empty_image_is_rejected_by_the_run_form(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Run(String::new()));
    h.skie
        .update_in(&mut vcx, |s, window, cx| s.submit_run(window, cx));
    vcx.run_until_parked();
    assert!(!fake.saw("POST /libpod/containers/create"));
    h.engine.read_with(&vcx, |e, _| {
        assert!(e.last_error.is_some(), "a validation error is shown")
    });
    assert!(matches!(route(&h, &mut vcx), Route::Run(_)));
}

#[gpui::test]
async fn opening_a_container_loads_its_inspect_data(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        &format!("/libpod/containers/{WEB}/json"),
        200,
        r#"{"Id":"aaaaaaaaaaaa0000","Name":"web","State":{"Status":"running"}}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_until(cx, "the inspect request", |_| {
        fake.saw(&format!("GET /libpod/containers/{WEB}/json"))
    });
    h.skie
        .read_with(&vcx, |s, _| assert!(s.detail.inspect.is_some()));
}

fn open_skie_offline(cx: &mut TestAppContext, fake: &FakePodman) -> (Harness, VisualTestContext) {
    crate::test_support::open_skie_with(cx, fake, false)
}
