//! GPUI tests: the real `Engine` and `Skie` views, driven on gpui's test platform against a
//! scripted fake Podman API (see `test_support`). They cover state flow (connect, actions,
//! failures), routing, keyboard shortcuts, the command palette, and clicks on real elements.

#![allow(
    unsafe_code,
    reason = "one test sets an environment variable before starting any forward; see its SAFETY comment"
)]
#![allow(
    clippy::unused_async,
    reason = "`#[gpui::test]` functions must be async"
)]
#![allow(
    clippy::needless_pass_by_ref_mut,
    reason = "gpui test contexts are passed as `&mut` by the test macro"
)]

use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext};

use crate::{
    app::{Page, Route},
    engine::Connection,
    tasks::TaskState,
    test_support::{
        FakePodman, Harness, connected_engine, init_app, open_skie, open_skie_first_run,
        open_skie_with, wait_until,
    },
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

/// What a text area holds after a click just above its lower edge and typing `#`. Nothing is typed
/// there if the input does not fill the area.
fn typed_at_the_bottom(
    vcx: &mut VisualTestContext,
    selector: &str,
    input: &gpui::Entity<gpui_component::input::InputState>,
) -> String {
    vcx.update(|window, _| window.blur());
    let area = vcx.debug_bounds(leak(selector)).expect("a text area");
    assert!(area.size.height > gpui::px(70.), "{selector}: {area:?}");
    let low = gpui::point(area.center().x, area.bottom() - gpui::px(14.));
    vcx.simulate_click(low, Modifiers::none());
    vcx.simulate_input("#");
    input.read_with(vcx, |s, _| s.value().to_string())
}

#[gpui::test]
async fn text_areas_are_as_high_as_they_look(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::PlayKube);
    let yaml = h.skie.read_with(&vcx, |s, _| {
        s.res.kube_form.as_ref().expect("a form").yaml.clone()
    });
    assert_eq!(typed_at_the_bottom(&mut vcx, "play-kube-yaml", &yaml), "#");
    go(&h, &mut vcx, Route::Build);
    let args = h.skie.read_with(&vcx, |s, _| {
        s.build_form.as_ref().expect("a form").args.clone()
    });
    assert_eq!(typed_at_the_bottom(&mut vcx, "build-args", &args), "#");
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
async fn shortcuts_reach_pages_past_the_ninth(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.run_until_parked();
    // ⌘0 is the tenth page, ⌘⇧1…⌘⇧8 the eleventh to eighteenth.
    vcx.simulate_keystrokes(&format!("{CMD}-0"));
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::ALL[9]));
    for (key, idx) in [(1, 10), (3, 12), (8, 17)] {
        vcx.simulate_keystrokes(&format!("{CMD}-shift-{key}"));
        assert_eq!(route(&h, &mut vcx), Route::Page(Page::ALL[idx]), "⌘⇧{key}");
    }
    // The last one is Settings; its nav label shows its shortcut.
    assert_eq!(Page::ALL[17], Page::Settings);
}

#[gpui::test]
async fn registries_tabs_switch_between_search_and_credentials(cx: &mut TestAppContext) {
    use crate::registries::Tab;
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Registries));
    let tab = |h: &Harness, vcx: &mut VisualTestContext| {
        h.skie.read_with(vcx, |s, cx| s.registries.read(cx).tab)
    };
    assert_eq!(tab(&h, &mut vcx), Tab::Search);

    click(&mut vcx, "reg-tab-Credentials");
    vcx.run_until_parked();
    assert_eq!(tab(&h, &mut vcx), Tab::Credentials);
    // The add-credential form is now on screen.
    assert!(vcx.debug_bounds("reg-save").is_some());

    click(&mut vcx, "reg-tab-Search images");
    vcx.run_until_parked();
    assert_eq!(tab(&h, &mut vcx), Tab::Search);
}

/// Types into the Registries page's credential form.
fn fill_credentials(h: &Harness, vcx: &mut VisualTestContext, host: &str, user: &str, pass: &str) {
    h.skie.update_in(vcx, |s, window, cx| {
        s.registries.update(cx, |r, cx| {
            for (input, text) in [(&r.host, host), (&r.user, user), (&r.pass, pass)] {
                input.update(cx, |i, cx| i.set_value(text.to_owned(), window, cx));
            }
        });
    });
}

fn stored_hosts(h: &Harness, vcx: &mut VisualTestContext) -> Vec<(String, String)> {
    h.skie.read_with(vcx, |s, cx| {
        s.registries
            .read(cx)
            .entries
            .iter()
            .map(|e| (e.registry.clone(), e.username.clone()))
            .collect()
    })
}

fn notice_text(h: &Harness, vcx: &mut VisualTestContext) -> Option<String> {
    use crate::registries::Notice;
    h.skie.read_with(vcx, |s, cx| {
        s.registries.read(cx).notice.as_ref().map(|n| match n {
            Notice::Ok(t) | Notice::Err(t) => t.clone(),
        })
    })
}

#[gpui::test]
async fn saving_and_removing_registry_credentials_uses_the_keychain_not_the_real_one(
    cx: &mut TestAppContext,
) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Registries));
    click(&mut vcx, "reg-tab-Credentials");
    vcx.run_until_parked();

    fill_credentials(&h, &mut vcx, "Registry.Save.Test/", " ann ", "s3cret");
    click(&mut vcx, "reg-save");
    wait_until(cx, "the credential to be saved", |cx| {
        cx.read_entity(&h.skie, |s, cx| !s.registries.read(cx).saving)
            && cx.read_entity(&h.skie, |s, cx| !s.registries.read(cx).entries.is_empty())
    });
    vcx.run_until_parked();

    // The host was normalised, the user trimmed, and the form cleared.
    let entries = stored_hosts(&h, &mut vcx);
    assert!(
        entries.contains(&("registry.save.test".to_owned(), "ann".to_owned())),
        "{entries:?}"
    );
    assert!(
        notice_text(&h, &mut vcx)
            .unwrap()
            .contains("Saved credentials for registry.save.test")
    );
    let host_field = h.skie.read_with(&vcx, |s, cx| {
        s.registries.read(cx).host.read(cx).value().to_string()
    });
    assert_eq!(host_field, "");
    // The password went to the (in-memory) secret store, and a pull from that registry finds it.
    let auth = crate::keychain::credentials()
        .auth_for_reference("registry.save.test/team/app:1")
        .unwrap()
        .expect("a stored credential");
    assert_eq!(
        (auth.username.as_str(), auth.password.as_str()),
        ("ann", "s3cret")
    );
    // The saved row is listed, with a Remove button.
    assert!(vcx.debug_bounds("reg-rm-registry.save.test").is_some());

    click(&mut vcx, "reg-rm-registry.save.test");
    wait_until(cx, "the credential to be removed", |cx| {
        cx.read_entity(&h.skie, |s, cx| {
            !s.registries
                .read(cx)
                .entries
                .iter()
                .any(|e| e.registry == "registry.save.test")
        })
    });
    assert!(
        notice_text(&h, &mut vcx)
            .unwrap()
            .contains("Removed credentials for registry.save.test")
    );
    assert!(
        crate::keychain::credentials()
            .auth_for("registry.save.test")
            .unwrap()
            .is_none()
    );
}

#[gpui::test]
async fn incomplete_credentials_are_rejected_with_a_message(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Registries));
    click(&mut vcx, "reg-tab-Credentials");
    vcx.run_until_parked();

    fill_credentials(&h, &mut vcx, "registry.incomplete.test", "ann", "");
    click(&mut vcx, "reg-save");
    wait_until(cx, "the rejection", |cx| {
        cx.read_entity(&h.skie, |s, cx| s.registries.read(cx).notice.is_some())
    });
    assert!(
        notice_text(&h, &mut vcx)
            .unwrap()
            .contains("enter both a username and a password")
    );
    // Nothing was stored, and what the user typed is still there to fix.
    assert!(
        !stored_hosts(&h, &mut vcx)
            .iter()
            .any(|(r, _)| r == "registry.incomplete.test")
    );
    let host_field = h.skie.read_with(&vcx, |s, cx| {
        s.registries.read(cx).host.read(cx).value().to_string()
    });
    assert_eq!(host_field, "registry.incomplete.test");
}

#[gpui::test]
async fn extension_suggested_registries_fill_the_credentials_form(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    let extensions = h.skie.read_with(&vcx, |s, _| s.extensions.clone());
    wait_until(cx, "the registry suggestion", |cx| {
        cx.read_entity(&extensions, |e, _| !e.suggested_registries().is_empty())
    });
    let suggested = extensions.read_with(&vcx, |e, _| e.suggested_registries());
    assert_eq!(suggested.len(), 1);
    assert_eq!(suggested[0].url, "registry.hello.example:5000");
    assert_eq!(suggested[0].extension, "Hello Extension");

    go(&h, &mut vcx, Route::Page(Page::Registries));
    click(&mut vcx, "reg-tab-Credentials");
    vcx.run_until_parked();
    click(&mut vcx, "reg-suggest-registry.hello.example:5000");
    vcx.run_until_parked();
    let host = h.skie.read_with(&vcx, |s, cx| {
        s.registries.read(cx).host.read(cx).value().to_string()
    });
    assert_eq!(host, "registry.hello.example:5000");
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
async fn text_scale_shortcuts_resize_all_text_and_survive_theme_changes(cx: &mut TestAppContext) {
    use gpui::px;
    use gpui_component::ActiveTheme as _;
    let fake = FakePodman::healthy();
    let (_h, mut vcx) = open_skie(cx, &fake);
    vcx.run_until_parked();
    // What text actually uses: the window's rem size, which gpui-component's `Root` takes from
    // its theme on every frame (so scaling only the window would be undone at once).
    let sizes = |vcx: &mut VisualTestContext| {
        vcx.update(|window, cx| (window.rem_size(), cx.theme().font_size))
    };
    assert_eq!(sizes(&mut vcx), (px(16.), px(16.)));

    vcx.simulate_keystrokes(&format!("{CMD}-="));
    vcx.run_until_parked();
    let (rem, theme) = sizes(&mut vcx);
    assert!((f32::from(rem) - 17.6).abs() < 0.01, "{rem:?}");
    assert_eq!(rem, theme);

    // Switching light/dark resets the theme's font size; the scale must be put back.
    vcx.update(crate::settings::apply_appearance);
    vcx.run_until_parked();
    let (rem, theme) = sizes(&mut vcx);
    assert!(
        (f32::from(rem) - 17.6).abs() < 0.01 && rem == theme,
        "{rem:?}"
    );

    vcx.simulate_keystrokes(&format!("{CMD}--"));
    vcx.simulate_keystrokes(&format!("{CMD}--"));
    vcx.run_until_parked();
    assert!((f32::from(sizes(&mut vcx).0) - 14.4).abs() < 0.01);

    vcx.simulate_keystrokes(&format!("{CMD}-shift-0"));
    vcx.run_until_parked();
    assert_eq!(sizes(&mut vcx), (px(16.), px(16.)));
}

#[gpui::test]
async fn tables_scroll_sideways_instead_of_squeezing_columns_at_large_text(
    cx: &mut TestAppContext,
) {
    use gpui::{Modifiers, ScrollDelta, ScrollWheelEvent, TouchPhase, point, px};
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Containers));
    wait_for_element(cx, &mut vcx, "containers-table-grid");
    let width =
        |vcx: &mut VisualTestContext, id: &'static str| vcx.debug_bounds(id).unwrap().size.width;

    // A normal window at the default size: everything fits.
    vcx.simulate_resize(gpui::size(px(1100.), px(700.)));
    vcx.run_until_parked();
    assert!(width(&mut vcx, "containers-table-grid") <= width(&mut vcx, "containers-table-x"));

    // At 200% the columns need more room than the window has: the grid grows past its viewport
    // (instead of every column shrinking to nothing) and scrolls.
    for _ in 0..10 {
        vcx.simulate_keystrokes(&format!("{CMD}-="));
    }
    vcx.simulate_resize(gpui::size(px(1000.), px(640.)));
    vcx.run_until_parked();
    let (grid, view) = (
        width(&mut vcx, "containers-table-grid"),
        width(&mut vcx, "containers-table-x"),
    );
    assert!(
        grid > view,
        "grid {grid:?} should overflow its viewport {view:?}"
    );
    let before = vcx.debug_bounds("containers-table-grid").unwrap().origin.x;
    let centre = vcx.debug_bounds("containers-table-x").unwrap().center();
    vcx.simulate_event(ScrollWheelEvent {
        position: centre,
        delta: ScrollDelta::Pixels(point(px(-120.), px(0.))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
    });
    vcx.run_until_parked();
    let after = vcx.debug_bounds("containers-table-grid").unwrap().origin.x;
    assert!(after < before, "scrolled from {before:?} to {after:?}");

    // The action buttons are reachable by scrolling, so nothing is cut off for good.
    assert!(vcx.debug_bounds("stop-aaaaaaaaaaaa0000").is_some());
}

#[gpui::test]
async fn pulls_send_the_stored_credential_for_that_registry_only(cx: &mut TestAppContext) {
    // `open_skie` installs the in-memory credential store, so it comes before any credential use.
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/images/create",
        200,
        "{\"status\":\"Done\"}
",
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    let creds = crate::keychain::credentials();
    creds
        .add("registry.pull.test", "bob", "hunter2")
        .expect("store a credential");
    let expected = creds
        .auth_for("registry.pull.test")
        .unwrap()
        .expect("stored")
        .header_value();
    go(&h, &mut vcx, Route::Page(Page::Images));
    let pull = |h: &Harness, vcx: &mut VisualTestContext, reference: &'static str| {
        h.skie.update_in(vcx, |s, window, cx| {
            s.pull
                .update(cx, |input, cx| input.set_value(reference, window, cx));
            s.pull_image(window, cx);
        });
    };

    pull(&h, &mut vcx, "registry.pull.test/team/app:1");
    wait_until(cx, "the authenticated pull", |_| {
        fake.registry_auth_of("POST /images/create").is_some()
    });
    assert_eq!(
        fake.registry_auth_of("POST /images/create").as_deref(),
        Some(expected.as_str())
    );

    // An image on another registry goes out anonymously: the credential is not leaked to it.
    wait_until(cx, "the first pull to finish", |cx| {
        cx.read_entity(&h.skie, |s, cx| !s.transfers.read(cx).pulling())
    });
    pull(&h, &mut vcx, "docker.io/library/alpine:3.20");
    wait_until(cx, "the anonymous pull", |_| {
        fake.requests()
            .iter()
            .any(|r| r.starts_with("POST /images/create") && r.contains("alpine"))
    });
    assert_eq!(
        fake.requests()
            .iter()
            .filter(|r| r.starts_with("POST /images/create"))
            .count(),
        2
    );
    let auth_headers = fake
        .bodies_matching("X-Registry-Auth POST /images/create")
        .len();
    assert_eq!(
        auth_headers, 1,
        "only the matching registry got credentials"
    );
    creds.remove("registry.pull.test").unwrap();
}

#[gpui::test]
async fn an_extension_can_keep_a_login_that_pulls_then_use(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("POST", "/images/create", 200, "{\"status\":\"Done\"}\n");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Registries));
    click(&mut vcx, "reg-tab-Credentials");
    wait_for_element(cx, &mut vcx, "reg-keep-Hello Vault");
    click(&mut vcx, "reg-keep-Hello Vault");

    // What the extension says is shown, and what was typed stays.
    fill_credentials(&h, &mut vcx, "registry.vault.test", "eve", "wrong");
    click(&mut vcx, "reg-save");
    wait_until(cx, "the refusal", |cx| {
        cx.read_entity(&h.skie, |s, cx| s.registries.read(cx).notice.is_some())
    });
    let notice = notice_text(&h, &mut vcx).unwrap();
    assert!(notice.contains("refused the password"), "{notice}");

    fill_credentials(
        &h,
        &mut vcx,
        "https://registry.vault.test/",
        "eve",
        "s3cret",
    );
    click(&mut vcx, "reg-save");
    wait_until(cx, "the login in the list", |cx| {
        cx.read_entity(&h.skie, |s, cx| {
            skie_extensions::provided_logins(&s.extensions.read(cx).list)
                .iter()
                .any(|l| l.registry == "registry.vault.test" && l.username == "eve")
        })
    });
    assert!(
        stored_hosts(&h, &mut vcx)
            .iter()
            .all(|(host, _)| host != "registry.vault.test"),
        "nothing went to the keychain"
    );

    go(&h, &mut vcx, Route::Page(Page::Images));
    h.skie.update_in(&mut vcx, |s, window, cx| {
        s.pull.update(cx, |input, cx| {
            input.set_value("registry.vault.test/app:1", window, cx);
        });
        s.pull_image(window, cx);
    });
    wait_until(cx, "the authenticated pull", |_| {
        fake.registry_auth_of("POST /images/create").is_some()
    });
    let expected = skie_podman::registry::RegistryAuth {
        registry: "registry.vault.test".to_owned(),
        username: "eve".to_owned(),
        password: "s3cret".to_owned(),
    };
    assert_eq!(
        fake.registry_auth_of("POST /images/create"),
        Some(expected.header_value())
    );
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
async fn more_run_options_unfold_and_reach_podman(cx: &mut TestAppContext) {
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
        let form = s.run.as_mut().expect("the run form opens");
        assert!(!form.options.open, "folded at first");
        form.options.open = true;
        form.interactive = true;
        form.options.read_only = true;
        let options = &form.options;
        for (input, value) in [
            (&options.hostname, "box"),
            (&options.dns, "1.1.1.1"),
            (&options.hosts, "db:nowhere"),
            (&options.cap_drop, "all"),
        ] {
            input.update(cx, |i, cx| i.set_value(value, window, cx));
        }
        s.submit_run(window, cx);
    });
    vcx.run_until_parked();
    assert!(!fake.saw("POST /libpod/containers/create"));
    h.engine.read_with(&vcx, |e, _| {
        let error = e.last_error.as_deref().unwrap_or_default();
        assert!(error.contains("db:nowhere"), "{error}");
    });

    h.skie.update_in(&mut vcx, |s, window, cx| {
        let hosts = s.run.as_ref().unwrap().options.hosts.clone();
        hosts.update(cx, |i, cx| i.set_value("db:10.0.0.5", window, cx));
        s.submit_run(window, cx);
    });
    wait_until(cx, "the container to be started", |_| {
        fake.saw("POST /libpod/containers/newcontainer01/start")
    });
    let body = fake
        .body_of("POST /libpod/containers/create")
        .expect("create request recorded");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["terminal"], true);
    assert_eq!(json["hostname"], "box");
    assert_eq!(json["dns_server"][0], "1.1.1.1");
    assert_eq!(json["hostadd"][0], "db:10.0.0.5");
    assert_eq!(json["cap_drop"][0], "ALL");
    assert_eq!(json["read_only_filesystem"], true);
    assert!(json.get("privileged").is_none());
}

#[gpui::test]
async fn an_empty_image_is_rejected_by_the_run_form(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Run(String::new()));
    h.skie.update_in(&mut vcx, super::app::Skie::submit_run);
    vcx.run_until_parked();
    assert!(!fake.saw("POST /libpod/containers/create"));
    h.engine.read_with(&vcx, |e, _| {
        assert!(e.last_error.is_some(), "a validation error is shown");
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

#[gpui::test]
async fn selecting_rows_shows_the_bulk_bar_and_removes_them(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("DELETE", &format!("/libpod/containers/{DB}"), 200, "[]");
    fake.route("DELETE", &format!("/libpod/containers/{WEB}"), 200, "[]");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Containers));
    assert!(
        vcx.debug_bounds(leak("bulk-Containers-Remove")).is_none(),
        "no bulk bar before selecting"
    );

    click(&mut vcx, &format!("sel-Containers-{DB}"));
    vcx.run_until_parked();
    // Only the stopped container is selected: Start applies to it, Stop to nothing.
    assert!(vcx.debug_bounds(leak("bulk-Containers-Remove")).is_some());
    click(&mut vcx, "bulk-Containers-Remove");
    wait_until(cx, "the delete request", |_| {
        fake.requests()
            .iter()
            .any(|r| r.starts_with("DELETE /libpod/containers/") && r.contains(DB))
    });
    assert!(
        !fake
            .requests()
            .iter()
            .any(|r| r.contains(WEB) && r.starts_with("DELETE")),
        "the unselected container is untouched"
    );
    // The selection is cleared once the action starts.
    h.skie.read_with(&vcx, |s, _| {
        assert!(s.lists.selected(crate::sort::List::Containers).is_empty());
    });
}

#[gpui::test]
async fn a_fresh_settings_file_opens_the_setup_screen_until_continue(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie_first_run(cx, &fake);
    assert_eq!(route(&h, &mut vcx), Route::Setup);
    assert!(!cx.read(|cx| crate::settings::get(cx).setup_done));

    // The checks run in the background and fill the list, optional items included.
    wait_until(cx, "setup checks to finish", |cx| {
        h.skie
            .read_with(cx, |s, _| s.setup.checks.is_some() && !s.setup.checking)
    });
    let checks = h
        .skie
        .read_with(&vcx, |s, _| s.setup.checks.clone().unwrap());
    let ids: Vec<_> = checks.iter().map(|c| c.id).collect();
    assert_eq!(
        ids,
        ["podman", "engine", "quadlets", "compose", "kubernetes"]
    );
    assert!(
        checks
            .iter()
            .filter(|c| c.optional)
            .all(|c| c.id != "podman")
    );
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("setup-row-kubernetes").is_some());
    assert!(vcx.debug_bounds("setup-summary").is_some());

    click(&mut vcx, "setup-continue");
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Dashboard));
    assert!(cx.read(|cx| crate::settings::get(cx).setup_done));
}

/// An engine that does not answer leads to the Troubleshooting page, which notices when it does.
#[gpui::test]
async fn an_unreachable_engine_leads_to_troubleshooting(cx: &mut TestAppContext) {
    let fake = FakePodman::empty();
    let (h, mut vcx) = open_skie_with(cx, &fake, false);
    go(&h, &mut vcx, Route::Page(Page::Containers));
    wait_for_element(cx, &mut vcx, "troubleshoot");
    click(&mut vcx, "troubleshoot");
    assert_eq!(route(&h, &mut vcx), Route::Troubleshooting);

    let report = |vcx: &VisualTestContext| {
        h.skie.read_with(vcx, |s, _| {
            let found = s.trouble.found.as_ref().filter(|_| !s.trouble.checking);
            found.map(|f| f.report.clone()).unwrap_or_default()
        })
    };
    wait_for_element(cx, &mut vcx, "trouble-problem");
    // The socket comes from the settings, so that is where to look.
    assert!(vcx.debug_bounds("trouble-settings").is_some());
    assert!(report(&vcx).contains("Podman is not responding"));

    let healthy = FakePodman::healthy();
    let socket = healthy.socket.display().to_string();
    cx.update(|cx| crate::settings::update(cx, |s| s.socket_path = socket));
    click(&mut vcx, "trouble-reconnect");
    wait_until(cx, "the report to say that Podman runs", |_| {
        report(&vcx).contains("Connection: Podman is running")
    });
    wait_for_element(cx, &mut vcx, "trouble-fine");

    click(&mut vcx, "trouble-copy");
    let copied = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(copied, Some(report(&vcx)));
    assert!(vcx.debug_bounds("dismiss-notice").is_some());
}

/// Only after a second click: a restart stops every container in the machine.
#[gpui::test]
async fn troubleshooting_restarts_a_machine_that_does_not_answer(cx: &mut TestAppContext) {
    use crate::test_support::fake_cli;
    if !skie_podman::machine::machines_supported() {
        return;
    }
    let _machines = fake_cli::exclusive();
    fake_cli::set_machines(&MACHINES.replace("skie-t-", "skie-r-"));
    let fake = FakePodman::empty();
    let (h, mut vcx) = open_skie_with(cx, &fake, false);
    crate::test_support::assert_fake_podman();
    // Look for the engine in the machine instead of at the fake's socket.
    cx.update(|cx| crate::settings::update(cx, |s| s.socket_path.clear()));
    go(&h, &mut vcx, Route::Troubleshooting);
    wait_for_element(cx, &mut vcx, "trouble-restart");

    click(&mut vcx, "trouble-restart");
    wait_for_element(cx, &mut vcx, "trouble-restart-confirm");
    click(&mut vcx, "trouble-restart-cancel");
    click(&mut vcx, "trouble-restart");
    assert!(!fake_cli::saw("machine st", "skie-r-a"), "it only asks");
    click(&mut vcx, "trouble-restart-confirm");
    fake_cli::wait_for_call(cx, "machine start", "skie-r-a");
    assert!(fake_cli::saw("machine stop", "skie-r-a"));

    fake_cli::set_machines("[]");
}

#[gpui::test]
async fn setup_can_be_run_again_from_settings(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    // Settings that finished setup open on the startup page.
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Dashboard));
    go(&h, &mut vcx, Route::Page(Page::Settings));
    // The button sits near the bottom of the page: make the window tall enough to show it.
    vcx.simulate_resize(gpui::size(gpui::px(1180.), gpui::px(2400.)));
    vcx.run_until_parked();
    click(&mut vcx, "settings-run-setup");
    assert_eq!(route(&h, &mut vcx), Route::Setup);
}

#[gpui::test]
async fn appearance_choice_updates_the_settings(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Settings));

    click(&mut vcx, "appearance-Light");
    let appearance = cx.read(|cx| crate::settings::get(cx).appearance);
    assert_eq!(appearance, crate::settings::Appearance::Light);
    click(&mut vcx, "appearance-Dark");
    let appearance = cx.read(|cx| crate::settings::get(cx).appearance);
    assert_eq!(appearance, crate::settings::Appearance::Dark);
}

#[gpui::test]
async fn background_switches_update_the_settings(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Settings));

    // Defaults: stay running and notify; no login item.
    let read = |cx: &TestAppContext| cx.read(|cx| crate::settings::get(cx).clone());
    let s = read(cx);
    assert!(s.run_in_background && s.notifications);
    assert!(!s.start_at_login && !s.start_hidden);

    click(&mut vcx, "bg-run");
    click(&mut vcx, "bg-notify");
    click(&mut vcx, "bg-login");
    click(&mut vcx, "bg-hidden");
    let s = read(cx);
    assert!(!s.run_in_background && !s.notifications);
    assert!(s.start_at_login && s.start_hidden);

    // And back again.
    click(&mut vcx, "bg-run");
    assert!(read(cx).run_in_background);
}

#[gpui::test]
async fn failed_tasks_show_on_the_tasks_page_and_can_be_cleared(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        &format!("/libpod/containers/{WEB}/stop"),
        500,
        r#"{"message":"container is wedged"}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    h.engine.update(&mut vcx, |e, cx| {
        e.run_task("Stop web", vec![format!("container:{WEB}")], cx, |c| {
            c.stop_container(WEB)
        });
    });
    wait_until(cx, "the task to fail", |cx| {
        cx.read_entity(&h.engine, |e, _| e.tasks.failed() > 0)
    });

    go(&h, &mut vcx, Route::Page(Page::Tasks));
    click(&mut vcx, "tasks-clear");
    vcx.run_until_parked();
    h.engine.read_with(&vcx, |e, _| {
        assert!(e.tasks.is_empty(), "finished tasks are cleared");
    });
}

#[gpui::test]
async fn creating_a_pod_posts_the_spec(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/pods/create",
        201,
        r#"{"Id":"newpod0123456789"}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::PodCreate);

    h.skie.update_in(&mut vcx, |s, window, cx| {
        let form = s.res.pod_form.as_ref().expect("the pod form opens");
        form.name
            .update(cx, |i, cx| i.set_value("my-pod", window, cx));
        form.ports
            .update(cx, |i, cx| i.set_value("9090:80", window, cx));
        s.submit_pod_create(window, cx);
    });
    wait_until(cx, "the pod create request", |_| {
        fake.saw("POST /libpod/pods/create")
    });
    let body = fake.body_of("POST /libpod/pods/create").unwrap();
    assert!(
        body.contains("my-pod") && body.contains("9090"),
        "body: {body}"
    );
}

#[gpui::test]
async fn an_unnamed_pod_is_rejected(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::PodCreate);
    h.skie
        .update_in(&mut vcx, |s, window, cx| s.submit_pod_create(window, cx));
    vcx.run_until_parked();
    assert!(!fake.saw("POST /libpod/pods/create"));
}

#[gpui::test]
async fn creating_a_volume_opens_its_details(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/volumes/create",
        201,
        r#"{"Name":"data1","Driver":"local"}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::VolumeCreate);

    h.skie.update_in(&mut vcx, |s, window, cx| {
        let form = s.res.volume_form.as_ref().expect("the volume form opens");
        form.name
            .update(cx, |i, cx| i.set_value("data1", window, cx));
        s.submit_volume_create(window, cx);
    });
    wait_until(cx, "navigation to the new volume", |cx| {
        cx.read_entity(&h.skie, |s, _| s.route == Route::Volume("data1".into()))
    });
    assert!(
        fake.body_of("POST /libpod/volumes/create")
            .unwrap()
            .contains("data1")
    );
}

#[gpui::test]
async fn creating_a_network_posts_subnet_and_flags(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/networks/create",
        200,
        r#"{"name":"backend","driver":"bridge"}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::NetworkCreate);

    h.skie.update_in(&mut vcx, |s, window, cx| {
        let form = s.res.network_form.as_ref().expect("the network form opens");
        form.name
            .update(cx, |i, cx| i.set_value("backend", window, cx));
        form.subnet
            .update(cx, |i, cx| i.set_value("10.89.0.0/24", window, cx));
        s.submit_network_create(window, cx);
    });
    wait_until(cx, "the network create request", |_| {
        fake.saw("POST /libpod/networks/create")
    });
    let body = fake.body_of("POST /libpod/networks/create").unwrap();
    assert!(
        body.contains("backend") && body.contains("10.89.0.0/24"),
        "body: {body}"
    );
}

const COMPOSE_CONTAINERS: &str = r#"[
  {"Id":"aaaaaaaaaaaa0000","Names":["shop-web-1"],"Image":"nginx","State":"running",
   "Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"web"}},
  {"Id":"bbbbbbbbbbbb1111","Names":["shop-db-1"],"Image":"postgres","State":"exited",
   "Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":"db"}},
  {"Id":"dddddddddddd3333","Names":["loner"],"Image":"alpine","State":"running"}
]"#;

#[gpui::test]
async fn compose_page_groups_containers_by_project_label(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("GET", "/libpod/containers/json", 200, COMPOSE_CONTAINERS);
    fake.route("POST", &format!("/libpod/containers/{WEB}/stop"), 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Compose));

    // One project ("shop") with both labelled containers; the unlabelled one is not a project.
    assert!(vcx.debug_bounds(leak("cp-stop-shop")).is_some());
    assert!(vcx.debug_bounds(leak(format!("cp-row-{WEB}"))).is_some());
    assert!(vcx.debug_bounds(leak(format!("cp-row-{DB}"))).is_some());
    assert!(vcx.debug_bounds(leak("cp-row-dddddddddddd3333")).is_none());

    click(&mut vcx, "cp-stop-shop");
    wait_until(cx, "the running container to be stopped", |_| {
        fake.saw(&format!("POST /libpod/containers/{WEB}/stop"))
    });
    assert!(
        !fake.saw(&format!("POST /libpod/containers/{DB}/stop")),
        "the already-stopped container is left alone"
    );
}

#[gpui::test]
async fn extensions_page_lists_an_extension_and_runs_its_command(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Extensions));

    wait_until(cx, "the extension to load", |cx| {
        cx.read_entity(&h.skie, |s, cx| {
            s.extensions
                .read(cx)
                .list
                .iter()
                .any(|x| x.id == "skie.hello")
        })
    });
    vcx.run_until_parked();

    click(&mut vcx, "run-skie.hello-hello.say");
    wait_until(cx, "the command's message", |cx| {
        cx.read_entity(&h.skie, |s, cx| {
            s.extensions
                .read(cx)
                .notices
                .iter()
                .any(|n| n.text.contains("Hello from the extension!"))
        })
    });
}

#[gpui::test]
async fn an_account_an_extension_wants_is_signed_in_and_out(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Extensions));
    let accounts = |cx: &gpui::App| {
        let extensions = h.skie.read(cx).extensions.read(cx);
        extensions
            .list
            .iter()
            .flat_map(|x| x.sign_ins.clone())
            .next()
    };
    let said = |cx: &gpui::App, text: &str| {
        let extensions = h.skie.read(cx).extensions.read(cx);
        extensions.notices.iter().any(|n| n.text.contains(text))
    };

    wait_until(cx, "the extension to load", |cx| {
        cx.read(|cx| accounts(cx).is_some())
    });
    vcx.run_until_parked();
    click(&mut vcx, "run-skie.hello-hello.whoami");
    wait_until(cx, "the wish to sign in", |cx| {
        cx.read(|cx| accounts(cx).is_some_and(|a| !a.wanted.is_empty()))
    });

    wait_for_element(cx, &mut vcx, "ext-signin-hello.accounts-0");
    click(&mut vcx, "ext-signin-hello.accounts-0");
    wait_until(cx, "the account", |cx| {
        cx.read(|cx| {
            said(cx, "Signed in to Hello Accounts")
                && accounts(cx).is_some_and(|a| {
                    a.wanted.is_empty() && a.accounts.iter().any(|account| account.label == "Ada")
                })
        })
    });

    wait_for_element(cx, &mut vcx, "ext-signout-hello.accounts-hello-1");
    click(&mut vcx, "ext-signout-hello.accounts-hello-1");
    wait_until(cx, "the account to go", |cx| {
        cx.read(|cx| {
            said(cx, "Signed Ada out of Hello Accounts")
                && accounts(cx).is_some_and(|a| a.accounts.is_empty())
        })
    });
}

#[gpui::test]
async fn clicking_an_extension_tray_item_runs_its_command(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    let extensions = h.skie.read_with(&vcx, |s, _| s.extensions.clone());

    // The hello extension registers a tray item when it activates.
    wait_until(cx, "the tray item to be registered", |cx| {
        cx.read_entity(&extensions, |e, _| {
            e.tray_items
                .contains_key(&("skie.hello".to_owned(), "say".to_owned()))
        })
    });
    let item = extensions.read_with(&vcx, |e, _| {
        e.tray_items[&("skie.hello".to_owned(), "say".to_owned())].clone()
    });
    assert_eq!(item.label, "Say hello");
    assert_eq!(item.command, "hello.say");
    assert!(item.enabled);

    // Clicking it (what the tray menu does) runs the command.
    extensions.update(&mut vcx, |e, cx| e.run_tray_item("skie.hello", "say", cx));
    wait_until(cx, "the command's message", |cx| {
        cx.read_entity(&extensions, |e, _| {
            e.notices
                .iter()
                .any(|n| n.text.contains("Hello from the extension!"))
        })
    });

    // An unknown item does nothing.
    let before = extensions.read_with(&vcx, |e, _| e.notices.len());
    extensions.update(&mut vcx, |e, cx| e.run_tray_item("skie.hello", "nope", cx));
    vcx.run_until_parked();
    assert_eq!(extensions.read_with(&vcx, |e, _| e.notices.len()), before);
}

#[gpui::test]
async fn the_palette_lists_and_runs_extension_commands(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    wait_until(cx, "the extension to load", |cx| {
        cx.read_entity(&h.skie, |s, cx| {
            s.extensions
                .read(cx)
                .list
                .iter()
                .any(|x| x.id == "skie.hello")
        })
    });

    vcx.simulate_keystrokes(&format!("{CMD}-k"));
    vcx.simulate_input("say hello");
    vcx.simulate_keystrokes("enter");
    wait_until(cx, "the command's message", |cx| {
        cx.read_entity(&h.skie, |s, cx| {
            s.extensions
                .read(cx)
                .notices
                .iter()
                .any(|n| n.text.contains("Hello from the extension!"))
        })
    });
    assert!(h.skie.read_with(&vcx, |s, _| s.palette.is_none()));
}

#[gpui::test]
async fn every_page_renders_in_the_light_theme_too(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Settings));
    click(&mut vcx, "appearance-Light");
    for page in Page::ALL {
        go(&h, &mut vcx, Route::Page(page));
        vcx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        assert!(
            vcx.debug_bounds(leak(format!("nav-{}", page.label())))
                .is_some(),
            "{page:?} failed to render in the light theme"
        );
    }
}

#[gpui::test]
async fn kubernetes_page_loads_the_kubeconfig_without_contacting_a_cluster(
    cx: &mut TestAppContext,
) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Kubernetes));
    assert!(vcx.debug_bounds(leak("kube-reload")).is_some());
    click(&mut vcx, "kube-reload");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds(leak("kube-reload")).is_some());
}

fn open_skie_offline(cx: &mut TestAppContext, fake: &FakePodman) -> (Harness, VisualTestContext) {
    open_skie_with(cx, fake, false)
}

// ---- Quadlets -------------------------------------------------------------------------------

const DEMO: &str = "[Container]\nImage=docker.io/library/alpine\n";

fn quadlet_app(
    cx: &mut TestAppContext,
    shell: std::sync::Arc<crate::test_support::fake_quadlets::FakeShell>,
) -> (Harness, VisualTestContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.update(|_, cx| cx.set_global(crate::quadlets::ShellOverride(shell)));
    go(&h, &mut vcx, Route::Page(Page::Quadlets));
    (h, vcx)
}

fn wait_for_element(cx: &mut TestAppContext, vcx: &mut VisualTestContext, selector: &'static str) {
    wait_until(cx, selector, |_| {
        vcx.run_until_parked();
        vcx.debug_bounds(selector).is_some()
    });
}

#[gpui::test]
async fn quadlets_page_lists_installed_quadlets_and_starts_one(cx: &mut TestAppContext) {
    use crate::test_support::fake_quadlets::FakeShell;
    let shell = std::sync::Arc::new(FakeShell::with(&[
        ("web.container", DEMO, false),
        ("data.volume", "[Volume]\n", false),
    ]));
    let (_h, mut vcx) = quadlet_app(cx, std::sync::Arc::clone(&shell));
    wait_for_element(cx, &mut vcx, "qd-open-web.container");
    assert!(vcx.debug_bounds("qd-open-data.volume").is_some());

    click(&mut vcx, "qd-start-web.container");
    wait_until(cx, "the unit to start", |_| {
        vcx.run_until_parked();
        shell.saw("systemctl --user start 'web.service'")
    });
    // The list refreshes and the row now offers Stop.
    wait_for_element(cx, &mut vcx, "qd-stop-web.container");
}

#[gpui::test]
async fn creating_a_quadlet_writes_the_file_and_opens_it(cx: &mut TestAppContext) {
    use crate::test_support::fake_quadlets::FakeShell;
    let shell = std::sync::Arc::new(FakeShell::default());
    let (h, mut vcx) = quadlet_app(cx, std::sync::Arc::clone(&shell));
    wait_for_element(cx, &mut vcx, "quadlet-create");

    click(&mut vcx, "quadlet-create");
    let view = h.skie.read_with(&vcx, |s, _| s.quadlets.clone());
    let editor = view.read_with(&vcx, |v, _| v.editor.clone());
    assert!(typed_at_the_bottom(&mut vcx, "quadlet-editor", &editor).contains('#'));
    // No name yet: saving is refused.
    click(&mut vcx, "quadlet-save-new");
    vcx.run_until_parked();
    assert!(shell.files.lock().unwrap().is_empty());

    vcx.update(|window, cx| {
        let name = view.read(cx).name.clone();
        name.update(cx, |s, cx| s.set_value("web", window, cx));
    });
    // Choosing another type and back keeps the typed name in the template.
    click(&mut vcx, "qd-kind-volume");
    click(&mut vcx, "qd-kind-container");
    click(&mut vcx, "quadlet-save-new");
    wait_until(cx, "the quadlet to be written", |_| {
        vcx.run_until_parked();
        shell.content("web.container").is_some()
    });
    let text = shell.content("web.container").unwrap();
    assert!(
        text.contains("[Container]") && text.contains("ContainerName=web"),
        "{text}"
    );
    // And the editor now shows its tabs.
    wait_for_element(cx, &mut vcx, "qd-tab-logs");
}

#[gpui::test]
async fn editing_and_saving_a_quadlet_rewrites_it(cx: &mut TestAppContext) {
    use crate::test_support::fake_quadlets::FakeShell;
    let shell = std::sync::Arc::new(FakeShell::with(&[("web.container", DEMO, false)]));
    let (h, mut vcx) = quadlet_app(cx, std::sync::Arc::clone(&shell));
    wait_for_element(cx, &mut vcx, "qd-open-web.container");
    click(&mut vcx, "qd-open-web.container");
    let view = h.skie.read_with(&vcx, |s, _| s.quadlets.clone());
    wait_until(cx, "the file to load", |cx| {
        vcx.run_until_parked();
        view.read_with(cx, |v, cx| v.editor.read(cx).value().contains("alpine"))
    });

    vcx.update(|window, cx| {
        let ed = view.read(cx).editor.clone();
        ed.update(cx, |s, cx| {
            s.set_value("[Container]\nImage=docker.io/library/nginx\n", window, cx);
        });
    });
    vcx.run_until_parked();
    click(&mut vcx, "quadlet-save");
    wait_until(cx, "the edit to be saved", |_| {
        vcx.run_until_parked();
        shell
            .content("web.container")
            .is_some_and(|c| c.contains("nginx"))
    });
    assert!(shell.saw("daemon-reload"));

    // An invalid edit is refused before anything is written.
    vcx.update(|window, cx| {
        let ed = view.read(cx).editor.clone();
        ed.update(cx, |s, cx| s.set_value("[Container]\n", window, cx));
    });
    vcx.run_until_parked();
    click(&mut vcx, "quadlet-save");
    vcx.run_until_parked();
    assert!(shell.content("web.container").unwrap().contains("nginx"));

    // The logs tab reads the journal.
    click(&mut vcx, "qd-tab-logs");
    wait_until(cx, "the journal", |_| {
        vcx.run_until_parked();
        shell.saw("journalctl --user -u 'web.service'")
    });
}

#[gpui::test]
async fn deleting_a_quadlet_needs_a_second_click(cx: &mut TestAppContext) {
    use crate::test_support::fake_quadlets::FakeShell;
    let shell = std::sync::Arc::new(FakeShell::with(&[("web.container", DEMO, true)]));
    let (_h, mut vcx) = quadlet_app(cx, std::sync::Arc::clone(&shell));
    wait_for_element(cx, &mut vcx, "qd-delete-web.container");

    click(&mut vcx, "qd-delete-web.container");
    vcx.run_until_parked();
    assert!(
        shell.content("web.container").is_some(),
        "first click only arms"
    );
    click(&mut vcx, "qd-delete-web.container");
    wait_until(cx, "the quadlet to go", |_| {
        vcx.run_until_parked();
        shell.content("web.container").is_none()
    });
    assert!(shell.saw("systemctl --user stop 'web.service'"));
}

// ---- Kubernetes manager ---------------------------------------------------------------------

fn kube_app(
    cx: &mut TestAppContext,
    kubectl: std::sync::Arc<crate::test_support::fake_kube::FakeKubectl>,
) -> (Harness, VisualTestContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.update(|_, cx| cx.set_global(crate::kube::KubectlOverride(kubectl)));
    go(&h, &mut vcx, Route::Page(Page::Kubernetes));
    click(&mut vcx, "ctx-test-ctx");
    (h, vcx)
}

fn kube_tab(
    cx: &mut TestAppContext,
    vcx: &mut VisualTestContext,
    label: &str,
    wait_for: &'static str,
) {
    click(vcx, &format!("kube-tab-{label}"));
    wait_for_element(cx, vcx, wait_for);
}

#[gpui::test]
async fn a_tag_is_chosen_from_the_list_of_a_registry(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let tags = r#"[{"Name":"docker.io/library/nginx","Tag":"1.27-alpine"},
        {"Name":"docker.io/library/nginx","Tag":"latest"},
        {"Name":"docker.io/library/nginx","Tag":"1.27"}]"#;
    fake.route("GET", "/libpod/images/search", 200, tags);
    fake.route(
        "POST",
        "/images/create",
        200,
        "{\"status\":\"Download complete\"}\n",
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Images));
    let set = |vcx: &mut VisualTestContext,
               input: gpui::Entity<gpui_component::input::InputState>,
               text: &'static str| {
        h.skie.update_in(vcx, |_, window, cx| {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        });
        vcx.run_until_parked();
    };
    click(&mut vcx, "pull-tags");
    assert!(
        vcx.debug_bounds("tags-close").is_none(),
        "no image was named"
    );

    let pull = h.skie.read_with(&vcx, |s, _| s.pull.clone());
    set(&mut vcx, pull, "nginx:1.0");
    click(&mut vcx, "pull-tags");
    wait_for_element(cx, &mut vcx, "tag-latest");
    assert!(fake.saw("GET /libpod/images/search?term=docker.io/library/nginx&listTags=true"));
    let filter = h
        .skie
        .read_with(&vcx, |s, cx| s.tags.read(cx).filter.clone());
    set(&mut vcx, filter, "ALPINE");
    click(&mut vcx, "tag-1.27-alpine");
    wait_until(cx, "the pull", |_| {
        vcx.run_until_parked();
        fake.saw("POST /images/create?fromImage=docker.io/library/nginx:1.27-alpine")
    });
}

#[gpui::test]
async fn kubernetes_contexts_can_be_changed_copied_and_deleted(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    let view = h.skie.read_with(&vcx, |s, _| s.kube.clone());
    let fill = |vcx: &mut VisualTestContext, name: &'static str, namespace: &'static str| {
        view.update_in(vcx, |v, window, cx| {
            let form = v.context_form();
            let (name_input, ns_input) = (form.name.clone(), form.namespace.clone());
            name_input.update(cx, |s, cx| s.set_value(name, window, cx));
            ns_input.update(cx, |s, cx| s.set_value(namespace, window, cx));
        });
        vcx.run_until_parked();
    };
    let saw = |words: &[&str]| kubectl.saw(words);

    click(&mut vcx, "ctx-edit-test-ctx");
    let name = view.read_with(&vcx, |v, cx| v.context_form().name.read(cx).value());
    assert_eq!(name.as_ref(), "test-ctx", "starts with what it is");

    // What cannot be saved leaves the form open and the kubeconfig alone.
    fill(&mut vcx, "work", "Not Valid");
    click(&mut vcx, "ctx-save");
    vcx.run_until_parked();
    assert!(!saw(&["config"]));
    fill(&mut vcx, "work", "team-a");
    click(&mut vcx, "ctx-save");
    wait_until(cx, "the change", |_| {
        saw(&["config", "set-context", "work", "--namespace=team-a"])
    });
    assert!(saw(&["config", "rename-context", "test-ctx", "work"]));
    let closed = |cx: &mut TestAppContext, vcx: &mut VisualTestContext| {
        wait_until(cx, "the form to close", |cx| {
            vcx.run_until_parked();
            !cx.read_entity(&view, |v, _| v.editing_context())
        });
    };
    closed(cx, &mut vcx);

    click(&mut vcx, "ctx-edit-test-ctx");
    fill(&mut vcx, "second", "");
    click(&mut vcx, "ctx-copy");
    wait_until(cx, "the copy", |_| {
        saw(&[
            "config",
            "set-context",
            "second",
            "--cluster=nowhere",
            "--user=nobody",
        ])
    });
    closed(cx, &mut vcx);

    click(&mut vcx, "ctx-edit-test-ctx");
    click(&mut vcx, "ctx-delete");
    vcx.run_until_parked();
    assert!(!saw(&["config", "delete-context"]), "asks first");
    click(&mut vcx, "ctx-delete");
    wait_until(cx, "the deletion", |_| {
        saw(&["config", "delete-context", "test-ctx"])
    });
}

// The stand-in kubectl is a shell script.
#[cfg(unix)]
#[gpui::test]
async fn a_pod_has_a_terminal(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::test_support::fake_kube::FakeKubectl;
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("kubectl");
    let script = "#!/bin/sh\necho \"$@\" | cut -c1-85\nread line\necho \"got $line\"\nexit 5\n";
    std::fs::write(&bin, script).unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (h, mut vcx) = kube_app(cx, std::sync::Arc::new(FakeKubectl::default()));
    vcx.update(|_, cx| cx.set_global(crate::kube::KubectlBinary(bin)));
    wait_for_element(cx, &mut vcx, "kube-open-pod-api-0");
    click(&mut vcx, "kube-open-pod-api-0");
    wait_for_element(cx, &mut vcx, "kube-view-terminal");
    click(&mut vcx, "kube-view-terminal");
    let view = h.skie.read_with(&vcx, |s, _| s.kube.clone());
    let term = view
        .read_with(&vcx, |v, _| v.pod_shell())
        .expect("a pod gets a terminal");
    let shows = |cx: &mut TestAppContext, text: &str| {
        cx.read_entity(&term, |t, _| t.screen_text().contains(text))
    };
    wait_until(cx, "kubectl to start", |cx| {
        shows(
            cx,
            "--context=test-ctx --namespace=web exec -i -t api-0 --container=c -- sh",
        )
    });
    vcx.simulate_keystrokes("h i enter");
    wait_until(cx, "the answer", |cx| shows(cx, "got hi"));
    wait_until(cx, "the end", |cx| shows(cx, "exit code 5"));

    // It is still there after a look at something else, and gone after leaving the pod.
    click(&mut vcx, "kube-view-logs");
    click(&mut vcx, "kube-view-terminal");
    assert_eq!(
        view.read_with(&vcx, |v, _| v.pod_shell()),
        Some(term.clone())
    );

    // Another container has a shell of its own, and the first one is kept.
    click(&mut vcx, "kube-container-log");
    let other = view
        .read_with(&vcx, |v, _| v.pod_shell())
        .expect("a terminal for the other container");
    wait_until(cx, "the other container", |cx| {
        cx.read_entity(&other, |t, _| t.screen_text().contains("--container=log"))
    });
    click(&mut vcx, "kube-container-c");
    assert_eq!(view.read_with(&vcx, |v, _| v.pod_shell()), Some(term));
    click(&mut vcx, "kube-inspect-back");
    assert!(view.read_with(&vcx, |v, _| v.pod_shell()).is_none());
}

#[gpui::test]
async fn kubernetes_inspector_shows_yaml_describe_and_logs(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (_h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    wait_for_element(cx, &mut vcx, "kube-open-pod-api-0");

    click(&mut vcx, "kube-open-pod-api-0");
    wait_until(cx, "the YAML", |_| {
        vcx.run_until_parked();
        kubectl.saw(&[
            "--context=test-ctx",
            "--namespace=web",
            "get",
            "pod",
            "api-0",
            "yaml",
        ])
    });
    wait_for_element(cx, &mut vcx, "kube-inspect-back");

    click(&mut vcx, "kube-view-describe");
    wait_until(cx, "describe", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["describe", "pod", "api-0"])
    });
    click(&mut vcx, "kube-view-logs");
    wait_until(cx, "logs", |_| {
        vcx.run_until_parked();
        kubectl.saw(&[
            "--namespace=web",
            "logs",
            "api-0",
            "--tail=500",
            "--all-containers",
        ])
    });
    // One container's, and what it logged before it was restarted.
    click(&mut vcx, "kube-logs-of-log");
    wait_until(cx, "one container's logs", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["logs", "api-0", "--container=log"])
    });
    assert!(!kubectl.saw(&["logs", "--previous"]));
    click(&mut vcx, "kube-logs-previous");
    wait_until(cx, "the older logs", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["logs", "--container=log", "--previous=true"])
    });
    // Back returns to the list.
    click(&mut vcx, "kube-inspect-back");
    wait_for_element(cx, &mut vcx, "kube-open-pod-api-0");
}

#[gpui::test]
async fn a_kubernetes_object_is_edited_as_yaml(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    wait_for_element(cx, &mut vcx, "kube-open-pod-api-0");
    click(&mut vcx, "kube-open-pod-api-0");
    wait_for_element(cx, &mut vcx, "kube-inspect-edit");
    click(&mut vcx, "kube-inspect-edit");
    let view = h.skie.read_with(&vcx, |s, _| s.kube.clone());
    let editor = view.read_with(&vcx, |v, _| v.object_yaml.clone());
    let text = editor.read_with(&vcx, |s, _| s.value());
    assert!(text.contains("kind: Pod") && !text.contains("status"));

    // Another name is another object: it is refused, and what was typed stays.
    assert_eq!(
        typed_at_the_bottom(&mut vcx, "kube-edit-yaml", &editor),
        text.to_string() + "#"
    );
    let type_yaml = |vcx: &mut VisualTestContext, yaml: &'static str| {
        view.update_in(vcx, |v, window, cx| {
            let input = v.object_yaml.clone();
            input.update(cx, |s, cx| s.set_value(yaml, window, cx));
        });
    };
    type_yaml(&mut vcx, "kind: Pod\nmetadata:\n  name: other\n");
    click(&mut vcx, "kube-edit-save");
    wait_until(cx, "the refusal", |cx| {
        vcx.run_until_parked();
        cx.read_entity(&view, |v, _| v.notice_text().contains("cannot be changed"))
    });
    assert!(!kubectl.saw(&["replace"]));
    assert!(vcx.debug_bounds("kube-edit-cancel").is_some());

    let edited = "kind: Pod\nmetadata:\n  name: api-0\n  labels: {a: b}\n";
    type_yaml(&mut vcx, edited);
    click(&mut vcx, "kube-edit-save");
    wait_for_element(cx, &mut vcx, "kube-inspect-edit");
    assert!(kubectl.saw(&[
        "--context=test-ctx",
        "--namespace=web",
        "replace",
        "-f",
        "-"
    ]));
    assert_eq!(kubectl.stdin_of("replace").as_deref(), Some(edited));
}

#[gpui::test]
async fn kubernetes_delete_needs_a_second_click_and_pins_the_namespace(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (_h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    wait_for_element(cx, &mut vcx, "kube-delete-pod-api-0");

    click(&mut vcx, "kube-delete-pod-api-0");
    vcx.run_until_parked();
    assert!(!kubectl.saw(&["delete"]), "first click only arms");
    click(&mut vcx, "kube-delete-pod-api-0");
    wait_until(cx, "the delete", |_| {
        vcx.run_until_parked();
        kubectl.saw(&[
            "--context=test-ctx",
            "--namespace=web",
            "delete",
            "pod",
            "api-0",
        ])
    });
}

#[gpui::test]
async fn kubernetes_deployments_scale_and_restart(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (_h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    kube_tab(cx, &mut vcx, "Deployments", "kube-scale-up-api");

    click(&mut vcx, "kube-scale-up-api");
    wait_until(cx, "scale up", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["scale", "deployment/api", "--replicas=3"])
    });
    wait_for_element(cx, &mut vcx, "kube-scale-down-api");
    click(&mut vcx, "kube-scale-down-api");
    wait_until(cx, "scale down", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["scale", "deployment/api", "--replicas=1"])
    });
    wait_for_element(cx, &mut vcx, "kube-restart-api");
    click(&mut vcx, "kube-restart-api");
    wait_until(cx, "restart", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["rollout", "restart", "deployment/api"])
    });
}

#[gpui::test]
async fn kubernetes_lists_jobs_and_shows_their_logs(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (_h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    wait_for_element(cx, &mut vcx, "kube-ns-web");
    click(&mut vcx, "kube-ns-web");
    kube_tab(cx, &mut vcx, "Jobs", "kube-open-job.batch-migrate");
    assert!(kubectl.saw(&["--namespace=web", "get", "job.batch"]));
    click(&mut vcx, "kube-logs-migrate");
    wait_until(cx, "the job's logs", |_| {
        kubectl.saw(&["--namespace=web", "logs", "job.batch/migrate"])
    });
    click(&mut vcx, "kube-inspect-back");
    wait_for_element(cx, &mut vcx, "kube-delete-job.batch-migrate");
    click(&mut vcx, "kube-delete-job.batch-migrate");
    click(&mut vcx, "kube-delete-job.batch-migrate");
    wait_until(cx, "the job to be deleted", |_| {
        kubectl.saw(&["--namespace=web", "delete", "job.batch", "migrate"])
    });
}

#[gpui::test]
async fn kubernetes_secret_values_show_only_when_asked(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    kube_tab(cx, &mut vcx, "Secrets", "kube-open-secret-db");
    let view = h.skie.read_with(&vcx, |s, _| s.kube.clone());
    click(&mut vcx, "kube-open-secret-db");
    let text = |vcx: &VisualTestContext| view.read_with(vcx, |v, _| v.inspected());
    wait_until(cx, "the secret", |_| text(&vcx).is_some());
    let shown = text(&vcx).unwrap();
    assert!(shown.contains("password: (hidden)"), "{shown}");
    wait_for_element(cx, &mut vcx, "kube-view-show-values");
    click(&mut vcx, "kube-view-show-values");
    wait_until(cx, "the values", |_| {
        text(&vcx).is_some_and(|t| t.contains("aHVudGVyMg=="))
    });
}

#[gpui::test]
async fn kubernetes_namespaces_can_be_created_and_deleted(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    kube_tab(cx, &mut vcx, "Namespaces", "kube-ns-create");

    let view = h.skie.read_with(&vcx, |s, _| s.kube.clone());
    vcx.update(|window, cx| {
        let input = view.read(cx).new_ns.clone();
        input.update(cx, |s, cx| s.set_value("staging", window, cx));
    });
    click(&mut vcx, "kube-ns-create");
    wait_until(cx, "create", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["create", "namespace", "staging"])
    });

    // "default" is protected; "web" can go, after a confirming click.
    assert!(vcx.debug_bounds("kube-delete-namespace-default").is_none());
    wait_for_element(cx, &mut vcx, "kube-delete-namespace-web");
    click(&mut vcx, "kube-delete-namespace-web");
    vcx.run_until_parked();
    assert!(!kubectl.saw(&["delete", "namespace"]));
    click(&mut vcx, "kube-delete-namespace-web");
    wait_until(cx, "delete namespace", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["--context=test-ctx", "delete", "namespace", "web"])
    });
}

#[gpui::test]
async fn kubernetes_apply_yaml_validates_then_confirms(cx: &mut TestAppContext) {
    use crate::test_support::fake_kube::FakeKubectl;
    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (h, mut vcx) = kube_app(cx, std::sync::Arc::clone(&kubectl));
    kube_tab(cx, &mut vcx, "Apply YAML", "kube-apply-ns-web");

    let view = h.skie.read_with(&vcx, |s, _| s.kube.clone());
    vcx.update(|window, cx| {
        let input = view.read(cx).manifest.clone();
        input.update(cx, |s, cx| s.set_value("kind: ConfigMap\n", window, cx));
    });
    vcx.run_until_parked();
    click(&mut vcx, "kube-apply-ns-web");

    click(&mut vcx, "kube-apply-dry");
    wait_until(cx, "the dry run", |_| {
        vcx.run_until_parked();
        kubectl.saw(&["--namespace=web", "apply", "--dry-run=server"])
    });
    assert_eq!(
        kubectl.stdin_of("apply").as_deref(),
        Some("kind: ConfigMap\n")
    );

    // A real apply is armed by the first click.
    click(&mut vcx, "kube-apply-go");
    vcx.run_until_parked();
    let applies = |k: &FakeKubectl| {
        k.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(a, _)| {
                a.iter().any(|x| x == "apply") && !a.iter().any(|x| x.starts_with("--dry-run"))
            })
            .count()
    };
    assert_eq!(applies(&kubectl), 0);
    click(&mut vcx, "kube-apply-go");
    wait_until(cx, "the apply", |_| {
        vcx.run_until_parked();
        applies(&kubectl) == 1
    });
}

// ---- Local Kubernetes cluster ---------------------------------------------------------------

fn cluster_app(
    cx: &mut TestAppContext,
    fake: std::sync::Arc<crate::test_support::fake_cluster::FakeCluster>,
) -> (Harness, VisualTestContext) {
    use crate::test_support::fake_cluster::{FakeVm, Shared};
    let podman = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &podman);
    vcx.update(|_, cx| {
        // The page only lists contexts once it finds a kubectl; don't depend on the host having one.
        cx.set_global(crate::kube::KubectlOverride(std::sync::Arc::new(
            crate::test_support::fake_kube::FakeKubectl::default(),
        )));
        cx.set_global(crate::kube::ClusterOverride(
            std::sync::Arc::new(Shared(std::sync::Arc::clone(&fake))),
            std::sync::Arc::new(FakeVm(fake)),
        ));
    });
    go(&h, &mut vcx, Route::Page(Page::Kubernetes));
    (h, vcx)
}

#[gpui::test]
async fn enabling_kubernetes_creates_the_cluster_and_selects_its_context(cx: &mut TestAppContext) {
    use crate::test_support::fake_cluster::FakeCluster;
    let fake = std::sync::Arc::new(FakeCluster::default());
    let (_h, mut vcx) = cluster_app(cx, std::sync::Arc::clone(&fake));
    wait_for_element(cx, &mut vcx, "k8s-enable");

    click(&mut vcx, "k8s-enable");
    wait_until(cx, "the cluster to be created", |_| {
        vcx.run_until_parked();
        fake.saw("run -d --name skie-k3s") && fake.state() == "running"
    });
    // The image was pulled first, and the skie context shows up and is selected.
    assert!(fake.saw("pull docker.io/rancher/k3s"));
    wait_for_element(cx, &mut vcx, "ctx-skie");
    wait_for_element(cx, &mut vcx, "k8s-stop");

    // Stop, then start again: the same container, no second `run`.
    click(&mut vcx, "k8s-stop");
    wait_until(cx, "the cluster to stop", |_| {
        vcx.run_until_parked();
        fake.state() == "exited"
    });
    wait_for_element(cx, &mut vcx, "k8s-start");
    click(&mut vcx, "k8s-start");
    wait_until(cx, "the cluster to start again", |_| {
        vcx.run_until_parked();
        fake.state() == "running"
    });
    let runs = fake
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.starts_with("run "))
        .count();
    assert_eq!(runs, 1);
    wait_for_element(cx, &mut vcx, "k8s-delete");

    // Delete asks first, then removes the container, its volume and the context.
    click(&mut vcx, "k8s-delete");
    vcx.run_until_parked();
    assert_eq!(fake.state(), "running", "the first click only asks");
    wait_for_element(cx, &mut vcx, "k8s-cancel");
    click(&mut vcx, "k8s-delete");
    wait_until(cx, "the cluster to be deleted", |_| {
        vcx.run_until_parked();
        fake.state() == "none" && fake.saw("volume rm -f skie-k3s-data")
    });
    wait_for_element(cx, &mut vcx, "k8s-enable");
    let kubeconfig = std::fs::read_to_string(std::env::var("KUBECONFIG").unwrap()).unwrap();
    assert!(
        !kubeconfig.contains("name: skie"),
        "the context is gone again"
    );
    assert!(
        kubeconfig.contains("test-ctx"),
        "other contexts are untouched"
    );
}

#[gpui::test]
async fn kubernetes_asks_before_restarting_the_machine(cx: &mut TestAppContext) {
    use crate::test_support::fake_cluster::FakeCluster;
    let fake = std::sync::Arc::new(FakeCluster::default());
    *fake.prereq.lock().unwrap() = "missing";
    let (_h, mut vcx) = cluster_app(cx, std::sync::Arc::clone(&fake));
    wait_for_element(cx, &mut vcx, "k8s-enable");

    click(&mut vcx, "k8s-enable");
    wait_for_element(cx, &mut vcx, "k8s-confirm-restart");
    // Nothing was changed or pulled while waiting for the answer.
    assert!(!fake.saw("pull") && !fake.saw("run "));
    assert_eq!(fake.state(), "none");

    // Cancel returns to the plain Enable button.
    click(&mut vcx, "k8s-cancel");
    wait_for_element(cx, &mut vcx, "k8s-enable");
    assert!(!fake.saw("pull"));
}

// The stand-in kubectl is a shell script.
#[cfg(unix)]
#[gpui::test]
async fn kubernetes_services_can_be_forwarded_to_localhost(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::test_support::fake_kube::FakeKubectl;
    // A stand-in kubectl that reports it is forwarding and then stays alive.
    let dir = std::env::temp_dir().join(format!("skie-fwd-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = dir.join("kubectl");
    std::fs::write(
        &bin,
        "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/args\"\necho 'Forwarding from 127.0.0.1:8080 -> 80'\nexec sleep 60\n",
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let kubectl = std::sync::Arc::new(FakeKubectl::default());
    let (h, mut vcx) = kube_app(cx, kubectl);
    vcx.update(|_, cx| cx.set_global(crate::kube::KubectlBinary(bin)));
    kube_tab(cx, &mut vcx, "Services", "kube-forward-web");

    click(&mut vcx, "kube-forward-web");
    wait_for_element(cx, &mut vcx, "kube-fwd-stop-1");
    wait_for_element(cx, &mut vcx, "kube-fwd-open-1");
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    assert!(
        args.contains("--context=test-ctx")
            && args.contains("--namespace=web")
            && args.contains("port-forward")
            && args.contains("--address=127.0.0.1")
            && args.contains("service/web"),
        "{args}"
    );

    let view = h.skie.read_with(&vcx, |s, _| s.kube.clone());
    assert_eq!(
        view.read_with(&vcx, crate::kube::KubeView::forward_count),
        1
    );

    // Stopping removes the forward (and its process).
    click(&mut vcx, "kube-fwd-stop-1");
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(&vcx, crate::kube::KubeView::forward_count),
        0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
async fn images_can_be_loaded_into_the_local_cluster(cx: &mut TestAppContext) {
    use crate::test_support::fake_cluster::{FakeCluster, FakeVm, Shared};
    let fake = std::sync::Arc::new(FakeCluster::default());
    *fake.container.lock().unwrap() = "running";
    let podman = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &podman);
    vcx.update(|_, cx| {
        cx.set_global(crate::kube::ClusterOverride(
            std::sync::Arc::new(Shared(std::sync::Arc::clone(&fake))),
            std::sync::Arc::new(FakeVm(std::sync::Arc::clone(&fake))),
        ));
    });
    // The Kubernetes view reads the cluster state when its page first renders.
    go(&h, &mut vcx, Route::Page(Page::Kubernetes));
    wait_for_element(cx, &mut vcx, "k8s-stop");
    go(
        &h,
        &mut vcx,
        Route::Image("docker.io/library/nginx:alpine".into()),
    );
    wait_for_element(cx, &mut vcx, "ops-load-k8s");

    click(&mut vcx, "ops-load-k8s");
    wait_until(cx, "the image to be imported", |_| {
        vcx.run_until_parked();
        fake.saw("import docker.io/library/nginx:alpine")
    });
}

#[gpui::test]
async fn deleting_from_the_container_page_removes_it_and_returns_to_the_list(
    cx: &mut TestAppContext,
) {
    // Regression: the handler used to call one `cx.listener` from inside another, which made
    // gpui panic with "cannot update Skie while it is already being updated".
    let fake = FakePodman::healthy();
    fake.route("DELETE", &format!("/libpod/containers/{WEB}"), 200, "[]");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-delete");
    click(&mut vcx, "d-delete");
    wait_until(cx, "the delete request", |_| {
        fake.saw(&format!("DELETE /libpod/containers/{WEB}"))
    });
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Containers));
}

#[gpui::test]
async fn deleting_from_the_pod_page_removes_it_and_returns_to_the_list(cx: &mut TestAppContext) {
    // Same regression as for containers: nested listeners panic with a double update of `Skie`.
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        "/libpod/pods/json",
        200,
        r#"[{"Id":"cccccccccccc2222","Name":"stack","Status":"Running","Containers":[]}]"#,
    );
    fake.route("DELETE", "/libpod/pods/cccccccccccc2222", 200, "{}");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Pod("cccccccccccc2222".into()));
    wait_for_element(cx, &mut vcx, "pd-delete");
    click(&mut vcx, "pd-delete");
    wait_until(cx, "the delete request", |_| {
        fake.saw("DELETE /libpod/pods/cccccccccccc2222")
    });
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Pods));
}

// ---- Window chrome ---------------------------------------------------------------------------

// Not on macOS, where the system draws the traffic lights instead.
#[cfg(not(target_os = "macos"))]
#[gpui::test]
async fn title_bar_offers_minimise_maximise_and_close(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (_h, mut vcx) = open_skie(cx, &fake);
    for id in ["window-minimize", "window-maximize", "window-close"] {
        wait_for_element(cx, &mut vcx, id);
    }
    // (`zoom`/`minimize` are not implemented by gpui's test platform; they are checked on the real app.)
    // Closing removes the window.
    assert!(!cx.windows().is_empty());
    click(&mut vcx, "window-close");
    cx.run_until_parked();
    assert!(
        cx.windows().is_empty(),
        "the close button should close the window"
    );
}

// ---- Menu bar --------------------------------------------------------------------------------

/// Every action in the menu bar with its item's name, leaving out the system's Services menu.
fn menu_actions() -> Vec<(String, Box<dyn gpui::Action>)> {
    crate::menu::menus()
        .into_iter()
        .flat_map(|menu| menu.items)
        .filter_map(|item| match item {
            gpui::MenuItem::Action { name, action, .. } => Some((name.to_string(), action)),
            _ => None,
        })
        .collect()
}

/// macOS greys out an item whose action nothing handles, so a missing handler is a dead menu item.
#[gpui::test]
async fn every_menu_item_works_in_an_open_window(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.update(|_, cx| crate::menu::init(cx));
    // The Edit menu acts on the focused input.
    let filter = h.skie.read_with(&vcx, |s, _| s.filter.clone());
    go(&h, &mut vcx, Route::Page(Page::Containers));
    filter.update_in(&mut vcx, |input, window, cx| input.focus(window, cx));
    vcx.run_until_parked();

    let dead: Vec<String> = menu_actions()
        .into_iter()
        // Quit is registered in `main`, which tests do not run.
        .filter(|(name, _)| name != "Quit Skie")
        .filter(|(_, action)| {
            !vcx.update(|window, cx| window.is_action_available(action.as_ref(), cx))
                && !vcx.update(|_, cx| cx.is_action_available(action.as_ref()))
        })
        .map(|(name, _)| name)
        .collect();
    assert!(dead.is_empty(), "menu items nothing handles: {dead:?}");
}

#[gpui::test]
async fn the_go_menu_opens_the_page_it_names(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    let items = menu_actions();
    for page in Page::ALL {
        // Settings is in the Skie menu, under its usual macOS name.
        let name = if page == Page::Settings {
            "Settings…"
        } else {
            page.label()
        };
        let (_, action) = items
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("no menu item for {name}"));
        vcx.update(|window, cx| window.dispatch_action(action.boxed_clone(), cx));
        vcx.run_until_parked();
        assert_eq!(route(&h, &mut vcx), Route::Page(page), "{name}");
    }
}

#[gpui::test]
async fn about_shows_the_version(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (_h, mut vcx) = open_skie(cx, &fake);
    vcx.dispatch_action(crate::menu::About);
    let (message, _) = vcx.pending_prompt().expect("About opens a dialog");
    assert_eq!(message, format!("Skie {}", env!("CARGO_PKG_VERSION")));
    vcx.simulate_prompt_answer("OK");
}

/// The same window contents a user gets by reopening Skie from the tray.
fn shown_skie(cx: &TestAppContext) -> gpui::Entity<crate::app::Skie> {
    let window = cx
        .read(crate::background::main_window)
        .and_then(|w| w.downcast::<gpui_component::Root>())
        .expect("Skie's window is open");
    window
        .read_with(cx, |root, _| root.view().clone().downcast().unwrap())
        .unwrap()
}

#[gpui::test]
async fn work_goes_on_while_the_window_is_closed(cx: &mut TestAppContext) {
    use crate::transfers::{Status, TransferView};

    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.update(|_, cx| cx.set_global(h.core.clone()));
    // Windows keeps this one open so that the app outlives the visible one.
    cx.update(crate::background::keep_alive);
    h.core.transfers.update(cx, |t, cx| {
        t.pull = Some(TransferView {
            title: "Pulling nginx".into(),
            progress: skie_podman::TransferProgress::default(),
            status: Status::Running,
        });
        cx.notify();
    });

    vcx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(cx.read(crate::background::main_window).is_none());
    assert_eq!(cx.windows().len(), 1, "the invisible window stays");

    cx.update(crate::background::show_window);
    cx.run_until_parked();
    let skie = shown_skie(cx);
    assert!(
        skie.read_with(cx, |s, cx| s.transfers.read(cx).pulling()),
        "the new window shows the pull that was running"
    );
    // Asking again brings that window forward instead of opening another.
    cx.update(crate::background::show_window);
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2);
}

#[cfg(target_os = "macos")]
#[gpui::test]
async fn cmd_w_closes_the_window_and_settings_brings_one_back(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.update(|_, cx| {
        crate::menu::init(cx);
        cx.set_global(h.core.clone());
    });
    vcx.simulate_keystrokes("cmd-w");
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "⌘W closes the window");

    // With no window, only the app-wide handler can answer.
    cx.update(|cx| cx.dispatch_action(&crate::palette::OpenSettings));
    cx.run_until_parked();
    let shown = shown_skie(cx).read_with(cx, |s, _| s.route.clone());
    assert_eq!(shown, Route::Page(Page::Settings));
}

/// gpui's test platform cannot move a window and panics when asked to, which is how this knows.
/// (That a drag from elsewhere does not move it: see
/// `a_drag_that_leaves_the_log_still_selects_and_ends`.)
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[gpui::test]
#[should_panic(expected = "not implemented")]
async fn dragging_the_title_bar_moves_the_window(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (_h, mut vcx) = open_skie(cx, &fake);
    let at = |x: f32| gpui::point(gpui::px(x), gpui::px(17.));
    drag(&mut vcx, at(300.), at(320.));
}

// ---- Play Kube -------------------------------------------------------------------------------

const KUBE_YAML: &str = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: demo\nspec:\n  containers:\n    - name: web\n      image: nginx\n";

#[gpui::test]
async fn play_kube_posts_the_yaml_and_reports_what_was_created(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/play/kube",
        200,
        r#"{"Pods":[{"ID":"pod1","Containers":["c1","c2"]}],"Volumes":[{"Name":"v1"}]}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::PlayKube);

    h.skie.update_in(&mut vcx, |s, window, cx| {
        let form = s.res.kube_form.as_ref().expect("the play-kube form opens");
        assert!(form.start, "pods start by default");
        form.yaml
            .update(cx, |i, cx| i.set_value(KUBE_YAML, window, cx));
        s.submit_play_kube(window, cx);
    });
    wait_until(cx, "the play request", |_| {
        fake.saw("POST /libpod/play/kube?start=true")
    });
    // The YAML goes out unchanged, and the report is shown on the Pods page.
    assert_eq!(
        fake.body_of("POST /libpod/play/kube").as_deref(),
        Some(KUBE_YAML)
    );
    wait_until(cx, "the Pods page with the report", |cx| {
        cx.read_entity(&h.skie, |s, _| {
            s.res.notice.as_deref() == Some("Created 1 pod, 2 containers and 1 volume")
        })
    });
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Pods));
}

#[gpui::test]
async fn play_kube_can_create_without_starting_and_shows_per_container_errors(
    cx: &mut TestAppContext,
) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/play/kube",
        200,
        r#"{"Pods":[{"ID":"pod1","Containers":["c1"],"ContainerErrors":["web: image not found"]}]}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::PlayKube);
    wait_for_element(cx, &mut vcx, "kube-start");

    // Untick "Start pods after creating them".
    click(&mut vcx, "kube-start");
    h.skie.update_in(&mut vcx, |s, window, cx| {
        let form = s.res.kube_form.as_ref().unwrap();
        assert!(!form.start);
        form.yaml
            .update(cx, |i, cx| i.set_value(KUBE_YAML, window, cx));
    });
    click(&mut vcx, "kube-go");
    wait_until(cx, "the play request without start", |_| {
        fake.saw("POST /libpod/play/kube?start=false")
    });
    wait_until(cx, "the error to be reported", |cx| {
        cx.read_entity(&h.skie, |s, _| {
            s.res
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("Errors: web: image not found"))
        })
    });
}

#[gpui::test]
async fn play_kube_rejects_empty_yaml_without_calling_podman(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::PlayKube);
    h.skie.update_in(&mut vcx, |s, window, cx| {
        let form = s.res.kube_form.as_ref().unwrap();
        form.yaml
            .update(cx, |i, cx| i.set_value("  \n", window, cx));
        s.submit_play_kube(window, cx);
    });
    vcx.run_until_parked();
    assert!(!fake.saw("POST /libpod/play/kube"));
    let error = h
        .engine
        .read_with(&vcx, |e, _| e.last_error.clone().unwrap_or_default());
    assert!(error.contains("Paste some Kubernetes YAML"), "{error:?}");
    assert_eq!(
        route(&h, &mut vcx),
        Route::PlayKube,
        "the form stays open so nothing typed is lost"
    );
}

// ---- Podman machines --------------------------------------------------------------------------

const MACHINES: &str = r#"[
  {"Name":"skie-t-a","Default":true,"Running":true,"VMType":"wsl","CPUs":4,"Memory":"4294967296","DiskSize":"107374182400"},
  {"Name":"skie-t-b","Default":false,"Running":false,"VMType":"wsl","CPUs":2,"Memory":"2147483648","DiskSize":"53687091200"},
  {"Name":"skie-t-c","Default":false,"Running":false,"VMType":"wsl","CPUs":2,"Memory":"2147483648","DiskSize":"53687091200"},
  {"Name":"skie-t-d","Default":false,"Running":false,"VMType":"wsl","CPUs":2,"Memory":"2147483648","DiskSize":"53687091200"}
]"#;

/// Every machine action runs the `podman` CLI; the tests point Skie at a fake one that records the
/// calls (see `test_support::fake_cli`), so nothing touches real machines. Platforms without
/// machines (Linux runs Podman natively) have nothing to test here.
#[gpui::test]
async fn the_machines_page_drives_the_podman_cli(cx: &mut TestAppContext) {
    use crate::test_support::fake_cli;
    if !skie_podman::machine::machines_supported() {
        return;
    }
    let _machines = fake_cli::exclusive();
    fake_cli::set_machines(MACHINES);
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    crate::test_support::assert_fake_podman();
    go(&h, &mut vcx, Route::Page(Page::Machines));
    for m in ["a", "b", "c", "d"] {
        wait_for_element(cx, &mut vcx, leak(format!("machine-toggle-skie-t-{m}")));
    }

    // Each action gets its own machine so one running operation never disables another's button.
    // Stop the running machine.
    click(&mut vcx, "machine-toggle-skie-t-a");
    fake_cli::wait_for_call(cx, "machine stop", "skie-t-a");
    // Start a stopped one.
    click(&mut vcx, "machine-toggle-skie-t-b");
    fake_cli::wait_for_call(cx, "machine start", "skie-t-b");
    // Make another the default connection ("Set default" is offered only on non-defaults).
    assert!(
        vcx.debug_bounds("machine-default-skie-t-a").is_none(),
        "the default machine has no Set default button"
    );
    click(&mut vcx, "machine-default-skie-t-c");
    fake_cli::wait_for_call(cx, "system connection default", "skie-t-c");
    // Removing needs a second, explicit click.
    click(&mut vcx, "machine-remove-skie-t-d");
    wait_for_element(cx, &mut vcx, "machine-confirm-skie-t-d");
    assert!(
        !fake_cli::saw("machine rm", "skie-t-d"),
        "the first click only asks"
    );
    click(&mut vcx, "machine-confirm-skie-t-d");
    fake_cli::wait_for_call(cx, "machine rm", "skie-t-d");
    assert!(fake_cli::saw("machine rm --force", "skie-t-d"));

    fake_cli::set_machines("[]");
}

#[gpui::test]
async fn creating_a_machine_validates_the_form_then_runs_machine_init(cx: &mut TestAppContext) {
    use crate::test_support::fake_cli;
    if !skie_podman::machine::machines_supported() {
        return;
    }
    let _machines = fake_cli::exclusive();
    fake_cli::set_machines("[]");
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    crate::test_support::assert_fake_podman();
    go(&h, &mut vcx, Route::Page(Page::Machines));
    wait_for_element(cx, &mut vcx, "machine-new");
    click(&mut vcx, "machine-new");
    let view = h.skie.read_with(&vcx, |s, _| s.machines_view.clone());
    assert!(view.read_with(&vcx, |v, _| v.form_is_open()));

    // A name Podman would reject is refused before anything runs.
    view.update_in(&mut vcx, |v, window, cx| {
        v.fill_and_submit("not a valid name!", 2, 2048, 20, window, cx);
    });
    let error = view.read_with(&vcx, |v, _| v.form_error().map(str::to_owned));
    assert!(error.is_some(), "an invalid name is reported in the form");
    assert!(!fake_cli::saw("machine init", "not a valid name"));

    // So is an image Podman would take for a file.
    view.update_in(&mut vcx, |v, window, cx| {
        v.set_image("machine-os", window, cx);
        v.fill_and_submit("skie-t-new", 2, 2048, 20, window, cx);
        assert!(v.form_error().is_some_and(|e| e.contains("registry")));
        v.set_image("quay.io/podman/machine-os:5.8", window, cx);
        v.fill_and_submit("skie-t-new", 2, 2048, 20, window, cx);
    });
    fake_cli::wait_for_call(cx, "machine init", "skie-t-new");
    let init = fake_cli::calls()
        .into_iter()
        .find(|c| c.starts_with("machine init") && c.contains("skie-t-new"))
        .unwrap();
    assert!(
        init.contains("--cpus=2")
            && init.contains("--memory=2048")
            && init.contains("--disk-size=20")
            && init.contains("--image=docker://quay.io/podman/machine-os:5.8"),
        "{init}"
    );
    // The form closes once the operation is under way.
    assert!(!view.read_with(&vcx, |v, _| v.form_is_open()));
}

// ---- Settings ---------------------------------------------------------------------------------

#[gpui::test]
async fn the_proxy_is_the_computers_typed_or_none(cx: &mut TestAppContext) {
    use skie_podman::proxy::ProxyMode;
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    // Tall enough to show the whole page.
    vcx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(2400.)));
    go(&h, &mut vcx, Route::Page(Page::Settings));
    let mode =
        |vcx: &mut VisualTestContext| vcx.update(|_, cx| crate::settings::get(cx).proxy.mode());
    assert_eq!(mode(&mut vcx), ProxyMode::System, "without a choice");
    for wanted in [ProxyMode::Manual, ProxyMode::Off, ProxyMode::System] {
        let chip = leak(format!("proxy-{}", wanted.slug()));
        wait_for_element(cx, &mut vcx, chip);
        click(&mut vcx, chip);
        assert_eq!(mode(&mut vcx), wanted);
    }
}

// ---- Container terminal -----------------------------------------------------------------------

#[gpui::test]
async fn the_terminal_tab_opens_a_shell_and_forwards_keystrokes(cx: &mut TestAppContext) {
    use crate::app::DetailTab;
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        &format!("/libpod/containers/{WEB}/exec"),
        201,
        r#"{"Id":"exec1"}"#,
    );
    fake.hijack("POST", "/libpod/exec/exec1/start", "/ # ");
    fake.route("POST", "/libpod/exec/exec1/resize", 200, "");
    fake.route(
        "GET",
        "/libpod/exec/exec1/json",
        200,
        r#"{"Running":false,"ExitCode":0}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    h.skie
        .update(&mut vcx, |s, cx| s.set_tab(DetailTab::Terminal, cx));
    vcx.run_until_parked();
    let term = h
        .skie
        .read_with(&vcx, |s, _| s.detail.terminal.clone())
        .expect("a running container gets a terminal");

    // The shell is created, started with an upgrade, and its prompt reaches the screen.
    wait_until(cx, "the exec session to start", |_| {
        fake.saw(&format!("POST /libpod/containers/{WEB}/exec"))
            && fake.saw("POST /libpod/exec/exec1/start")
    });
    wait_until(cx, "the prompt", |cx| {
        cx.read_entity(&term, |t, _| t.screen_text().contains("/ #"))
    });

    // Keystrokes go to the shell (the fake echoes them back, like a tty would).
    vcx.simulate_keystrokes("l s enter");
    wait_until(cx, "the shell to receive the keystrokes", |_| {
        // Enter is a carriage return. It may arrive after the letters, in a packet of its own.
        fake.typed().ends_with("ls\r")
    });
    wait_until(cx, "the echo on screen", |cx| {
        cx.read_entity(&term, |t, _| t.screen_text().contains("ls"))
    });

    // Edit > Paste reaches the shell too, not just ⌘V.
    vcx.write_to_clipboard(gpui::ClipboardItem::new_string("pasted-text".into()));
    vcx.dispatch_action(gpui_component::input::Paste);
    wait_until(cx, "the shell to receive the pasted text", |_| {
        fake.typed().contains("pasted-text")
    });
}

#[gpui::test]
async fn attaching_talks_to_the_main_process_if_it_has_a_terminal(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (inspect, attach) = (
        format!("/libpod/containers/{WEB}/json"),
        format!("/libpod/containers/{WEB}/attach"),
    );
    fake.route("GET", &inspect, 200, r#"{"Config":{"Tty":false}}"#);
    fake.hijack("POST", &attach, "main> ");
    fake.route("POST", &format!("/libpod/containers/{WEB}/resize"), 200, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    let inspected = |h: &Harness, cx: &mut VisualTestContext| {
        h.skie.read_with(cx, |s, _| s.detail.inspect.is_some())
    };

    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_until(cx, "the details", |_| inspected(&h, &mut vcx));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("tab-Attach").is_none());

    fake.route("GET", &inspect, 200, r#"{"Config":{"Tty":true}}"#);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_until(cx, "the details", |_| inspected(&h, &mut vcx));
    vcx.run_until_parked();
    click(&mut vcx, "tab-Attach");
    let term = h
        .skie
        .read_with(&vcx, |s, _| s.detail.attached.clone())
        .expect("a running container can be attached to");
    wait_until(cx, "what the main process shows", |cx| {
        cx.read_entity(&term, |t, _| t.screen_text().contains("main>"))
    });
    vcx.simulate_keystrokes("h i enter");
    wait_until(cx, "the keys to arrive", |_| fake.typed().ends_with("hi\r"));

    // Leaving the page must not type anything into the process, as it does into a shell.
    drop(term);
    go(&h, &mut vcx, Route::Page(Page::Containers));
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert_eq!(fake.typed(), "hi\r");
}

#[gpui::test]
async fn a_stopped_container_has_no_terminal(cx: &mut TestAppContext) {
    use crate::app::DetailTab;
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(DB.into()));
    h.skie
        .update(&mut vcx, |s, cx| s.set_tab(DetailTab::Terminal, cx));
    vcx.run_until_parked();
    assert!(
        h.skie.read_with(&vcx, |s, _| s.detail.terminal.is_none()),
        "only running containers get a shell"
    );
    assert!(!fake.saw(&format!("POST /libpod/containers/{DB}/exec")));
}

// ---- Image page, archives ---------------------------------------------------------------------

/// A fresh folder for the files of one test.
fn test_folder(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("skie-archives-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Waits until the engine has no unfinished task and returns the titles and errors of all tasks,
/// newest first.
fn finished_tasks(cx: &mut TestAppContext, h: &Harness) -> Vec<(String, Option<String>)> {
    wait_until(cx, "the tasks to finish", |cx| {
        cx.read_entity(&h.engine, |e, _| {
            !e.tasks.is_empty() && e.tasks.running() == 0
        })
    });
    cx.read_entity(&h.engine, |e, _| {
        e.tasks
            .newest_first()
            .map(|t| {
                let error = match &t.state {
                    TaskState::Failed(e) => Some(e.clone()),
                    _ => None,
                };
                (t.title.clone(), error)
            })
            .collect()
    })
}

#[gpui::test]
async fn an_image_opens_from_the_list_and_shows_its_history(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        "/libpod/images/img1/history",
        200,
        r#"[{"Created":1700000000,"CreatedBy":"/bin/sh -c apk add curl","Size":42},{"CreatedBy":"/bin/sh -c LONG"}]"#
            .replace("LONG", &"make install && ".repeat(40))
            .as_str(),
    );
    fake.route("GET", "/libpod/images/img1/json", 200, r#"{"Id":"img1"}"#);
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Images));
    wait_for_element(cx, &mut vcx, "open-img-img1");
    click(&mut vcx, "open-img-img1");
    assert_eq!(route(&h, &mut vcx), Route::ImageDetail("img1".into()));
    wait_until(cx, "history and inspect", |cx| {
        h.skie.read_with(cx, |s, _| {
            s.res.history.is_some() && s.res.inspect.is_some() && s.res.users.is_some()
        })
    });
    h.skie.read_with(&vcx, |s, _| {
        let history = s.res.history.clone().unwrap().unwrap();
        assert_eq!(history[0].instruction(), "RUN apk add curl");
        assert!(s.res.inspect.clone().unwrap().unwrap().contains("img1"));
    });
    // A long step opens and closes; a short one has nothing to open.
    click(&mut vcx, "res-tab-History");
    for (step, open) in [(0, None), (1, Some(1)), (1, None)] {
        wait_for_element(cx, &mut vcx, "history-step-1");
        click(&mut vcx, leak(format!("history-step-{step}")));
        h.skie
            .read_with(&vcx, |s, _| assert_eq!(s.res.history_open, open));
    }
    for tab in ["res-tab-Inspect", "res-tab-Summary"] {
        wait_for_element(cx, &mut vcx, tab);
        click(&mut vcx, tab);
    }
}

#[gpui::test]
async fn an_extension_checks_the_image_being_viewed(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let user = |name: &str| format!(r#"{{"Id":"img1","Config":{{"User":"{name}"}}}}"#);
    fake.route("GET", "/libpod/images/img1/json", 200, &user(""));
    let (h, mut vcx) = open_skie(cx, &fake);
    wait_until(cx, "the extension to load", |cx| {
        cx.read(|cx| {
            let extensions = h.skie.read(cx).extensions.read(cx);
            !skie_extensions::image_checkers(&extensions.list).is_empty()
        })
    });
    go(&h, &mut vcx, Route::ImageDetail("img1".into()));
    wait_for_element(cx, &mut vcx, "res-tab-Checks");
    click(&mut vcx, "res-tab-Checks");
    let worst = |cx: &TestAppContext| {
        h.skie.read_with(cx, |s, _| {
            let reports = s.res.checks.as_ref()?;
            assert_eq!(reports[0].checker, "Hello Checks");
            Some(reports[0].result.as_ref().unwrap()[0].clone())
        })
    };
    wait_until(cx, "the checks", |cx| worst(cx).is_some());
    let found = worst(cx).unwrap();
    assert_eq!((found.name.as_str(), found.passed), ("Runs as root", false));

    // The image is looked at again when asked, not from memory.
    fake.route("GET", "/libpod/images/img1/json", 200, &user("web"));
    wait_for_element(cx, &mut vcx, "img-check-again");
    click(&mut vcx, "img-check-again");
    wait_until(cx, "the new checks", |cx| {
        worst(cx).is_some_and(|check| check.passed)
    });
}

#[gpui::test]
async fn saving_an_image_writes_the_file_the_user_picked(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("GET", "/libpod/images/export", 200, "ARCHIVE");
    let (h, mut vcx) = open_skie(cx, &fake);
    let dir = test_folder("save");
    go(&h, &mut vcx, Route::ImageDetail("img1".into()));
    wait_for_element(cx, &mut vcx, "img-save");

    // Cancelling the dialog does nothing.
    click(&mut vcx, "img-save");
    vcx.simulate_new_path_selection(|_| None);
    vcx.run_until_parked();
    assert!(!fake.saw("GET /libpod/images/export"));

    click(&mut vcx, "img-save");
    let dest = dir.join("nginx.tar");
    vcx.simulate_new_path_selection(|_| Some(dest.clone()));
    let tasks = finished_tasks(cx, &h);
    assert_eq!(
        tasks,
        [(
            "Save image docker.io/library/nginx:alpine to nginx.tar".to_owned(),
            None
        )]
    );
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "ARCHIVE");
    assert!(fake.requests().iter().any(|r| {
        r.starts_with("GET /libpod/images/export")
            && r.contains("references=docker.io/library/nginx:alpine")
    }));
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
async fn selected_images_are_saved_together(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        "/libpod/images/json",
        200,
        r#"[{"Id":"img1","RepoTags":["localhost/a:1","localhost/a:2"]},{"Id":"img2","RepoTags":null},{"Id":"img3","RepoTags":["localhost/c:1"]}]"#,
    );
    fake.route("GET", "/libpod/images/export", 200, "ARCHIVE");
    let (h, mut vcx) = open_skie(cx, &fake);
    let dir = test_folder("bulk");
    go(&h, &mut vcx, Route::Page(Page::Images));
    for checkbox in ["sel-Images-img1", "sel-Images-img2"] {
        wait_for_element(cx, &mut vcx, checkbox);
        click(&mut vcx, checkbox);
    }
    wait_for_element(cx, &mut vcx, "bulk-Images-Save");
    click(&mut vcx, "bulk-Images-Save");
    vcx.simulate_new_path_selection(|_| Some(dir.join("both.tar")));
    let tasks = finished_tasks(cx, &h);
    assert_eq!(tasks, [("Save 2 images to both.tar".to_owned(), None)]);
    // Every name of an image, or its id when it has none; not the image left out.
    let request = fake
        .requests()
        .into_iter()
        .find(|r| r.starts_with("GET /libpod/images/export"))
        .unwrap();
    assert!(
        request.ends_with("&references=localhost/a:1&references=localhost/a:2&references=img2"),
        "{request}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
async fn a_container_is_exported_to_a_file(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        &format!("/libpod/containers/{WEB}/export"),
        200,
        "FILES",
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    let dir = test_folder("export");
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-export");
    click(&mut vcx, "d-export");
    vcx.simulate_new_path_selection(|_| Some(dir.join("web.tar")));
    let tasks = finished_tasks(cx, &h);
    assert_eq!(
        tasks,
        [("Export container web to web.tar".to_owned(), None)]
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("web.tar")).unwrap(),
        "FILES"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
async fn the_forms_on_a_container_s_page_fit_a_small_window(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let inspect = r#"{"State":{"Running":false},"HostConfig":{}}"#;
    fake.route(
        "GET",
        &format!("/libpod/containers/{WEB}/json"),
        200,
        inspect,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.simulate_resize(gpui::size(gpui::px(900.), gpui::px(600.)));
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-export");
    let inside = |vcx: &mut VisualTestContext, selectors: &[&'static str]| {
        for selector in selectors {
            let at = vcx.debug_bounds(selector).expect(selector);
            assert!(at.right() <= gpui::px(900.), "{selector} at {at:?}");
            assert!(at.bottom() <= gpui::px(600.), "{selector} at {at:?}");
            assert!(at.size.height >= gpui::px(16.), "{selector} at {at:?}");
        }
    };
    let tools = ["d-rename", "d-commit", "d-limits", "d-copy", "d-export"];
    inside(&mut vcx, &tools);
    click(&mut vcx, "d-copy");
    vcx.run_until_parked();
    let copy = [
        "copy-out",
        "copy-in-file",
        "copy-in-folder",
        "copy-replace",
        "copy-close",
    ];
    inside(&mut vcx, &copy);
    click(&mut vcx, "d-limits");
    wait_for_element(cx, &mut vcx, "limits-go");
    let limits = [
        "limits-restart-no",
        "limits-restart-unless-stopped",
        "limits-go",
        "limits-cancel",
    ];
    inside(&mut vcx, &limits);
}

#[gpui::test]
async fn a_container_s_limits_can_be_changed(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let inspect = r#"{"State":{"Running":true},"HostConfig":{"Memory":536870912}}"#;
    fake.route(
        "GET",
        &format!("/libpod/containers/{WEB}/json"),
        200,
        inspect,
    );
    let update = format!("/libpod/containers/{WEB}/update");
    fake.route("POST", &update, 201, "{}");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-limits");
    click(&mut vcx, "d-limits");
    wait_for_element(cx, &mut vcx, "limits-go");
    let type_memory = |vcx: &mut VisualTestContext, text: &'static str| {
        h.skie.update_in(vcx, |s, window, cx| {
            let memory = s.res.limits_form.as_ref().unwrap().memory.clone();
            let shown = memory.read(cx).value().to_string();
            memory.update(cx, |i, cx| i.set_value(text, window, cx));
            shown
        })
    };
    assert_eq!(type_memory(&mut vcx, "1m"), "512m");
    click(&mut vcx, "limits-go");
    let error = h.engine.read_with(&vcx, |e, _| e.last_error.clone());
    assert!(error.is_some_and(|e| e.contains("at least 6m")));
    assert!(!fake.saw(&format!("POST {update}")), "not sent");

    type_memory(&mut vcx, "1g");
    click(&mut vcx, "limits-restart-always");
    click(&mut vcx, "limits-go");
    wait_until(cx, "the question to close", |cx| {
        h.skie.read_with(cx, |s, _| s.res.limits_form.is_none())
    });
    let sent = fake.body_of(&format!("POST {update}?restartPolicy=always"));
    let memory = r#"{"memory":{"limit":1073741824,"swap":2147483648}}"#;
    assert_eq!(sent.as_deref(), Some(memory));
}

#[gpui::test]
async fn files_are_copied_out_of_a_container(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let archive = format!("/libpod/containers/{WEB}/archive");
    // An empty archive: Podman's answer for what is neither a file nor a folder.
    fake.route("GET", &archive, 200, &"\0".repeat(1024));
    let (h, mut vcx) = open_skie(cx, &fake);
    let dir = test_folder("copy");
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-copy");
    click(&mut vcx, "d-copy");
    vcx.run_until_parked();
    let last_error = |vcx: &VisualTestContext| {
        h.engine
            .read_with(vcx, |e, _| e.last_error.clone().unwrap_or_default())
    };
    // Would open the folder chooser, which tests do not have.
    click(&mut vcx, "copy-out");
    let error = last_error(&vcx);
    assert!(error.contains("starting with /"), "{error}");

    h.skie.update_in(&mut vcx, |s, window, cx| {
        let from = s.res.copy_form.as_ref().unwrap().from.clone();
        from.update(cx, |i, cx| i.set_value("/etc/nginx", window, cx));
        s.copy_out(dir.clone(), window, cx);
    });
    wait_until(cx, "the answer", |_| {
        last_error(&vcx).contains("not a file or folder")
    });
    assert!(fake.saw(&format!("GET {archive}?path=/etc/nginx")));
    assert!(
        !h.skie
            .read_with(&vcx, |s, _| s.res.copy_form.as_ref().unwrap().replace)
    );
    click(&mut vcx, "copy-replace");
    assert!(
        h.skie
            .read_with(&vcx, |s, _| s.res.copy_form.as_ref().unwrap().replace)
    );
    // Only one of the two questions is open at a time.
    click(&mut vcx, "d-rename");
    assert!(h.skie.read_with(&vcx, |s, _| s.res.copy_form.is_none()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
async fn a_volume_is_exported_and_imported_after_asking(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let volumes = r#"[{"Name":"db","Driver":"local"}]"#;
    fake.route("GET", "/libpod/volumes/json", 200, volumes);
    fake.route("GET", "/libpod/volumes/db/export", 200, "FILES");
    fake.route("POST", "/libpod/volumes/db/import", 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    let dir = test_folder("volume");
    let archive = dir.join("db.tar");
    go(&h, &mut vcx, Route::Volume("db".into()));
    wait_for_element(cx, &mut vcx, "vd-export");
    click(&mut vcx, "vd-export");
    let picked = archive.clone();
    vcx.simulate_new_path_selection(|_| Some(picked));
    let tasks = finished_tasks(cx, &h);
    assert_eq!(tasks, [("Export volume db to db.tar".to_owned(), None)]);
    assert_eq!(std::fs::read_to_string(&archive).unwrap(), "FILES");

    let offer = |vcx: &mut VisualTestContext| {
        h.skie.update(vcx, |s, cx| {
            s.res.volume_import = Some(archive.clone());
            cx.notify();
        });
        vcx.run_until_parked();
    };
    offer(&mut vcx);
    click(&mut vcx, "vd-import-cancel");
    let kept = h.skie.read_with(&vcx, |s, _| s.res.volume_import.clone());
    assert_eq!(kept, None);
    assert!(!fake.saw("POST /libpod/volumes/db/import"), "only asked");
    offer(&mut vcx);
    click(&mut vcx, "vd-import-go");
    wait_until(cx, "the import", |_| {
        fake.body_of("POST /libpod/volumes/db/import").as_deref() == Some("FILES")
    });
    std::fs::remove_dir_all(dir).unwrap();
}

#[gpui::test]
async fn archives_are_loaded_and_filesystems_imported(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/images/load",
        200,
        r#"{"Names":["localhost/a:1"]}"#,
    );
    fake.route("POST", "/libpod/images/import", 200, r#"{"Id":"sha256:1"}"#);
    let (h, mut vcx) = open_skie(cx, &fake);
    let dir = test_folder("load");
    let file = dir.join("My App.tar");
    std::fs::write(&file, "TAR").unwrap();

    go(&h, &mut vcx, Route::Page(Page::Images));
    wait_for_element(cx, &mut vcx, "load-open");
    click(&mut vcx, "load-open");
    assert_eq!(route(&h, &mut vcx), Route::ImageLoad);
    // The test platform has no dialog for picking files, so this starts where it ends.
    h.skie.update_in(&mut vcx, |s, window, cx| {
        s.load_archives(vec![file.clone()], window, cx);
    });
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Images));
    finished_tasks(cx, &h);
    assert_eq!(fake.body_of("POST /libpod/images/load").unwrap(), "TAR");

    go(&h, &mut vcx, Route::ImageLoad);
    wait_for_element(cx, &mut vcx, "import-go");
    click(&mut vcx, "import-go");
    let error = h.engine.read_with(&vcx, |e, _| e.last_error.clone());
    assert_eq!(error.as_deref(), Some("Choose a tar file to import"));
    h.skie.update_in(&mut vcx, |s, window, cx| {
        s.set_import_file(vec![file.clone()], window, cx);
    });
    click(&mut vcx, "import-go");
    let tasks = finished_tasks(cx, &h);
    assert!(
        tasks.contains(&(
            "Import My App.tar as localhost/my-app:latest".to_owned(),
            None
        )),
        "{tasks:?}"
    );
    assert!(fake.saw("POST /libpod/images/import?reference=localhost/my-app:latest"));
    std::fs::remove_dir_all(dir).unwrap();
}

// ---- Multi-platform images --------------------------------------------------------------------

#[gpui::test]
async fn a_multi_platform_image_shows_its_platforms(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        "/libpod/images/json",
        200,
        r#"[{"Id":"list1","RepoTags":["localhost/app:1"],"Size":604,"IsManifestList":true}]"#,
    );
    fake.route("GET", "/libpod/manifests/list1/exists", 204, "");
    fake.route(
        "GET",
        "/libpod/manifests/list1/json",
        200,
        r#"{"manifests":[
            {"digest":"sha256:a","platform":{"os":"linux","architecture":"arm64"}},
            {"digest":"sha256:b","platform":{"os":"linux","architecture":"amd64"}}
        ]}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::ImageDetail("list1".into()));
    wait_until(cx, "the platforms", |cx| {
        h.skie.read_with(cx, |s, _| {
            s.res.platforms.is_some() && s.res.inspect.is_some()
        })
    });
    h.skie.read_with(&vcx, |s, _| {
        let platforms = s.res.platforms.as_ref().unwrap().as_ref().unwrap();
        let names: Vec<_> = platforms.iter().map(|p| p.platform.as_str()).collect();
        assert_eq!(names, ["linux/arm64", "linux/amd64"]);
        let inspect = s.res.inspect.as_ref().unwrap().as_ref().unwrap();
        assert!(inspect.contains("sha256:b"), "the list, not one image");
    });

    // Saving would quietly drop all platforms but one.
    wait_for_element(cx, &mut vcx, "img-save");
    click(&mut vcx, "img-save");
    h.engine.read_with(&vcx, |e, _| {
        let error = e.last_error.as_deref().unwrap_or_default();
        assert!(error.contains("several platforms"), "{error}");
    });
}

// ---- Secrets ---------------------------------------------------------------------------------

#[gpui::test]
async fn a_secret_is_stored_without_showing_up_in_tasks(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("POST", "/libpod/secrets/create", 200, r#"{"ID":"1"}"#);
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Secrets));
    wait_for_element(cx, &mut vcx, "create-secret");
    click(&mut vcx, "create-secret");
    assert_eq!(route(&h, &mut vcx), Route::SecretCreate(None));

    let fill = |vcx: &mut VisualTestContext, name: &str, value: &str| {
        h.skie.update_in(vcx, |s, window, cx| {
            let form = s.res.secret_form.as_ref().expect("the form opens");
            form.name
                .update(cx, |i, cx| i.set_value(name.to_owned(), window, cx));
            form.value
                .update(cx, |i, cx| i.set_value(value.to_owned(), window, cx));
        });
    };
    fill(&mut vcx, "token", "");
    click(&mut vcx, "secret-go");
    vcx.run_until_parked();
    assert!(
        !fake.saw("POST /libpod/secrets/create"),
        "there is no value"
    );

    fill(&mut vcx, "token", "s3cret ");
    click(&mut vcx, "secret-go");
    wait_until(cx, "the form to close", |cx| {
        h.skie
            .read_with(cx, |s, _| s.route == Route::Page(Page::Secrets))
    });
    let request = "POST /libpod/secrets/create?name=token";
    assert!(fake.saw(request), "{:?}", fake.requests());
    assert_eq!(fake.body_of(request).as_deref(), Some("s3cret "));
    h.engine.read_with(&vcx, |e, _| {
        assert!(!e.tasks.newest_first().any(|t| t.title.contains("s3cret")));
    });
}

#[gpui::test]
async fn secrets_are_listed_replaced_and_deleted(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        "/libpod/secrets/json",
        200,
        r#"[{"ID":"1","Spec":{"Name":"token","Driver":{"Name":"file"}}}]"#,
    );
    fake.route("DELETE", "/libpod/secrets/token", 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Secrets));
    wait_for_element(cx, &mut vcx, "replace-token");
    click(&mut vcx, "replace-token");
    assert_eq!(
        route(&h, &mut vcx),
        Route::SecretCreate(Some("token".into()))
    );
    wait_for_element(cx, &mut vcx, "secret-cancel");
    click(&mut vcx, "secret-cancel");
    wait_for_element(cx, &mut vcx, "rm-secret-token");
    click(&mut vcx, "rm-secret-token");
    wait_until(cx, "the request", |_| {
        fake.saw("DELETE /libpod/secrets/token")
    });
}

// ---- Container tools and disk usage ------------------------------------------------------------

fn type_name(h: &Harness, vcx: &mut VisualTestContext, name: &str) {
    h.skie.update_in(vcx, |s, window, cx| {
        let form = s.res.name_form.as_ref().expect("the question is open");
        form.name.update(cx, |i, cx| {
            i.set_value(name.to_owned(), window, cx);
            // A click on a button has taken the focus away.
            i.focus(window, cx);
        });
    });
}

const WEB_IN_BRIDGE: &str = r#"{"HostConfig":{"NetworkMode":"bridge"},
    "Config":{"Healthcheck":{"Test":["CMD-SHELL","curl -f localhost"]}},
    "State":{"Health":{"Status":"unhealthy","FailingStreak":2,"Log":[{"Output":"refused"}]}},
    "NetworkSettings":{"Networks":{"front":{"IPAddress":"10.89.0.2"}}}}"#;

/// The web container, publishing port 8080, with this health and in these networks.
fn web_with(status: &str, networks: &str) -> String {
    format!(
        r#"[{{"Id":"{WEB}","Names":["web"],"Image":"nginx","State":"running","Status":"{status}","Networks":[{networks}],
            "Ports":[{{"host_ip":"","container_port":80,"host_port":8080,"range":1,"protocol":"tcp"}}]}}]"#
    )
}

#[gpui::test]
async fn a_containers_networks_can_be_changed_and_its_health_checked(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let inspect = format!("/libpod/containers/{WEB}/json");
    fake.route("GET", &inspect, 200, WEB_IN_BRIDGE);
    fake.route(
        "GET",
        "/libpod/containers/json",
        200,
        &web_with("unhealthy", r#""front""#),
    );
    fake.route(
        "GET",
        "/libpod/networks/json",
        200,
        r#"[{"name":"front","driver":"bridge"},{"name":"other","driver":"bridge"},{"name":"back","driver":"bridge"}]"#,
    );
    let health = format!("/libpod/containers/{WEB}/healthcheck");
    fake.route("GET", &health, 200, r#"{"Status":"healthy"}"#);
    fake.route("POST", "/libpod/networks/back/connect", 200, "OK");
    fake.route("POST", "/libpod/networks/front/disconnect", 200, "OK");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "net-join-back");
    assert!(vcx.debug_bounds("net-join-front").is_none());
    // Podman's order changes from one answer to the next; the buttons' must not.
    let left = |vcx: &mut VisualTestContext, id| vcx.debug_bounds(id).unwrap().left();
    assert!(left(&mut vcx, "net-join-back") < left(&mut vcx, "net-join-other"));

    click(&mut vcx, "health-check");
    wait_until(cx, "the health check", |cx| {
        let notice = h.skie.read_with(cx, |s, _| s.res.notice.clone());
        notice.is_some_and(|n| n.contains("healthy"))
    });

    // Podman's own list says what changed, and the details are read again.
    fake.route(
        "GET",
        &inspect,
        200,
        &WEB_IN_BRIDGE.replace("\"front\"", "\"back\""),
    );
    vcx.run_until_parked();
    click(&mut vcx, "net-join-back");
    wait_until(cx, "the network to be joined", |_| {
        fake.saw("POST /libpod/networks/back/connect")
    });
    let body = fake.body_of("POST /libpod/networks/back/connect");
    assert_eq!(body, Some(format!(r#"{{"container":"{WEB}"}}"#)));
    wait_for_element(cx, &mut vcx, "net-leave-back");

    click(&mut vcx, "port-8080");
    assert_eq!(cx.opened_url().as_deref(), Some("http://localhost:8080"));
}

#[gpui::test]
async fn a_containers_kubernetes_yaml_can_be_copied(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let yaml = "apiVersion: v1\nkind: Pod\n";
    fake.route("GET", "/libpod/generate/kube", 200, yaml);
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "tab-Kube");
    click(&mut vcx, "tab-Kube");
    wait_until(cx, "the YAML", |cx| {
        h.skie.read_with(cx, |s, _| s.res.kube.is_some())
    });
    let asked = format!("GET /libpod/generate/kube?names={WEB}&service=false");
    assert!(fake.saw(&asked));
    vcx.run_until_parked();
    click(&mut vcx, "kube-copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(yaml));
}

#[gpui::test]
async fn an_open_container_page_follows_changes_made_elsewhere(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let inspect = format!("/libpod/containers/{WEB}/json");
    fake.route("GET", &inspect, 200, WEB_IN_BRIDGE);
    let list = "/libpod/containers/json";
    fake.route("GET", list, 200, &web_with("healthy", r#""front""#));
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "net-leave-front");

    fake.route("GET", list, 200, &web_with("healthy", ""));
    let host = WEB_IN_BRIDGE.replace("\"bridge\"", "\"host\"");
    fake.route("GET", &inspect, 200, &host);
    h.engine.update(&mut vcx, crate::engine::Engine::refresh);
    wait_until(cx, "the details to be read again", |cx| {
        let shown = h.skie.read_with(cx, |s, _| s.detail.inspect.clone());
        shown.is_some_and(|r| r.is_ok_and(|text| text.contains("\"host\"")))
    });
}

#[gpui::test]
async fn a_container_can_be_renamed_and_saved_as_an_image(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let rename = format!("/libpod/containers/{WEB}/rename");
    fake.route("POST", &rename, 204, "");
    fake.route("POST", "/libpod/commit", 200, r#"{"Id":"new"}"#);
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-rename");
    click(&mut vcx, "d-rename");

    // Taken by the other container.
    type_name(&h, &mut vcx, "db");
    vcx.run_until_parked();
    click(&mut vcx, "name-go");
    h.engine.read_with(&vcx, |e, _| {
        let error = e.last_error.as_deref().unwrap_or_default();
        assert!(
            error.contains("already is a container called db"),
            "{error}"
        );
    });
    assert!(!fake.saw(&format!("POST {rename}")));

    type_name(&h, &mut vcx, "front");
    // Not a simulated key: gpui's test platform would also type a line break into the field.
    vcx.dispatch_action(gpui_component::input::Enter { secondary: false });
    wait_until(cx, "the question to close", |cx| {
        h.skie.read_with(cx, |s, _| s.res.name_form.is_none())
    });
    assert!(fake.saw(&format!("POST {rename}?name=front")));
    wait_for_element(cx, &mut vcx, "dismiss-notice");
    click(&mut vcx, "dismiss-notice");

    vcx.run_until_parked();
    click(&mut vcx, "d-commit");
    type_name(&h, &mut vcx, "localhost/web:2");
    vcx.run_until_parked();
    click(&mut vcx, "name-go");
    wait_until(cx, "the notice", |cx| {
        let notice = h.skie.read_with(cx, |s, _| s.res.notice.clone());
        notice.is_some_and(|n| n.contains("localhost/web:2"))
    });
    wait_for_element(cx, &mut vcx, "dismiss-notice");
    assert!(fake.saw(&format!(
        "POST /libpod/commit?container={WEB}&repo=localhost/web&tag=2"
    )));
}

#[gpui::test]
async fn processes_are_listed_while_their_tab_is_open(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let top = format!("/libpod/containers/{WEB}/top");
    fake.route(
        "GET",
        &top,
        200,
        r#"{"Titles":["PID","COMMAND"],"Processes":[["1","nginx"]]}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "tab-Processes");
    assert!(!fake.saw(&format!("GET {top}")), "only when asked for");
    click(&mut vcx, "tab-Processes");
    let requests = || {
        let all = fake.requests();
        all.iter().filter(|r| r.contains("/top?")).count()
    };
    wait_until(cx, "a second look", |_| requests() >= 2);
    wait_for_element(cx, &mut vcx, "processes-table-grid");

    click(&mut vcx, "tab-Summary");
    h.skie
        .read_with(&vcx, |s, _| assert!(s.detail.processes_task.is_none()));
}

#[gpui::test]
async fn disk_usage_is_measured_when_asked(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("GET", "/libpod/system/df", 200, r#"{"ImagesSize":1000}"#);
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Dashboard));
    wait_for_element(cx, &mut vcx, "disk-measure");
    assert!(!fake.saw("GET /libpod/system/df"));
    click(&mut vcx, "disk-measure");
    wait_until(cx, "the sizes", |cx| {
        h.skie.read_with(cx, |s, _| {
            !s.res.disk_loading
                && s.res
                    .disk
                    .as_ref()
                    .is_some_and(|d| d.as_ref().is_ok_and(|d| d.images == 1000))
        })
    });
}

#[gpui::test]
async fn volume_sizes_are_measured_when_asked(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        "/libpod/volumes/json",
        200,
        r#"[{"Name":"db","Driver":"local"},{"Name":"new","Driver":"local"}]"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Volumes));
    wait_for_element(cx, &mut vcx, "measure-volumes");
    let text = |vcx: &VisualTestContext, name: &str| {
        h.skie.read_with(vcx, |s, _| s.volume_size_text(name))
    };
    assert_eq!(text(&vcx, "db"), "—");

    // Podman can fail at this, which must not look like "nothing measured yet".
    fake.route("GET", "/libpod/system/df", 500, r#"{"message":"no"}"#);
    click(&mut vcx, "measure-volumes");
    wait_for_element(cx, &mut vcx, "measure-error");

    fake.route(
        "GET",
        "/libpod/system/df",
        200,
        r#"{"Volumes":[{"VolumeName":"db","Size":2048,"ReclaimableSize":0}]}"#,
    );
    click(&mut vcx, "measure-volumes");
    wait_until(cx, "the size", |_| text(&vcx, "db") != "—");
    assert_eq!(text(&vcx, "db"), crate::fmt::bytes(2048));
    assert_eq!(text(&vcx, "new"), "—", "created after measuring");
}

// ---- Pause and kill --------------------------------------------------------------------------

#[gpui::test]
async fn a_running_container_can_be_paused_and_a_paused_one_resumed(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    for action in ["pause", "start"] {
        fake.route(
            "POST",
            &format!("/libpod/containers/{WEB}/{action}"),
            204,
            "",
        );
    }
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-pause");
    assert!(vcx.debug_bounds("d-kill").is_some());
    // From here on the engine lists it as paused.
    fake.route(
        "GET",
        "/libpod/containers/json",
        200,
        &format!(r#"[{{"Id":"{WEB}","Names":["web"],"Image":"nginx","State":"paused"}}]"#),
    );
    click(&mut vcx, "d-pause");
    wait_for_element(cx, &mut vcx, "d-start");
    assert!(fake.saw(&format!("POST /libpod/containers/{WEB}/pause")));
    assert!(
        vcx.debug_bounds("d-kill").is_some(),
        "it can still be killed"
    );
    click(&mut vcx, "d-start");
    wait_until(cx, "the start request", |_| {
        fake.saw(&format!("POST /libpod/containers/{WEB}/start"))
    });
    let titles: Vec<String> = h.engine.read_with(&vcx, |e, _| {
        e.tasks.newest_first().map(|t| t.title.clone()).collect()
    });
    assert!(
        titles.iter().any(|t| t == "Resume container web"),
        "{titles:?}"
    );
}

#[gpui::test]
async fn a_container_can_be_killed(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("POST", &format!("/libpod/containers/{WEB}/kill"), 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    wait_for_element(cx, &mut vcx, "d-kill");
    click(&mut vcx, "d-kill");
    wait_until(cx, "the kill request", |_| {
        fake.saw(&format!("POST /libpod/containers/{WEB}/kill"))
    });
}

// ---- Prune -----------------------------------------------------------------------------------

#[gpui::test]
async fn pruning_asks_first_and_reports_what_went(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "POST",
        "/libpod/containers/prune",
        200,
        r#"[{"Id":"b","Size":2000}]"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Containers));
    wait_for_element(cx, &mut vcx, "prune-Containers");
    click(&mut vcx, "prune-Containers");
    wait_for_element(cx, &mut vcx, "prune-cancel");
    click(&mut vcx, "prune-cancel");
    h.skie
        .read_with(&vcx, |s, _| assert!(s.res.prune.is_none()));
    assert!(!fake.saw("POST /libpod/containers/prune"), "cancelled");

    click(&mut vcx, "prune-Containers");
    wait_for_element(cx, &mut vcx, "prune-go");
    click(&mut vcx, "prune-go");
    wait_until(cx, "the report", |cx| {
        h.skie.read_with(cx, |s, _| s.res.notice.is_some())
    });
    let notice = h.skie.read_with(&vcx, |s, _| s.res.notice.clone());
    assert_eq!(
        notice.as_deref(),
        Some("Removed 1 stopped container (2.0 KB freed).")
    );
}

#[gpui::test]
async fn untagged_images_can_be_pruned_without_the_others(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("POST", "/libpod/images/prune", 200, "[]");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Page(Page::Images));
    for (choice, request) in [
        ("prune-untagged", "POST /libpod/images/prune"),
        ("prune-go", "POST /libpod/images/prune?all=true"),
    ] {
        wait_until(cx, "the previous prune to finish", |cx| {
            cx.read_entity(&h.engine, |e, _| !e.is_busy("prune:Images"))
        });
        wait_for_element(cx, &mut vcx, "prune-Images");
        click(&mut vcx, "prune-Images");
        wait_for_element(cx, &mut vcx, choice);
        click(&mut vcx, choice);
        wait_until(cx, "the request", |_| {
            fake.requests().iter().any(|r| r == request)
        });
    }
}

// ---- Selecting text ---------------------------------------------------------------------------

/// Where to press to start at the beginning of the row under `selector`, and where to release to
/// end after its last character. (The test platform's font has no glyphs to aim between.)
fn row_ends(
    vcx: &mut VisualTestContext,
    selector: &str,
) -> (gpui::Point<gpui::Pixels>, gpui::Point<gpui::Pixels>) {
    let row = vcx
        .debug_bounds(leak(selector))
        .unwrap_or_else(|| panic!("no row {selector:?} on screen"));
    let y = row.center().y;
    // The padding left of the text still belongs to the block.
    (
        gpui::point(row.left() - gpui::px(4.), y),
        gpui::point(row.right() - gpui::px(1.), y),
    )
}

fn drag(
    vcx: &mut VisualTestContext,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
) {
    use gpui::MouseButton::Left;
    vcx.simulate_mouse_down(from, Left, Modifiers::none());
    vcx.simulate_mouse_move(to, Left, Modifiers::none());
    vcx.simulate_mouse_up(to, Left, Modifiers::none());
}

fn copied(vcx: &VisualTestContext) -> Option<String> {
    vcx.read_from_clipboard().and_then(|c| c.text())
}

/// Opens the Logs tab of the running container with these lines in it.
fn open_logs(
    cx: &mut TestAppContext,
    fake: &FakePodman,
    text: &[u8],
) -> (Harness, VisualTestContext) {
    let (h, mut vcx) = open_skie(cx, fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    h.skie.update(&mut vcx, |s, cx| {
        s.set_tab(crate::app::DetailTab::Logs, cx);
        s.detail.logs.push(text);
        cx.notify();
    });
    wait_for_element(cx, &mut vcx, "logs-line-0");
    (h, vcx)
}

#[gpui::test]
async fn dragging_over_log_lines_selects_them_and_copy_takes_just_those(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_logs(cx, &fake, b"zero\none\n\nthree\nfour\n");
    assert!(h.skie.read_with(&vcx, |s, _| s.detail.logs.follow));

    let (from, _) = row_ends(&mut vcx, "logs-line-1");
    let (_, to) = row_ends(&mut vcx, "logs-line-3");
    drag(&mut vcx, from, to);
    vcx.simulate_keystrokes(&format!("{CMD}-c"));
    assert_eq!(copied(&vcx).as_deref(), Some("one\n\nthree"));
    assert!(
        !h.skie.read_with(&vcx, |s, _| s.detail.logs.follow),
        "new output must not scroll the text away while it is being selected"
    );

    // Moving without the button held changes nothing.
    let (_, last) = row_ends(&mut vcx, "logs-line-4");
    vcx.simulate_mouse_move(last, None, Modifiers::none());
    vcx.simulate_keystrokes(&format!("{CMD}-c"));
    assert_eq!(copied(&vcx).as_deref(), Some("one\n\nthree"));

    // Shift-click extends it, and new output leaves it alone.
    vcx.simulate_click(last, Modifiers::shift());
    h.skie.update(&mut vcx, |s, cx| {
        s.detail.logs.push(b"five\n");
        cx.notify();
    });
    vcx.dispatch_action(gpui_component::input::Copy);
    assert_eq!(copied(&vcx).as_deref(), Some("one\n\nthree\nfour"));

    vcx.simulate_keystrokes(&format!("{CMD}-a {CMD}-c"));
    assert_eq!(
        copied(&vcx).as_deref(),
        Some("zero\none\n\nthree\nfour\nfive")
    );
}

#[gpui::test]
async fn a_drag_that_leaves_the_log_still_selects_and_ends(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_logs(cx, &fake, b"zero\none\ntwo\n");
    let (from, _) = row_ends(&mut vcx, "logs-line-1");
    // Up into the title bar: everything above the start.
    drag(&mut vcx, from, gpui::point(gpui::px(300.), gpui::px(5.)));
    vcx.dispatch_action(gpui_component::input::Copy);
    assert_eq!(copied(&vcx).as_deref(), Some("zero\n"));

    // The button came up out there, so moving back does not carry on selecting.
    let (_, below) = row_ends(&mut vcx, "logs-line-2");
    vcx.simulate_mouse_move(below, None, Modifiers::none());
    let selected = h
        .skie
        .read_with(&vcx, |s, _| crate::selection::selected_text(s));
    assert_eq!(selected.as_deref(), Some("zero\n"));
}

#[gpui::test]
async fn inspect_text_can_be_selected(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route(
        "GET",
        &format!("/libpod/containers/{WEB}/json"),
        200,
        r#"{"Name":"web","Driver":"overlay"}"#,
    );
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(WEB.into()));
    h.skie.update(&mut vcx, |s, cx| {
        s.set_tab(crate::app::DetailTab::Inspect, cx);
    });
    wait_for_element(cx, &mut vcx, "inspect-line-1");

    // A triple-click takes the whole line.
    let (at, _) = row_ends(&mut vcx, "inspect-line-1");
    vcx.simulate_event(gpui::MouseDownEvent {
        position: at,
        button: gpui::MouseButton::Left,
        click_count: 3,
        ..Default::default()
    });
    vcx.simulate_keystrokes(&format!("{CMD}-c"));
    let line = copied(&vcx).expect("the line was copied");
    assert!(
        line.contains("overlay") != line.contains("web") && !line.contains('\n'),
        "{line:?}"
    );

    vcx.simulate_keystrokes(&format!("{CMD}-a {CMD}-c"));
    let all: serde_json::Value = serde_json::from_str(&copied(&vcx).unwrap()).unwrap();
    assert_eq!(all, serde_json::json!({"Name": "web", "Driver": "overlay"}));
}

/// Leaving the page removes the focused element; the shortcuts must not go with it.
#[gpui::test]
async fn shortcuts_keep_working_after_the_focused_text_is_gone(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_logs(cx, &fake, b"zero\n");
    let (from, to) = row_ends(&mut vcx, "logs-line-0");
    drag(&mut vcx, from, to);
    vcx.simulate_keystrokes(&format!("{CMD}-3"));
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Images));
    vcx.simulate_keystrokes(&format!("{CMD}-2"));
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Containers));
}

// ---- Keyboard access ---------------------------------------------------------------------------

/// Presses Enter or Space the way the platform does. GPUI activates a focused element on the key
/// *release*, which `simulate_keystrokes` (key-down only) never sends.
fn activate(vcx: &mut VisualTestContext, key: &str) {
    vcx.simulate_keystrokes(key);
    vcx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse(key).expect("a valid key"),
    });
}

#[gpui::test]
async fn tab_reaches_sidebar_entries_and_enter_activates_them(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    vcx.run_until_parked();
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Dashboard));

    // Tab order follows the page: the palette box first, then the sidebar entries top to bottom
    // (Dashboard, Containers, ...). Three tabs land on Containers; Enter opens it.
    vcx.simulate_keystrokes("tab tab tab");
    activate(&mut vcx, "enter");
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Containers));

    // Space activates too, and Shift+Tab walks backwards: one step back is Dashboard.
    vcx.simulate_keystrokes("shift-tab");
    activate(&mut vcx, "space");
    assert_eq!(route(&h, &mut vcx), Route::Page(Page::Dashboard));
}

#[gpui::test]
async fn buttons_are_tab_stops_that_enter_can_press(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    fake.route("POST", &format!("/libpod/containers/{DB}/start"), 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Container(DB.into()));
    wait_for_element(cx, &mut vcx, "d-start");

    // Count the Tab presses from a clean slate until Enter lands on Start. Earlier stops (the
    // sidebar) navigate away when pressed, so each attempt starts from the page again.
    let mut pressed = false;
    for tabs in 1..60 {
        go(&h, &mut vcx, Route::Container(DB.into()));
        h.skie
            .update_in(&mut vcx, |s, window, _| s.focus.focus(window));
        vcx.run_until_parked();
        for _ in 0..tabs {
            vcx.simulate_keystrokes("tab");
        }
        activate(&mut vcx, "enter");
        // The request goes out from a background task.
        std::thread::sleep(std::time::Duration::from_millis(40));
        vcx.run_until_parked();
        if fake.saw(&format!("POST /libpod/containers/{DB}/start")) {
            pressed = true;
            break;
        }
    }
    assert!(pressed, "the Start button is reachable by Tab and Enter");
}

// ---------------------------------------------------------------- SSH engines

/// Stands in for OpenSSH next to the app's settings: every login works, and the engine there has
/// one container.
#[cfg(unix)]
fn fake_ssh(cx: &TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    const SCRIPT: &str = r#"#!/bin/sh
while [ $# -gt 0 ]; do
  case "$1" in
    -G) exit 0 ;;
    -S) control=$2; shift ;;
    ControlMaster=yes) master=1 ;;
  esac
  shift
done
if [ -n "$master" ]; then : > "$control"; exec cat; fi
cr=$(printf '\r')
IFS= read -r request
while IFS= read -r line && [ "$line" != "$cr" ]; do :; done
case "$request" in
  *containers/json*) body='[{"Id":"cccccccccccc2222","Names":["far-away"],"State":"running"}]' ;;
  *info*) body='{}' ;;
  *) body='[]' ;;
esac
printf 'HTTP/1.1 200 OK\r\nContent-Length: %s\r\n\r\n%s' "${#body}" "$body"
"#;
    let file = cx.update(|cx| crate::settings::file(cx).unwrap().with_extension("ssh"));
    std::fs::write(&file, SCRIPT).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn ssh_engine() -> skie_podman::SshConnection {
    skie_podman::SshConnection {
        name: "builder".into(),
        host: "builder.example".into(),
        user: "podman".into(),
        port: 22,
        auth: skie_podman::SshAuth::Password,
        identity_file: None,
        read_only: true,
    }
}

fn container_names(h: &Harness, cx: &TestAppContext) -> Vec<String> {
    h.engine.read_with(cx, |e, _| {
        let all = e.snapshot.containers.iter();
        all.map(|c| c.name().to_owned()).collect()
    })
}

#[cfg(unix)]
#[gpui::test]
async fn an_ssh_engine_is_added_used_and_removed(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    fake_ssh(cx);
    go(&h, &mut vcx, Route::Page(Page::Connections));
    click(&mut vcx, "ssh-add");
    vcx.run_until_parked();
    let view = h.skie.read_with(&vcx, |s, _| s.remotes.clone());
    click(&mut vcx, "ssh-save");
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("ssh-error").is_some(), "no name yet");
    view.update_in(&mut vcx, |v, window, cx| {
        for (input, text) in [
            (&v.name, "builder"),
            (&v.host, "builder.example"),
            (&v.user, "podman"),
        ] {
            input.update(cx, |s, cx| s.set_value(text, window, cx));
        }
        v.save(cx);
    });
    wait_until(cx, "the containers over there", |cx| {
        container_names(&h, cx) == ["far-away"]
    });
    h.engine.read_with(cx, |e, _| {
        assert!(e.is_running());
        assert!(e.remote().unwrap().read_only, "changes were not allowed");
        assert!(e.client().unwrap().remote().is_some());
    });

    click(&mut vcx, "ssh-startup-builder");
    vcx.run_until_parked();
    let startup = cx.update(|cx| crate::remotes::startup(cx));
    assert_eq!(startup.unwrap().name, "builder");

    click(&mut vcx, "ssh-remove-builder");
    vcx.run_until_parked();
    click(&mut vcx, "ssh-remove-confirm");
    wait_until(cx, "this computer's containers", |cx| {
        container_names(&h, cx) == ["web", "db"]
    });
    assert_eq!(cx.update(|cx| crate::remotes::startup(cx)), None);
    view.read_with(cx, |v, _| assert!(v.saved.connections().is_empty()));
}

#[gpui::test]
async fn a_login_that_needs_the_user_asks_on_every_page(cx: &mut TestAppContext) {
    use skie_podman::SshProblem;
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    // There is no `ssh` here, so every try fails.
    h.engine
        .update(cx, |e, cx| e.use_remote(Some(ssh_engine()), cx));
    let failed = |cx: &mut TestAppContext| {
        wait_until(cx, "the login to fail", |cx| {
            cx.read_entity(&h.engine, |e, _| {
                matches!(e.connection, Connection::Ssh(SshProblem::Failed(_)))
            })
        });
    };
    failed(cx);
    assert!(container_names(&h, cx).is_empty(), "not the local ones");
    let ask = |cx: &mut TestAppContext, problem: SshProblem| {
        h.engine.update(cx, |e, cx| {
            e.connection = Connection::Ssh(problem);
            cx.notify();
        });
        cx.run_until_parked();
    };

    go(&h, &mut vcx, Route::Page(Page::Containers));
    click(&mut vcx, "ssh-retry");
    failed(cx);
    ask(cx, SshProblem::PasswordNeeded);
    let login = h.skie.read_with(&vcx, |s, _| s.login.clone());
    login.update_in(&mut vcx, |l, window, cx| {
        l.secret
            .update(cx, |s, cx| s.set_value("not a real one", window, cx));
    });
    click(&mut vcx, "ssh-connect");
    vcx.run_until_parked();
    login.read_with(&vcx, |l, cx| {
        assert_eq!(l.secret.read(cx).value().as_ref(), "", "not kept on screen");
    });
    failed(cx);

    ask(
        cx,
        SshProblem::UnknownHost {
            host: "builder.example".into(),
            fingerprint: "SHA256:abc".into(),
        },
    );
    assert!(vcx.debug_bounds("ssh-fingerprint").is_some());
    click(&mut vcx, "ssh-trust");
    failed(cx);

    h.engine.update(cx, |e, cx| e.use_remote(None, cx));
    wait_until(cx, "this computer's containers", |cx| {
        container_names(&h, cx) == ["web", "db"]
    });
}

/// What the CLI Tools page downloads, without the internet.
struct FakeReleases {
    checksum: &'static str,
    asked: std::sync::Mutex<Vec<String>>,
}

impl skie_podman::tools::Fetch for FakeReleases {
    fn text(&self, url: &str) -> skie_podman::Result<String> {
        self.asked.lock().unwrap().push(url.to_owned());
        Ok(if url.ends_with("/stable.txt") {
            "v1.38.0".to_owned()
        } else {
            self.checksum.to_owned()
        })
    }

    fn redirect(&self, url: &str) -> skie_podman::Result<String> {
        Err(skie_podman::Error::Invalid(format!("{url} is down")))
    }

    fn save(&self, _: &str, to: &std::path::Path) -> skie_podman::Result<()> {
        std::fs::write(to, "a program")?;
        Ok(())
    }
}

fn tools_page(
    cx: &mut TestAppContext,
    checksum: &'static str,
) -> (
    Harness,
    VisualTestContext,
    tempfile::TempDir,
    std::sync::Arc<FakeReleases>,
) {
    let fake = FakePodman::healthy();
    let (h, mut vcx) = open_skie(cx, &fake);
    let home = tempfile::tempdir().unwrap();
    let releases = std::sync::Arc::new(FakeReleases {
        checksum,
        asked: std::sync::Mutex::default(),
    });
    let fetch: std::sync::Arc<dyn skie_podman::tools::Fetch> =
        std::sync::Arc::<FakeReleases>::clone(&releases);
    let toolbox = skie_podman::tools::Toolbox::new(home.path().join("bin"), fetch);
    vcx.update(|_, cx| cx.set_global(crate::tools::ToolboxOverride(toolbox)));
    go(&h, &mut vcx, Route::Page(Page::Tools));
    wait_for_element(cx, &mut vcx, "tool-install-kubectl");
    (h, vcx, home, releases)
}

fn kubectl(h: &Harness, cx: &TestAppContext) -> skie_podman::tools::Seen {
    let tools = h.skie.read_with(cx, |s, _| s.tools.clone());
    tools.read_with(cx, |t, _| {
        t.seen(skie_podman::tools::Tool::Kubectl).unwrap().clone()
    })
}

const A_PROGRAM: &str = "d69ea8cda2433733c1ce02de65da8f48e6a3dbba6bb18876a2062908e54ef7cb";

#[gpui::test]
async fn a_tool_is_downloaded_checked_and_removed_again(cx: &mut TestAppContext) {
    let (h, mut vcx, home, releases) = tools_page(cx, A_PROGRAM);
    assert!(!kubectl(&h, cx).is_own());
    assert!(releases.asked.lock().unwrap().is_empty(), "nobody is asked");

    click(&mut vcx, "tool-install-kubectl");
    let tasks = finished_tasks(cx, &h);
    assert_eq!(tasks, [("Download kubectl".to_owned(), None)]);
    wait_until(cx, "Skie's own copy", |cx| kubectl(&h, cx).is_own());
    let files = || std::fs::read_dir(home.path().join("bin")).unwrap().count();
    assert_eq!(files(), 1);

    // Asking for the newest versions says what is known, and why the rest is not.
    click(&mut vcx, "tools-check");
    wait_until(cx, "the newest version", |cx| {
        kubectl(&h, cx).latest == Some(Ok("v1.38.0".to_owned()))
    });

    wait_for_element(cx, &mut vcx, "tool-remove-kubectl");
    click(&mut vcx, "tool-remove-kubectl");
    vcx.run_until_parked();
    assert_eq!(files(), 1, "one click only asks");
    click(&mut vcx, "tool-remove-kubectl");
    wait_until(cx, "it to be gone", |cx| !kubectl(&h, cx).is_own());
    assert_eq!(files(), 0);
}

#[gpui::test]
async fn a_tool_that_is_not_what_was_published_is_not_installed(cx: &mut TestAppContext) {
    let wrong = "0000000000000000000000000000000000000000000000000000000000000000";
    let (h, mut vcx, home, _) = tools_page(cx, wrong);
    click(&mut vcx, "tool-install-kubectl");
    let tasks = finished_tasks(cx, &h);
    let error = tasks.first().and_then(|(_, error)| error.clone()).unwrap();
    assert!(error.contains("does not match"), "{error}");
    assert_eq!(
        std::fs::read_dir(home.path().join("bin")).unwrap().count(),
        0
    );
    assert!(!kubectl(&h, cx).is_own());
}

#[gpui::test]
async fn a_network_s_dns_servers_can_be_changed(cx: &mut TestAppContext) {
    let fake = FakePodman::healthy();
    let networks = r#"[
        {"name":"podman","id":"1","driver":"bridge","dns_enabled":false},
        {"name":"app","id":"2","driver":"bridge","dns_enabled":true,"network_dns_servers":["1.1.1.1"]}
    ]"#;
    fake.route("GET", "/libpod/networks/json", 200, networks);
    fake.route("POST", "/libpod/networks/app/update", 204, "");
    let (h, mut vcx) = open_skie(cx, &fake);
    go(&h, &mut vcx, Route::Network("podman".into()));
    wait_for_element(cx, &mut vcx, "back-networks");
    assert!(vcx.debug_bounds("nd-dns").is_none(), "it has no DNS");

    go(&h, &mut vcx, Route::Network("app".into()));
    wait_for_element(cx, &mut vcx, "nd-dns");
    click(&mut vcx, "nd-dns");
    wait_for_element(cx, &mut vcx, "nd-dns-go");
    let type_in = |vcx: &mut VisualTestContext, text: &'static str| {
        h.skie.update_in(vcx, |s, window, cx| {
            let form = s.res.dns_form.clone().unwrap();
            let shown = form.read(cx).value().to_string();
            form.update(cx, |i, cx| i.set_value(text, window, cx));
            shown
        })
    };
    assert_eq!(type_in(&mut vcx, "dns.example"), "1.1.1.1");
    click(&mut vcx, "nd-dns-go");
    let error = h.engine.read_with(&vcx, |e, _| e.last_error.clone());
    assert!(error.is_some_and(|e| e.contains("dns.example")));

    type_in(&mut vcx, "1.1.1.1, 9.9.9.9");
    click(&mut vcx, "nd-dns-go");
    wait_until(cx, "the question to close", |cx| {
        h.skie.read_with(cx, |s, _| s.res.dns_form.is_none())
    });
    assert_eq!(
        fake.body_of("POST /libpod/networks/app/update").as_deref(),
        Some(r#"{"adddnsservers":["9.9.9.9"],"removednsservers":[]}"#)
    );
}
