use std::time::Duration;

use apitool_core::model::Request;
use apitool_core::runner::RunOptions;
use apitool_core::store::{State, Workspace};
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle};

use super::{click, click_id, open, settle};
use crate::window::ApiWindow;

/// A workspace holding just these requests, at the top: name and URL, and its tests.
fn requests(name: &str, made: &[(&str, String, &str)]) -> Workspace {
    let dir = std::env::temp_dir().join(format!("apitool-gpui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ws = Workspace::open(dir).unwrap();
    for (name, url, tests) in made {
        let path = ws.create_request(&ws.collections(), name).unwrap();
        let req = Request {
            url: url.clone(),
            tests: (*tests).to_owned(),
            ..Default::default()
        };
        ws.save_request(&path, &req).unwrap();
    }
    ws
}

/// The sidebar's ⋯ menu, then its Run all collections.
fn open_runner(handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    click("more", handle, cx);
    // Copy as, Export, a separator, Import…, Run all collections.
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(4usize, cx)
    })
    .unwrap();
    settle(handle, cx);
}

fn order(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Vec<(String, bool)> {
    view.read_with(cx, |v, _| {
        let view = v.wb.runner.as_ref().unwrap();
        (view.order.iter())
            .map(|(p, on)| (v.wb.ws.display_name(p), *on))
            .collect()
    })
}

fn row(name: &str, on: bool) -> (String, bool) {
    (name.to_owned(), on)
}

/// Clicks `button` and waits for the run it starts to end: the names of what it ran.
fn run(
    view: &Entity<ApiWindow>,
    button: &'static str,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) -> Vec<String> {
    let before = view.read_with(cx, |v, _| v.wb.next_run_id);
    click(button, handle, cx);
    for _ in 0..1500 {
        // Results are drawn in batches, a moment after they come.
        cx.executor().advance_clock(Duration::from_millis(250));
        settle(handle, cx);
        let names = view.read_with(cx, |v, _| {
            let run = v.wb.runner.as_ref()?.run.as_ref()?;
            (run.id >= before && !run.running())
                .then(|| run.items.iter().map(|i| i.name.clone()).collect::<Vec<_>>())
        });
        if let Some(names) = names {
            return names;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let why = view.read_with(cx, |v, _| {
        let r = v.wb.runner.as_ref().unwrap();
        let run = r
            .run
            .as_ref()
            .map(|run| (run.id, run.done, run.total, run.finished));
        format!("{before} {run:?} error={} status={}", r.error, v.wb.status)
    });
    panic!("the run didn't finish: {why}");
}

fn drag(from: usize, onto: usize, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.drag_to(("run-grip", from), ("run-row", onto), cx)
    })
    .unwrap();
    settle(handle, cx);
}

/// The runner runs what's ticked in the order dragged to, stops at the first failure
/// when asked, keeps its order for next time (until Reset) and exports what it ran.
#[gpui_kit::test]
fn the_runner_runs_the_ticked_requests_in_the_order_set(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let base = apitool_core::http::tests::echo_server();
    let ws = requests(
        "run-order",
        &[
            ("a", format!("{base}/a"), ""),
            ("b", format!("{base}/b"), ""),
            ("c", "http://127.0.0.1:1/c".into(), ""),
        ],
    );
    let (handle, view) = open(ws.clone(), cx);
    open_runner(handle, cx);
    click_id(("run-tick", 1usize), handle, cx);
    drag(0, 1, handle, cx);
    assert_eq!(
        order(&view, cx),
        [row("b", false), row("a", true), row("c", true)]
    );
    drag(2, 0, handle, cx);
    assert_eq!(
        order(&view, cx),
        [row("c", true), row("b", false), row("a", true)]
    );

    assert_eq!(
        run(&view, "run-start", handle, cx),
        ["c", "a"],
        "c fails to connect, a still runs"
    );
    assert_eq!(
        view.read_with(cx, |v, _| v
            .wb
            .runner
            .as_ref()
            .unwrap()
            .run
            .as_ref()
            .unwrap()
            .failed),
        1
    );
    click("run-bail", handle, cx);
    assert_eq!(run(&view, "run-start", handle, cx), ["c"]);

    click("run-export", handle, cx);
    let report = ws.root.with_extension("run.xml");
    let to = report.clone();
    cx.simulate_new_path_selection(move |_| Some(to));
    settle(handle, cx);
    let xml = std::fs::read_to_string(&report).unwrap();
    assert!(
        xml.contains(r#"<testsuite name="c #1" tests="1" failures="0" errors="1""#),
        "{xml}"
    );
    assert_eq!(xml.matches("<testsuite ").count(), 1, "{xml}");

    let kept = [row("c", true), row("b", false), row("a", true)];
    let saved: Vec<_> = view.read_with(cx, |v, _| {
        let ws = &v.wb.ws;
        let named =
            |(key, on): &(String, bool)| (ws.display_name(&ws.request_path(key).unwrap()), *on);
        v.wb.run_orders[""].iter().map(named).collect()
    });
    assert_eq!(saved, kept, "kept by key, which a rename leaves alone");
    click("runner-chip-close", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.runner.is_none()));
    open_runner(handle, cx);
    assert_eq!(order(&view, cx), kept, "kept for next time");
    click("run-reset", handle, cx);
    assert_eq!(
        order(&view, cx),
        [row("a", true), row("b", true), row("c", true)]
    );
    assert!(
        view.read_with(cx, |v, _| v.wb.run_orders.is_empty()),
        "the tree's order needs no entry"
    );
}

/// The runner's options as a user sets them: with Keep variable values off, what the
/// run's scripts set stays out of the environment, and on, it lands there; with Save
/// responses a result opens on what the server answered; Run again runs what the results
/// ran, though the ticks changed since. The options stay with the scope.
#[gpui_kit::test]
fn the_runner_options_keep_variables_save_responses_and_run_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let base = apitool_core::http::tests::echo_server();
    let set = |name: &str| format!(r#"pm.environment.set("last", "{name}");"#);
    let (first, second) = (set("first"), set("second"));
    let ws = requests(
        "run-options",
        &[
            ("first", format!("{base}/first"), first.as_str()),
            ("second", format!("{base}/second"), second.as_str()),
        ],
    );
    ws.save_env(Some("dev"), &[], &[]).unwrap();
    ws.save_state(&State {
        active_env: Some("dev".into()),
        ..Default::default()
    });
    let last = |ws: &Workspace| ws.env_vars(Some("dev")).unwrap().get("last").cloned();
    let (handle, view) = open(ws.clone(), cx);
    open_runner(handle, cx);
    click("run-keep-vars", handle, cx);
    click("run-save-responses", handle, cx);
    assert_eq!(run(&view, "run-start", handle, cx), ["first", "second"]);
    assert_eq!(last(&ws), None, "not kept");
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.vars.get("last").cloned()),
        None
    );

    let opened = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            window.try_find(("run-response", 1usize)).is_some()
        })
        .unwrap()
    };
    click_id(("run-result", 1usize), handle, cx);
    assert!(opened(cx), "what the server answered");
    let answer = view.read_with(cx, |v, _| {
        let run = v.wb.runner.as_ref().unwrap().run.as_ref().unwrap();
        run.items[1]
            .response
            .as_ref()
            .map(|r| r.body.clone())
            .unwrap_or_default()
    });
    assert!(answer.contains("GET /users/second HTTP/1.1"), "{answer}");
    click_id(("run-result", 1usize), handle, cx);
    assert!(!opened(cx));

    click_id(("run-tick", 0usize), handle, cx);
    assert_eq!(run(&view, "run-again", handle, cx), ["first", "second"]);
    assert_eq!(
        run(&view, "run-start", handle, cx),
        ["second"],
        "the ticks as they are now"
    );

    let want = RunOptions {
        keep_vars: false,
        save_responses: true,
        ..Default::default()
    };
    view.read_with(cx, |v, _| v.wb.save_state());
    assert_eq!(ws.load_state().run_options[""], want);
    click("runner-chip-close", handle, cx);
    open_runner(handle, cx);
    let options = view.read_with(cx, |v, _| v.wb.runner.as_ref().unwrap().options.clone());
    assert_eq!(options, want);

    click("run-keep-vars", handle, cx);
    assert_eq!(run(&view, "run-start", handle, cx), ["second"]);
    assert_eq!(last(&ws).as_deref(), Some("second"), "kept");
}
