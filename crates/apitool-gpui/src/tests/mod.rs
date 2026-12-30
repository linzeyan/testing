use std::path::PathBuf;
use std::time::Duration;

use apitool_core::store::Workspace;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, px, size};

use crate::window::ApiWindow;

mod auth;
mod body;
mod capture;
mod graphql;
mod req_tabs;
mod response;
mod stream;
mod stress;
mod tabs;
mod tree;
mod vars;

/// A workspace of its own with one request, `users`, going to `url`.
pub(crate) fn workspace(name: &str, url: &str) -> (Workspace, PathBuf) {
    let dir = std::env::temp_dir().join(format!("apitool-gpui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ws = Workspace::open(dir).unwrap();
    let path = ws.create_request(&ws.collections(), "users").unwrap();
    let mut req = ws.load_request(&path).unwrap();
    req.url = url.into();
    ws.save_request(&path, &req).unwrap();
    (ws, path)
}

pub(crate) fn open(
    ws: Workspace,
    cx: &mut TestAppContext,
) -> (WindowHandle<Root>, Entity<ApiWindow>) {
    open_sized(ws, size(px(1200.), px(800.)), cx)
}

pub(crate) fn open_sized(
    ws: Workspace,
    window_size: gpui_kit::Size<gpui_kit::Pixels>,
    cx: &mut TestAppContext,
) -> (WindowHandle<Root>, Entity<ApiWindow>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::window::bind(cx);
    });
    let mut view = None;
    let handle = cx.open_window(window_size, |window, cx| {
        crate::theme::apply(window, cx);
        let v = cx.new(|cx| ApiWindow::new(ws, window, cx));
        view = Some(v.clone());
        Root::new(v, window, cx)
    });
    cx.update_window(handle.into(), |_, window, _| window.activate_window())
        .unwrap();
    settle(handle, cx);
    (handle, view.unwrap())
}

pub(crate) fn settle(handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.update_window(handle.into(), |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
}

/// Clicking a request in the list opens it in a tab, its URL in the bar: the first
/// thing anyone does in the window.
#[gpui_kit::test]
fn clicking_a_request_opens_it_with_its_url(cx: &mut TestAppContext) {
    let (ws, path) = workspace("open", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("row", 0usize), cx)
    })
    .unwrap();
    settle(handle, cx);
    let (open, tabs, url) = view.read_with(cx, |v, cx| {
        let open = v.wb.open.as_ref().map(|o| o.path.clone());
        let tabs: Vec<_> = v.wb.tabs.iter().map(|t| t.path.clone()).collect();
        (open, tabs, v.url.read(cx).value().to_string())
    });
    assert_eq!(open.as_ref(), Some(&path));
    assert_eq!(tabs, [path]);
    assert_eq!(url, "https://example.test/users");
}

/// Send goes out with the URL as typed in the bar, and the answer's status and body
/// show under it.
#[gpui_kit::test]
fn send_shows_the_status_and_the_body(cx: &mut TestAppContext) {
    // The answer comes from the workbench's tokio thread, as in the app.
    cx.executor().allow_parking();
    let server = apitool_core::http::tests::json_server(r#"{"id":1}"#.into());
    let (ws, path) = workspace("send", "http://127.0.0.1:1/unused");
    let (handle, view) = open(ws, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| v.open(path, window, cx))
    })
    .unwrap();
    settle(handle, cx);
    let url = view.read_with(cx, |v, _| v.url.entity_id());
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", url), cx);
        window.press("secondary-a", cx);
        window.input(&server, cx);
    })
    .unwrap();
    settle(handle, cx);
    cx.update_window(handle.into(), |_, window, cx| window.click("send", cx))
        .unwrap();
    let mut status = None;
    for _ in 0..300 {
        settle(handle, cx);
        status = view.read_with(cx, |v, _| {
            let view = v.wb.response.as_ref()?.result.as_ref().ok()?;
            Some(view.head.status)
        });
        if status.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let failed = view.read_with(cx, |v, _| v.wb.failed.clone());
    assert_eq!(status, Some(200), "{failed}");
    let body = view.read_with(cx, |v, cx| v.response.read(cx).value().to_string());
    assert!(body.contains("\"id\": 1"), "{body}");
}

pub(crate) fn show(
    view: &Entity<ApiWindow>,
    path: PathBuf,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| v.open(path, window, cx))
    })
    .unwrap();
    settle(handle, cx);
}

/// Replaces the URL bar's text the way a paste does.
pub(crate) fn paste_url(
    view: &Entity<ApiWindow>,
    text: &str,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    let url = view.read_with(cx, |v, _| v.url.entity_id());
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", url), cx);
        window.press("secondary-a", cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(handle, cx);
}

pub(crate) fn press(key: &str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| window.press(key, cx))
        .unwrap();
    settle(handle, cx);
}

/// The window as it is on Windows and Linux: without the system's title bar.
pub(crate) fn hide_title_bar(
    view: &Entity<ApiWindow>,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    let tiling = gpui_kit::Tiling::tiled();
    cx.simulate_window_decorations_change(handle.into(), gpui_kit::Decorations::Client { tiling });
    view.update(cx, |v, cx| {
        v.chrome.frameless = Some(true);
        cx.notify();
    });
    settle(handle, cx);
}

pub(crate) fn click(id: &'static str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| window.click(id, cx))
        .unwrap();
    settle(handle, cx);
}

pub(crate) fn saved_url(
    view: &Entity<ApiWindow>,
    path: &std::path::Path,
    cx: &mut TestAppContext,
) -> String {
    view.read_with(cx, |v, _| v.wb.ws.load_request(path).unwrap().url)
}

/// Cmd+S from the URL bar writes the edit to disk and the tab stops showing it as unsaved.
#[gpui_kit::test]
fn save_shortcut_writes_the_url_as_typed(cx: &mut TestAppContext) {
    let (ws, path) = workspace("save", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    paste_url(&view, "https://example.test/people", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.tab_dirty(0)));
    press("secondary-s", handle, cx);
    assert_eq!(saved_url(&view, &path, cx), "https://example.test/people");
    assert!(!view.read_with(cx, |v, _| v.wb.tab_dirty(0)));
}

/// Closing a tab with unsaved edits asks first: Escape keeps the tab and the edit,
/// Discard closes it and leaves the file as it was.
#[gpui_kit::test]
fn closing_an_edited_tab_asks_first(cx: &mut TestAppContext) {
    let (ws, path) = workspace("close", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    paste_url(&view, "https://example.test/people", handle, cx);
    press("secondary-w", handle, cx);
    let asking = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.dialog.is_some());
    assert!(asking(cx));
    press("escape", handle, cx);
    assert!(!asking(cx));
    let tabs = view.read_with(cx, |v, _| v.wb.tabs.len());
    assert_eq!(tabs, 1);
    let url = view.read_with(cx, |v, cx| v.url.read(cx).value().to_string());
    assert_eq!(url, "https://example.test/people");

    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("close-tab", 0usize), cx)
    })
    .unwrap();
    settle(handle, cx);
    assert!(asking(cx));
    click("unsaved-discard", handle, cx);
    let (tabs, open) = view.read_with(cx, |v, _| (v.wb.tabs.len(), v.wb.open.is_some()));
    assert_eq!((tabs, open), (0, false));
    assert_eq!(saved_url(&view, &path, cx), "https://example.test/users");
}

/// A pasted curl command becomes the request: its method, and its URL in the bar.
#[gpui_kit::test]
fn pasting_curl_imports_it(cx: &mut TestAppContext) {
    let (ws, path) = workspace("curl", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    paste_url(
        &view,
        "curl -X DELETE 'https://example.test/users/7'",
        handle,
        cx,
    );
    let (method, url) = view.read_with(cx, |v, cx| {
        let d = &v.wb.open.as_ref().unwrap().draft;
        (d.method.clone(), v.url.read(cx).value().to_string())
    });
    assert_eq!(
        (method.as_str(), url.as_str()),
        ("DELETE", "https://example.test/users/7")
    );
}

/// Cmd+Enter sends wherever the focus is, as in egui; Enter sends from the URL bar.
#[gpui_kit::test]
fn cmd_enter_and_enter_send(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    let addr = apitool_core::http::tests::serve(move |_| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ("200 OK".into(), "{}".into())
    });
    let server = format!("http://{addr}/users");
    let (ws, path) = workspace("keys", "http://127.0.0.1:1/unused");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    paste_url(&view, &server, handle, cx);
    let url = view.read_with(cx, |v, _| v.url.entity_id());
    for (n, key) in ["secondary-enter", "enter"].into_iter().enumerate() {
        view.update(cx, |v, _| v.wb.response = None);
        cx.update_window(handle.into(), |_, window, cx| match key {
            "enter" => window.click(("input", url), cx),
            _ => {
                let focus = view.read(cx).focus.clone();
                window.focus(&focus, cx);
            }
        })
        .unwrap();
        press(key, handle, cx);
        let mut status = None;
        for _ in 0..300 {
            settle(handle, cx);
            status = view.read_with(cx, |v, _| {
                Some(v.wb.response.as_ref()?.result.as_ref().ok()?.head.status)
            });
            if status.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(status, Some(200), "{key}");
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            n + 1,
            "{key}"
        );
    }
}

pub(crate) fn type_into(
    input: gpui_kit::EntityId,
    text: &str,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", input), cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(handle, cx);
}

/// Cmd+N asks for a name, then the new request opens in a tab, beside the open one.
#[gpui_kit::test]
fn new_request_asks_its_name_and_opens_beside_the_open_one(cx: &mut TestAppContext) {
    let (ws, _) = workspace("new", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let inner = ws.create_request(&api, "health").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, inner, handle, cx);
    press("secondary-n", handle, cx);
    let asked = view.read_with(cx, |v, _| v.wb.dialog.is_some());
    assert!(asked);
    cx.update_window(handle.into(), |_, window, cx| window.input("orders", cx))
        .unwrap();
    settle(handle, cx);
    press("enter", handle, cx);
    let (dialog, open, name, tabs) = view.read_with(cx, |v, _| {
        let open = v.wb.open.as_ref().map(|o| o.path.clone()).unwrap();
        let name = v.wb.name_of(&open);
        (v.wb.dialog.is_some(), open, name, v.wb.tabs.len())
    });
    assert!(!dialog);
    assert_eq!(name, "orders");
    assert_eq!(open.parent(), Some(api.as_path()));
    // The clean preview tab "health" was in gives way to it.
    assert_eq!(tabs, 1);
}

/// Escape leaves the name dialog and makes nothing.
#[gpui_kit::test]
fn escape_cancels_a_new_request(cx: &mut TestAppContext) {
    let (ws, _) = workspace("cancel", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    press("secondary-n", handle, cx);
    cx.update_window(handle.into(), |_, window, cx| window.input("orders", cx))
        .unwrap();
    settle(handle, cx);
    press("escape", handle, cx);
    let (dialog, requests) = view.read_with(cx, |v, _| (v.wb.dialog.is_some(), v.wb.names.len()));
    assert_eq!((dialog, requests), (false, 1));
}

/// The collection button makes a top-level folder under the name typed.
#[gpui_kit::test]
fn new_collection_button_makes_a_top_level_folder(cx: &mut TestAppContext) {
    let (ws, _) = workspace("collection", "https://example.test/users");
    let top = ws.collections();
    let (handle, view) = open(ws, cx);
    click("new-collection", handle, cx);
    cx.update_window(handle.into(), |_, window, cx| window.input("billing", cx))
        .unwrap();
    settle(handle, cx);
    click("name-submit", handle, cx);
    let made = view.read_with(cx, |v, _| v.wb.ws.exists(&top.join("billing")));
    assert!(made);
    let rows = view.read_with(cx, |v, cx| {
        let tree = v.tree.read(cx);
        (0..)
            .map_while(|i| tree.entry(i).map(|e| e.item().label.to_string()))
            .collect::<Vec<_>>()
    });
    assert!(rows.contains(&"billing".to_owned()), "{rows:?}");
}

/// Typing in the filter leaves only the requests whose names match, their folders open.
#[gpui_kit::test]
fn filter_narrows_the_tree(cx: &mut TestAppContext) {
    let (ws, _) = workspace("filter", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    ws.create_request(&api, "orders").unwrap();
    let (handle, view) = open(ws, cx);
    let filter = view.read_with(cx, |v, _| v.filter.entity_id());
    type_into(filter, "ORD", handle, cx);
    let rows = view.read_with(cx, |v, cx| {
        let tree = v.tree.read(cx);
        (0..)
            .map_while(|i| tree.entry(i).map(|e| e.item().label.to_string()))
            .collect::<Vec<_>>()
    });
    assert_eq!(rows, ["api", "orders"]);
}

/// Picking GraphQL from the method menu makes the body a query, as egui's picker does.
#[gpui_kit::test]
fn picking_graphql_makes_the_body_a_query(cx: &mut TestAppContext) {
    let (ws, path) = workspace("method", "https://example.test/graphql");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    click("method", handle, cx);
    let graphql = apitool_core::model::METHODS
        .iter()
        .position(|m| *m == "GRAPHQL")
        .unwrap();
    // The separator above GraphQL is a row of the menu too.
    cx.update_window(handle.into(), |_, window, cx| window.click(graphql + 1, cx))
        .unwrap();
    settle(handle, cx);
    let (method, query) = view.read_with(cx, |v, _| {
        let d = &v.wb.open.as_ref().unwrap().draft;
        let query = matches!(d.body, apitool_core::model::Body::GraphQL { .. });
        (d.method.clone(), query)
    });
    assert_eq!((method.as_str(), query), ("GRAPHQL", true));
}

pub(crate) fn draft(
    view: &Entity<ApiWindow>,
    cx: &mut TestAppContext,
) -> apitool_core::model::Request {
    view.read_with(cx, |v, _| v.wb.open.as_ref().unwrap().draft.clone())
}

/// Typing a key and a value into the blank row of Params makes a query parameter, and the
/// URL takes it, as in Postman; unticking it takes it out of the URL again.
#[gpui_kit::test]
fn a_param_typed_in_the_table_goes_into_the_url(cx: &mut TestAppContext) {
    let (ws, path) = workspace("params", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let key = view.read_with(cx, |v, cx| v.params.read(cx).field(None, 0));
    type_into(key, "page", handle, cx);
    let value = view.read_with(cx, |v, cx| v.params.read(cx).field(Some(0), 1));
    type_into(value, "2", handle, cx);
    let url = view.read_with(cx, |v, cx| v.url.read(cx).value().to_string());
    assert_eq!(url, "https://example.test/users?page=2");
    assert_eq!(draft(&view, cx).params[0].key, "page");
    cx.update_window(handle.into(), |_, window, cx| {
        window.click((gpui_kit::SharedString::from("params-on"), 0usize), cx)
    })
    .unwrap();
    settle(handle, cx);
    let url = view.read_with(cx, |v, cx| v.url.read(cx).value().to_string());
    assert_eq!(url, "https://example.test/users");
    assert!(!draft(&view, cx).params[0].enabled);
}

/// A query typed in the URL fills the Params table, and Remove takes a row out of both.
#[gpui_kit::test]
fn the_url_query_fills_the_params_table(cx: &mut TestAppContext) {
    let (ws, path) = workspace("query", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    paste_url(&view, "https://example.test/users?a=1&b=2", handle, cx);
    let rows = view.read_with(cx, |v, cx| v.params.read(cx).rows(cx));
    let keys: Vec<_> = rows
        .iter()
        .map(|r| (r.key.as_str(), r.value.as_str()))
        .collect();
    assert_eq!(keys, [("a", "1"), ("b", "2")]);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click((gpui_kit::SharedString::from("params-remove"), 0usize), cx)
    })
    .unwrap();
    settle(handle, cx);
    let url = view.read_with(cx, |v, cx| v.url.read(cx).value().to_string());
    assert_eq!(url, "https://example.test/users?b=2");
}

/// Headers take pasted `key: value` lines in Bulk Edit, and a line starting `//` is off.
#[gpui_kit::test]
fn headers_take_pasted_lines_in_bulk_edit(cx: &mut TestAppContext) {
    let (ws, path) = workspace("bulk", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    view.update(cx, |v, cx| {
        v.pick_req_tab(apitool_core::workbench::tabs::ReqTab::Headers, cx)
    });
    settle(handle, cx);
    click_id(gpui_kit::SharedString::from("headers-bulk"), handle, cx);
    let bulk = view.read_with(cx, |v, cx| v.headers.read(cx).bulk().unwrap());
    type_into(bulk, "X-Id: 7\n// X-Off: 1", handle, cx);
    let headers = draft(&view, cx).headers;
    let got: Vec<_> = (headers.iter())
        .map(|h| (h.key.as_str(), h.value.as_str(), h.enabled))
        .collect();
    assert_eq!(got, [("X-Id", "7", true), ("X-Off", "1", false)]);
}

pub(crate) fn click_id(
    id: impl Into<gpui_kit::ElementId>,
    handle: WindowHandle<Root>,
    cx: &mut TestAppContext,
) {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, cx| window.click(id, cx))
        .unwrap();
    settle(handle, cx);
}

/// Clicks the element read out as `label` (the last of several, the one drawn on top:
/// a menu's item over the tree's row of the same name).
pub(crate) fn click_label(label: &str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    use gpui_kit::test::{TestEventExt as _, TestQueryExt as _};
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let found = window.find_all_by_label(label);
        let item = (found.iter()).rfind(|e| {
            matches!(
                e.role(),
                Some(gpui_kit::Role::MenuItem | gpui_kit::Role::MenuItemCheckBox)
            )
        });
        let at = item
            .or(found.last())
            .unwrap_or_else(|| panic!("nothing reads {label:?}"))
            .bounds()
            .center();
        window.pointer_move(at, None, cx);
        window.pointer_down(at, gpui_kit::MouseButton::Left, cx);
        window.pointer_up(at, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    settle(handle, cx);
}

/// The tree's rows as shown, top to bottom.
pub(crate) fn rows(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Vec<String> {
    view.read_with(cx, |v, cx| {
        let tree = v.tree.read(cx);
        (0..)
            .map_while(|i| tree.entry(i).map(|e| e.item().label.to_string()))
            .collect()
    })
}

/// The index of the row named `name`.
pub(crate) fn row(view: &Entity<ApiWindow>, name: &str, cx: &mut TestAppContext) -> usize {
    let rows = rows(view, cx);
    (rows.iter().position(|r| r == name)).unwrap_or_else(|| panic!("no row {name}: {rows:?}"))
}

mod chrome;
mod cookies;
mod editors;
mod folder;
mod import;
mod layout;
mod runner;
mod settings;
