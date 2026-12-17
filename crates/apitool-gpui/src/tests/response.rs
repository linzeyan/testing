use std::path::PathBuf;
use std::time::Duration;

use apitool_core::http::{Response, Sent};
use apitool_core::model::Example;
use apitool_core::script::TestResult;
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::response::{LARGE_BODY, MAX_HITS, Shown, into_view};
use apitool_core::workbench::tabs::RespTab;
use apitool_core::workbench::text::human_size;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, ElementId, Entity, RenderImage, TestAppContext, WindowHandle, px, size,
};

use super::{click, open, open_sized, paste_url, press, settle, show, type_into, workspace};
use crate::response::View;
use crate::window::ApiWindow;

type Handle = WindowHandle<Root>;

fn head(content_type: &str, body: impl Into<String>) -> Response {
    Response {
        status: 200,
        reason: "OK".into(),
        version: "HTTP/1.1".into(),
        elapsed: Duration::ZERO,
        headers: vec![("content-type".into(), content_type.into())],
        body: body.into(),
        truncated: false,
        sent: Default::default(),
        bytes: None,
    }
}

/// Puts `shown` up as the open request's response, as a send's answer would be.
fn show_shown(
    view: &Entity<ApiWindow>,
    shown: Shown<std::sync::Arc<RenderImage>>,
    handle: Handle,
    cx: &mut TestAppContext,
) {
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.wb.response = Some(shown);
            v.sync(window, cx);
            cx.notify();
        })
    })
    .unwrap();
    settle(handle, cx);
}

fn show_head(view: &Entity<ApiWindow>, head: Response, handle: Handle, cx: &mut TestAppContext) {
    let shown = Shown {
        result: Ok(into_view(head)),
        tests: Vec::new(),
        logs: Vec::new(),
        past: None,
    };
    show_shown(view, shown, handle, cx);
}

fn show_response(
    view: &Entity<ApiWindow>,
    content_type: &str,
    body: impl Into<String>,
    handle: Handle,
    cx: &mut TestAppContext,
) {
    show_head(view, head(content_type, body), handle, cx);
}

/// The request `users`, open in a window of its own.
fn opened(name: &str, url: &str, cx: &mut TestAppContext) -> (Handle, Entity<ApiWindow>, PathBuf) {
    let (ws, path) = workspace(name, url);
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    (handle, view, path)
}

fn label(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> Option<String> {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| {
        window
            .try_find(id)
            .and_then(|e| e.label().map(str::to_owned))
    })
    .unwrap()
}

fn exists(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

fn bounds(
    id: &'static str,
    handle: Handle,
    cx: &mut TestAppContext,
) -> gpui_kit::Bounds<gpui_kit::Pixels> {
    cx.update_window(handle.into(), |_, window, _| window.find(id).bounds())
        .unwrap()
}

fn click_on(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, cx| window.click(id, cx))
        .unwrap();
    settle(handle, cx);
}

/// The response's tab at `ix` of those shown.
fn resp_tab(ix: usize, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("resp-tabs").click(ix, cx)
    })
    .unwrap();
    settle(handle, cx);
}

fn input(text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| window.input(text, cx))
        .unwrap();
    settle(handle, cx);
}

/// Replaces what the focused field holds.
fn retype(text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.press("secondary-a", cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(handle, cx);
}

fn shown_view<T>(
    view: &Entity<ApiWindow>,
    cx: &mut TestAppContext,
    f: impl FnOnce(&View) -> T,
) -> T {
    view.read_with(cx, |v, _| f(crate::response::view(&v.wb).unwrap()))
}

/// What the body editor shows.
fn body(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> String {
    view.read_with(cx, |v, cx| v.response.read(cx).value().to_string())
}

fn wait(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
    done: impl Fn(&ApiWindow) -> bool,
) {
    for _ in 0..300 {
        settle(handle, cx);
        if view.read_with(cx, |v, _| done(v)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let failed = view.read_with(cx, |v, _| v.wb.failed.clone());
    panic!("timed out: {failed}");
}

fn send(view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) {
    let sent = view.read_with(cx, |v, _| v.wb.history.len());
    click("send", handle, cx);
    wait(view, handle, cx, |v| {
        v.wb.history.len() > sent && v.wb.pending.is_empty() && v.wb.response.is_some()
    });
}

/// Saves through the dialog Save… opened, to `file`.
fn save_to(file: &std::path::Path, handle: Handle, cx: &mut TestAppContext) {
    retype(&file.display().to_string(), handle, cx);
    press("enter", handle, cx);
}

fn dialog_path(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Option<String> {
    view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::SaveBody { path, .. }) => Some(path.clone()),
        _ => None,
    })
}

/// Raw shows the body as it came and Pretty indented; Wrap is kept for the next start;
/// Copy takes the body; Save… writes it as received, under the request's name.
#[gpui_kit::test]
fn response_body_switches_wraps_and_saves(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("resp-tools", "https://example.test/users", cx);
    let raw = r#"{"a":[1,2],"b":"x"}"#;
    show_response(&view, "application/json", raw, handle, cx);
    assert!(
        body(&view, cx).starts_with("{\n  \"a\": ["),
        "{}",
        body(&view, cx)
    );
    click("resp-raw", handle, cx);
    assert_eq!(body(&view, cx), raw);
    click("resp-pretty", handle, cx);
    assert!(body(&view, cx).starts_with("{\n"));

    click("resp-wrap", handle, cx);
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    assert!(ws.load_state().wrap_response, "kept for the next start");

    click("resp-copy", handle, cx);
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some(body(&view, cx).as_str()));

    click("resp-save", handle, cx);
    let path = dialog_path(&view, cx).expect("the save dialog is open");
    assert!(
        path.ends_with("users.json"),
        "named after the request: {path}"
    );
    let file = ws.root.join("body.json");
    save_to(&file, handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), raw, "as received");
}

/// ⌘F finds case-insensitively, counts the hits, and Enter and Shift+Enter step through
/// them, each selected and scrolled to; Escape closes the row and its marks.
#[gpui_kit::test]
fn find_in_response_counts_hits_and_scrolls_to_each(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("find", "https://example.test/users", cx);
    let text: String = (0..500)
        .map(|i| match i % 200 {
            7 => format!("NEEDLE {i}\n"),
            _ => "hay\n".into(),
        })
        .collect();
    show_response(&view, "text/plain", text.clone(), handle, cx);
    press("secondary-f", handle, cx);
    input("needle", handle, cx);
    assert_eq!(label("find-count", handle, cx).as_deref(), Some("1/3"));
    let selected = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, cx| {
            let r = v.response.read(cx);
            (text[r.selected_range()].to_owned(), r.scroll_offset().y)
        })
    };
    let (first, top) = selected(cx);
    assert_eq!(first, "NEEDLE");
    press("enter", handle, cx);
    assert_eq!(label("find-count", handle, cx).as_deref(), Some("2/3"));
    let at = view.read_with(cx, |v, cx| v.response.read(cx).selected_range().start);
    assert_eq!(at, text.find("NEEDLE 207").unwrap());
    let (_, down) = selected(cx);
    assert!(down < top, "scrolled down to it: {top:?} → {down:?}");
    press("shift-enter", handle, cx);
    assert_eq!(label("find-count", handle, cx).as_deref(), Some("1/3"));

    press("escape", handle, cx);
    assert!(!exists("find-count", handle, cx), "the row is closed");
    let (query, hits) = shown_view(&view, cx, |v| (v.find.query.clone(), v.find.hits.len()));
    assert!(query.is_empty() && hits == 0, "nothing left marked");

    // One letter in a big body: enough hits to step through, not millions of offsets.
    show_response(&view, "text/plain", "ab\n".repeat(2 * MAX_HITS), handle, cx);
    press("secondary-f", handle, cx);
    input("a", handle, cx);
    let most = format!("1/{MAX_HITS}+");
    assert_eq!(label("find-count", handle, cx), Some(most));
}

/// Aa, W and .* narrow the find to the case, whole words, or make it a pattern; a pattern
/// that matches nothing finds nothing, and a broken one says so.
#[gpui_kit::test]
fn find_can_match_case_whole_words_or_a_pattern(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("find-options", "https://example.test/users", cx);
    show_response(
        &view,
        "text/plain",
        "NEEDLE 7\nneedles 42\nhay 7\n",
        handle,
        cx,
    );
    click("resp-find", handle, cx);
    input("needle", handle, cx);
    let count = |cx: &mut TestAppContext| label("find-count", handle, cx);
    assert_eq!(count(cx).as_deref(), Some("1/2"));
    click("find-case", handle, cx);
    assert_eq!(count(cx).as_deref(), Some("1/1"), "only needles");
    click("find-case", handle, cx);
    click("find-word", handle, cx);
    assert_eq!(
        count(cx).as_deref(),
        Some("1/1"),
        "only NEEDLE: needles goes on"
    );
    click("find-word", handle, cx);
    click("find-regex", handle, cx);
    let find = view.read_with(cx, |v, _| v.resp.find.entity_id());
    type_into(find, "", handle, cx);
    retype(r"\d+", handle, cx);
    assert_eq!(count(cx).as_deref(), Some("1/3"));
    retype("z*", handle, cx);
    assert_eq!(
        count(cx).as_deref(),
        Some("0/0"),
        "matches of nothing aren't hits"
    );
    retype("(", handle, cx);
    assert_eq!(count(cx).as_deref(), Some("bad pattern"));
    click("find-regex", handle, cx);
    assert_eq!(count(cx).as_deref(), Some("0/0"), "as text, just a bracket");
}

/// The JSON filter shows what the path selects, as typed; Raw, Pretty, Save as example
/// and Save keep to the whole body; × brings it back; the path is kept to pick again.
#[gpui_kit::test]
fn a_json_filter_narrows_the_body_but_save_keeps_it_whole(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("json-filter", "https://example.test/users", cx);
    let whole = r#"{"items":[{"id":1},{"id":2}]}"#;
    show_response(&view, "application/json", whole, handle, cx);
    let hint = view.read_with(cx, |v, _| v.resp.hint);
    assert_eq!(hint, "Filter: $.items[*].id");
    let filter = view.read_with(cx, |v, _| v.resp.filter.entity_id());
    type_into(filter, "$.items", handle, cx);
    input("[*].id", handle, cx);
    let shown =
        |cx: &mut TestAppContext| shown_view(&view, cx, |v| (v.text.clone(), v.raw().to_owned()));
    assert_eq!(shown(cx), ("[\n  1,\n  2\n]".into(), whole.into()));
    assert_eq!(body(&view, cx), "[\n  1,\n  2\n]");
    click("resp-raw", handle, cx);
    assert_eq!(shown(cx), ("[\n  1,\n  2\n]".into(), whole.into()));
    click("resp-pretty", handle, cx);
    // An example is the response, not the view of it.
    click("resp-example", handle, cx);
    let examples = super::draft(&view, cx).examples;
    assert!(examples[0].body.contains("\"items\""), "{examples:?}");
    // Kept once typing is done, not every prefix of it.
    type_into(filter, "", handle, cx);
    press("enter", handle, cx);
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    assert_eq!(ws.load_state().recent_filters, ["$.items[*].id"]);
    click("filter-clear", handle, cx);
    let field = view.read_with(cx, |v, cx| v.resp.filter.read(cx).value().to_string());
    assert_eq!(field, "");
    assert!(
        body(&view, cx).starts_with("{\n  \"items\""),
        "{}",
        body(&view, cx)
    );
    click("filter-recent", handle, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(0usize, cx)
    })
    .unwrap();
    settle(handle, cx);
    assert_eq!(body(&view, cx), "[\n  1,\n  2\n]");
    let field = view.read_with(cx, |v, cx| v.resp.filter.read(cx).value().to_string());
    assert_eq!(field, "$.items[*].id", "the field says what's applied");
}

/// An XML body is filtered by XPath, the field right under Find; only over the body.
#[gpui_kit::test]
fn an_xml_body_is_filtered_by_xpath(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("xpath", "https://example.test/users", cx);
    let xml = r#"<list><item id="a"><n>1</n></item><item id="b"><n>2</n></item></list>"#;
    show_response(&view, "application/xml", xml, handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.resp.hint), "Filter: //item/@id");
    click("resp-find", handle, cx);
    let (find, filter) = (
        bounds("find-close", handle, cx),
        bounds("filter-field", handle, cx),
    );
    assert!(
        filter.top() - find.bottom() < px(12.),
        "{find:?} {filter:?}"
    );
    let field = view.read_with(cx, |v, _| v.resp.filter.entity_id());
    type_into(field, "//item[@id='b']", handle, cx);
    assert_eq!(body(&view, cx), "<item id=\"b\">\n  <n>2</n>\n</item>");
    assert_eq!(
        shown_view(&view, cx, |v| v.raw().to_owned()),
        xml,
        "Save writes it whole"
    );
    retype("//item[", handle, cx);
    let error = label("filter-error", handle, cx).unwrap_or_default();
    assert!(error.contains("isn't closed"), "{error}");
    resp_tab(1, handle, cx);
    assert!(
        !exists("filter-field", handle, cx),
        "only over the body it filters"
    );
}

fn cookie_head(headers: Vec<(String, String)>) -> Response {
    Response {
        headers,
        sent: Sent {
            url: "https://api.example.com/v1/users".into(),
            ..Default::default()
        },
        ..head("text/plain", "")
    }
}

/// Cookies lists what the Set-Cookie headers set, as the jar keeps them; a response
/// without any has no such tab, and the pane goes back to the body.
#[gpui_kit::test]
fn the_cookies_tab_lists_what_the_response_sets(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("resp-cookies", "https://example.test/users", cx);
    let cookie = |v: &str| ("set-cookie".to_owned(), v.to_owned());
    let headers = vec![
        cookie("sid=abc; Max-Age=3600; HttpOnly"),
        ("content-type".into(), "text/plain".into()),
        cookie(
            "theme=dark; Domain=example.com; Path=/; Expires=Wed, 21 Oct 2037 07:28:00 GMT; \
             Secure; SameSite=Lax",
        ),
        // Another site's: the jar turns it down, so it isn't listed as set.
        cookie("evil=1; Domain=other.org"),
    ];
    show_head(&view, cookie_head(headers), handle, cx);
    resp_tab(2, handle, cx);
    let cells: Vec<String> = (0..12usize)
        .filter_map(|i| label(("cookie-cell", i), handle, cx))
        .collect();
    for cell in [
        "sid",
        "abc",
        "api.example.com",
        "/v1",
        "HttpOnly",
        "example.com",
        "2037-10-21 07:28 UTC",
        "Secure, SameSite=Lax",
    ] {
        assert!(cells.iter().any(|c| c == cell), "no {cell} in {cells:?}");
    }
    assert!(!exists(("cookie", 2usize), handle, cx), "evil isn't set");
    show_head(&view, cookie_head(Vec::new()), handle, cx);
    assert!(!exists(("cookie", 0usize), handle, cx));
    let tab = view.read_with(cx, |v, _| v.wb.resp_tab);
    assert!(tab == RespTab::Body, "back on the body, not an empty table");
}

/// Failed (n) leaves only the failed tests, All (n) brings the rest back.
#[gpui_kit::test]
fn the_tests_tab_narrows_to_failures(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("tests-filter", "https://example.test/users", cx);
    let test = |name: &str, passed| TestResult {
        name: name.into(),
        passed,
        error: (!passed).then(|| "expected 1 to equal 2".into()),
    };
    let shown = Shown {
        result: Err("x".into()),
        tests: vec![
            test("status ok", true),
            test("has id", false),
            test("fast", true),
        ],
        logs: Vec::new(),
        past: None,
    };
    show_shown(&view, shown, handle, cx);
    resp_tab(1, handle, cx);
    let names = |cx: &mut TestAppContext| -> Vec<String> {
        (0..3usize)
            .filter_map(|i| label(("test", i), handle, cx))
            .collect()
    };
    assert_eq!(names(cx), ["status ok", "has id", "fast"]);
    click_on(("tests-only", 2usize), handle, cx);
    assert_eq!(names(cx), ["has id"]);
    click_on(("tests-only", 0usize), handle, cx);
    assert_eq!(names(cx).len(), 3);
}

/// The Tests tab is there before any test ran, and says how to add one.
#[gpui_kit::test]
fn the_tests_tab_says_how_to_add_a_test(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("no-tests", "https://example.test/users", cx);
    show_response(&view, "text/plain", "ok", handle, cx);
    resp_tab(2, handle, cx);
    let note = label("tests-none", handle, cx).unwrap_or_default();
    assert!(note.starts_with("No tests ran."), "{note}");
}

/// History lists the request's earlier responses, newest first, with their size; one
/// picked is shown, × forgets one, Clear all of them.
#[gpui_kit::test]
fn an_earlier_response_can_be_looked_back_at(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let url = apitool_core::http::tests::echo_server();
    let (handle, view, path) = opened("past", "http://127.0.0.1:1/unused", cx);
    let text = |cx: &mut TestAppContext| shown_view(&view, cx, |v| v.text.to_lowercase());
    for name in ["first", "second"] {
        paste_url(&view, &format!("{url}/{name}"), handle, cx);
        send(&view, handle, cx);
        assert!(text(cx).starts_with(&format!("get /users/{name} ")));
    }
    assert_eq!(
        label("resp-past", handle, cx).as_deref(),
        Some("History: just now")
    );
    click("resp-past", handle, cx);
    let rows: Vec<String> = (0..2usize)
        .filter_map(|i| label(("past-pick", i), handle, cx))
        .collect();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter().all(|r| r.contains(" B  ·  just now")),
        "{rows:?}"
    );
    // Newest first: the second is the first send.
    click_on(("past-pick", 1usize), handle, cx);
    assert!(text(cx).starts_with("get /users/first "), "{}", text(cx));
    assert!(
        body(&view, cx)
            .to_lowercase()
            .starts_with("get /users/first ")
    );
    click("resp-past", handle, cx);
    click_on(("past-delete", 1usize), handle, cx);
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    assert_eq!(ws.responses(&path).len(), 1);
    assert!(text(cx).starts_with("get /users/first "), "still shown");
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.response.as_ref().unwrap().past),
        None
    );
    assert_eq!(label("resp-past", handle, cx).as_deref(), Some("History"));
    click("past-clear", handle, cx);
    assert!(ws.responses(&path).is_empty());
    assert!(!exists("resp-past", handle, cx));
}

/// With response history off, a send shows its response and status but keeps none, and
/// there's no History to look back at.
#[gpui_kit::test]
fn with_response_history_off_a_send_keeps_no_response(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let url = apitool_core::http::tests::echo_server();
    let (handle, view, path) = opened("forget", &url, cx);
    view.update(cx, |v, _| v.wb.forget_responses = true);
    send(&view, handle, cx);
    let (status, kept) = view.read_with(cx, |v, _| {
        (
            v.wb.statuses.get(&path).copied(),
            v.wb.ws.responses(&path).len(),
        )
    });
    assert_eq!((status, kept), (Some(200), 0));
    assert!(exists("resp-status", handle, cx));
    assert!(!exists("resp-past", handle, cx));
}

/// Save as example writes the example on top of the saved request: an unsaved URL edit
/// stays a draft.
#[gpui_kit::test]
fn saving_an_example_keeps_unsaved_edits_out_of_the_file(cx: &mut TestAppContext) {
    let (handle, view, path) = opened("example", "https://example.test/users", cx);
    paste_url(&view, "http://x/unsaved", handle, cx);
    show_response(&view, "application/json", r#"{"id":1}"#, handle, cx);
    click("resp-example", handle, cx);
    let on_disk = view.read_with(cx, |v, _| v.wb.ws.load_request(&path).unwrap());
    assert_eq!(on_disk.url, "https://example.test/users");
    assert_eq!(
        on_disk.examples,
        [Example {
            name: "200 OK".into(),
            status: 200,
            content_type: "application/json".into(),
            body: "{\n  \"id\": 1\n}".into(),
        }]
    );
    let (dirty, examples) = view.read_with(cx, |v, _| {
        let open = v.wb.open.as_ref().unwrap();
        (open.dirty(), open.draft.examples.len())
    });
    assert!(dirty && examples == 1);
}

/// Stacked, the request gets most of the height; the response folds to a bar that still
/// says how the last send went, stays folded after a restart, and ⌘J unfolds it.
#[gpui_kit::test]
fn the_response_folds_to_a_bar_that_keeps_the_status(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let url = apitool_core::http::tests::echo_server();
    let (handle, view, _) = opened("fold-response", &url, cx);
    view.update(cx, |v, _| v.wb.side_by_side = false);
    send(&view, handle, cx);
    let top = bounds("response-pane", handle, cx).top();
    assert!(top > px(800. * 0.55), "the response starts at {top:?}");
    click("resp-hide", handle, cx);
    assert!(!exists("response-pane", handle, cx), "folded away");
    assert_eq!(label("resp-status", handle, cx).as_deref(), Some("200 OK"));
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    assert!(ws.load_state().hide_response, "and stays folded");
    press("secondary-j", handle, cx);
    assert!(!view.read_with(cx, |v, _| v.wb.hide_response));
    assert!(exists("response-pane", handle, cx));
}

/// Side by side is the default in a wide window and Ctrl+Alt+V stacks them, kept for the
/// next start; a narrow window stacks them whatever was picked.
#[gpui_kit::test]
fn side_by_side_puts_the_response_beside_the_request_and_is_kept(cx: &mut TestAppContext) {
    let (ws, path) = workspace("sidebyside", "https://example.test/users");
    let (handle, view) = open_sized(ws, size(px(1600.), px(900.)), cx);
    show(&view, path, handle, cx);
    let rects = |cx: &mut TestAppContext| {
        (
            bounds("request-pane", handle, cx),
            bounds("response-pane", handle, cx),
        )
    };
    let (p, r) = rects(cx);
    assert!(
        r.left() >= p.right() && r.top() <= p.top() + px(1.),
        "beside: {p:?} {r:?}"
    );
    assert!(
        exists("resp-empty", handle, cx),
        "until a send, the pane says how"
    );
    press("secondary-alt-v", handle, cx);
    let (p, r) = rects(cx);
    assert!(r.top() >= p.bottom(), "stacked: {p:?} {r:?}");
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    assert!(ws.load_state().stacked, "kept for the next start");
    press("secondary-alt-v", handle, cx);
    cx.simulate_window_resize(handle.into(), size(px(1100.), px(800.)));
    settle(handle, cx);
    let (p, r) = rects(cx);
    assert!(view.read_with(cx, |v, _| v.wb.side_by_side));
    assert!(r.top() >= p.bottom(), "narrow: stacked {p:?} {r:?}");
}

fn picture_head(content_type: &str, bytes: Vec<u8>) -> Response {
    Response {
        bytes: Some(bytes),
        ..head(content_type, "")
    }
}

/// An image response shows as one, and Save… writes the very bytes that came: read as
/// text, they'd be mangled for good.
#[gpui_kit::test]
fn an_image_response_is_previewed_and_saved_byte_for_byte(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("image", "https://example.test/users", cx);
    let img = image::RgbaImage::from_fn(120, 80, |x, y| {
        image::Rgba([(x * 2) as u8, (y * 3) as u8, 160, 255])
    });
    let encoded = |format| {
        let mut bytes = Vec::new();
        (img.write_to(&mut std::io::Cursor::new(&mut bytes), format)).unwrap();
        bytes
    };
    let png = encoded(image::ImageFormat::Png);
    show_head(&view, picture_head("image/png", png.clone()), handle, cx);
    assert_eq!(
        label("picture-size", handle, cx).as_deref(),
        Some("120 × 80")
    );
    assert_eq!(
        label("resp-size", handle, cx),
        Some(human_size(png.len())),
        "the bytes'"
    );
    for gone in ["resp-copy", "resp-example", "resp-wrap"] {
        assert!(!exists(gone, handle, cx), "{gone}: no text to work on");
    }
    click("resp-save", handle, cx);
    let path = dialog_path(&view, cx).expect("the save dialog is open");
    assert!(path.ends_with("users.png"), "named for its type: {path}");
    let file = view.read_with(cx, |v, _| v.wb.ws.root.join("body.png"));
    save_to(&file, handle, cx);
    assert_eq!(std::fs::read(&file).unwrap(), png);

    for format in [image::ImageFormat::WebP, image::ImageFormat::Gif] {
        show_head(
            &view,
            picture_head("image/png", encoded(format)),
            handle,
            cx,
        );
        assert_eq!(
            label("picture-size", handle, cx).as_deref(),
            Some("120 × 80")
        );
    }

    // Not a picture it reads: its size, and a button to keep it.
    show_head(
        &view,
        picture_head("application/zip", b"PK\x03\x04\xff\xff".to_vec()),
        handle,
        cx,
    );
    let note = label("picture-error", handle, cx).unwrap_or_default();
    assert!(note.starts_with("6 B of binary data"), "{note}");
    assert!(!exists("resp-open", handle, cx));
    click("resp-save-binary", handle, cx);
    assert!(dialog_path(&view, cx).is_some());
}

/// An SVG opens drawn, as Postman's Preview; Raw shows its XML with the text tools, and
/// Preview comes back to the picture.
#[gpui_kit::test]
fn an_svg_response_opens_as_a_picture_and_switches_to_its_text(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("logo", "https://example.test/users", cx);
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><rect width="10" height="10"/></svg>"#;
    show_response(&view, "image/svg+xml", svg, handle, cx);
    assert_eq!(
        label("picture-size", handle, cx).as_deref(),
        Some("120 × 80")
    );
    for gone in ["resp-wrap", "resp-find"] {
        assert!(!exists(gone, handle, cx), "{gone}");
    }
    click("resp-raw", handle, cx);
    assert!(!exists("picture-size", handle, cx));
    assert!(body(&view, cx).contains("<rect"));
    assert!(exists("resp-find", handle, cx));
    click("resp-preview", handle, cx);
    assert_eq!(
        label("picture-size", handle, cx).as_deref(),
        Some("120 × 80")
    );
}

/// A PDF of `pages` 200 × 100 pt pages, each filled with its colour ("r g b").
pub(super) fn pdf_of(pages: &[&str]) -> Vec<u8> {
    let n = pages.len();
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", 3 + 2 * i)).collect();
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
    ];
    for (i, rgb) in pages.iter().enumerate() {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents {} 0 R >>",
            4 + 2 * i
        ));
        let content = format!("{rgb} rg 0 0 200 100 re f");
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for o in offsets {
        pdf.extend(format!("{o:010} 00000 n \n").bytes());
    }
    let trailer = format!("trailer\n<< /Size {} /Root 1 0 R >>\n", objects.len() + 1);
    pdf.extend(format!("{trailer}startxref\n{xref}\n%%EOF\n").bytes());
    pdf
}

/// A PDF response shows its first page, and the arrows turn the pages.
#[gpui_kit::test]
fn a_pdf_response_is_previewed_page_by_page(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("pages", "https://example.test/users", cx);
    let pdf = pdf_of(&["1 0 0", "0 0 1", "0 1 0"]);
    show_head(&view, picture_head("application/pdf", pdf), handle, cx);
    let page = |cx: &mut TestAppContext| label("page-label", handle, cx);
    assert_eq!(
        label("picture-size", handle, cx).as_deref(),
        Some("200 × 100")
    );
    assert_eq!(page(cx).as_deref(), Some("Page 1 of 3"));
    click("page-next", handle, cx);
    assert_eq!(page(cx).as_deref(), Some("Page 2 of 3"));
    click("page-prev", handle, cx);
    assert_eq!(page(cx).as_deref(), Some("Page 1 of 3"));
    assert!(
        exists("resp-open", handle, cx),
        "the system's viewer is a click away"
    );
}

/// Raw picked for JSON is how the next JSON response opens, also one picked from
/// History; Pretty picked undoes it.
#[gpui_kit::test]
fn raw_sticks_to_the_content_type_it_was_chosen_for(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let url = apitool_core::http::tests::json_server(r#"{"a":1}"#.into());
    let (handle, view, _) = opened("raw-pref", &url, cx);
    let pretty = |cx: &mut TestAppContext| shown_view(&view, cx, |v| v.pretty);
    send(&view, handle, cx);
    assert!(pretty(cx), "JSON opens pretty at first");
    click("resp-raw", handle, cx);
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    assert_eq!(ws.load_state().raw_types, ["application/json"]);
    send(&view, handle, cx);
    assert!(!pretty(cx), "the next JSON response opens raw");
    click("resp-pretty", handle, cx);
    send(&view, handle, cx);
    assert!(pretty(cx));
    assert!(ws.load_state().raw_types.is_empty());
    click("resp-raw", handle, cx);
    click("resp-past", handle, cx);
    click_on(("past-pick", 0usize), handle, cx);
    let past = view.read_with(cx, |v, _| v.wb.response.as_ref().unwrap().past);
    assert!(past.is_some(), "a past response is shown");
    assert!(!pretty(cx));
}

/// Resending to watch a header is common: the tab being read stays. One the next
/// response lacks falls back to the body with the body's tools.
#[gpui_kit::test]
fn the_response_tab_is_kept_across_sends_and_falls_back_whole(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let long = "k".repeat(400);
    let head_text = format!("200 OK\r\nset-cookie: a=1\r\nx-token: {long}");
    let addr = apitool_core::http::tests::serve(move |_| (head_text.clone(), "{}".into()));
    let (handle, view, _) = opened("resp-tab", &format!("http://{addr}/"), cx);
    send(&view, handle, cx);
    resp_tab(1, handle, cx);
    let at = shown_view(&view, cx, |v| {
        v.head
            .headers
            .iter()
            .position(|(k, _)| k == "x-token")
            .unwrap()
    });
    let right = cx
        .update_window(handle.into(), |_, window, _| {
            window.find(("header", at)).bounds().right()
        })
        .unwrap();
    assert!(right <= px(1200.), "the header value runs off to {right:?}");
    send(&view, handle, cx);
    let tab = view.read_with(cx, |v, _| v.wb.resp_tab);
    assert!(tab == RespTab::Headers, "still reading the headers");
    resp_tab(2, handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.resp_tab == RespTab::Cookies));
    show_response(&view, "application/json", "{}", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.resp_tab == RespTab::Body));
    assert!(exists("resp-find", handle, cx), "with the body's tools");
}

/// Resending is mostly to watch one part of the body change: the filter and the find
/// that pick it out stay on the new response, in their fields too.
#[gpui_kit::test]
fn a_resend_keeps_the_filter_and_the_find(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let whole = r#"{"items":[{"id":1},{"id":2}]}"#;
    let addr = apitool_core::http::tests::serve(move |_| {
        (
            "200 OK\r\ncontent-type: application/json".into(),
            whole.into(),
        )
    });
    let (handle, view, _) = opened("resend-filter", &format!("http://{addr}/"), cx);
    send(&view, handle, cx);
    let filter = view.read_with(cx, |v, _| v.resp.filter.entity_id());
    type_into(filter, "$.items[*].id", handle, cx);
    click("resp-find", handle, cx);
    input("2", handle, cx);
    send(&view, handle, cx);
    let (text, raw, open, query) = shown_view(&view, cx, |v| {
        (
            v.text.clone(),
            v.raw().to_owned(),
            v.find.open,
            v.find.query.clone(),
        )
    });
    assert_eq!((text.as_str(), raw.as_str()), ("[\n  1,\n  2\n]", whole));
    assert_eq!((open, query.as_str()), (true, "2"));
    let fields = view.read_with(cx, |v, cx| {
        (
            v.resp.filter.read(cx).value().to_string(),
            v.resp.find.read(cx).value().to_string(),
        )
    });
    assert_eq!(fields, ("$.items[*].id".into(), "2".into()));
    assert_eq!(label("find-count", handle, cx).as_deref(), Some("1/1"));
}

/// A body past 5 MB waits for Show anyway, with no tools to run over it yet, but Save to
/// file is there at once.
#[gpui_kit::test]
fn a_huge_body_waits_to_be_shown_but_saves_at_once(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("huge", "https://example.test/users", cx);
    let whole = format!(r#"{{"blob": "{}"}}"#, "x".repeat(LARGE_BODY));
    show_response(&view, "application/json", whole.clone(), handle, cx);
    let note = label("resp-held", handle, cx).unwrap_or_default();
    assert!(note.starts_with("This body is 5.0 MB"), "{note}");
    for gone in ["resp-pretty", "resp-wrap", "resp-find", "filter-field"] {
        assert!(!exists(gone, handle, cx), "{gone} waits for the body");
    }
    click("resp-save-held", handle, cx);
    assert!(dialog_path(&view, cx).is_some());
    press("escape", handle, cx);
    click("resp-reveal", handle, cx);
    assert!(exists("resp-pretty", handle, cx) && exists("filter-field", handle, cx));
    let (pretty, starts, raw) = shown_view(&view, cx, |v| {
        (v.pretty, v.text.starts_with("{\n"), v.raw() == whole)
    });
    assert!(pretty && starts && raw);
}

/// Hovering the status says what it means, the time where it went, the size what the
/// headers and the body took.
#[gpui_kit::test]
fn hovering_the_status_time_and_size_says_more(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("hover", "https://example.test/users", cx);
    let timed = Response {
        elapsed: Duration::from_millis(50),
        sent: Sent {
            method: "GET".into(),
            waited: Some(Duration::from_millis(30)),
            connect: Some(Duration::from_millis(10)),
            ..Default::default()
        },
        ..head("text/plain", "hello")
    };
    show_head(&view, timed, handle, cx);
    let hover = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| window.hover(id, cx))
            .unwrap();
        cx.executor().advance_clock(Duration::from_secs(2));
        settle(handle, cx);
        label("tooltip", handle, cx).unwrap_or_default()
    };
    let status = hover("resp-status", cx);
    assert_eq!(status, "OK: the request succeeded.");
    let time = hover("resp-time", cx);
    assert!(
        time.contains("Waiting (TTFB) 20 ms") && time.contains("Download 20 ms"),
        "{time}"
    );
    let sizes = hover("resp-size", cx);
    assert!(
        sizes.starts_with("Headers ") && sizes.contains("\nBody 5 B"),
        "{sizes}"
    );
}
