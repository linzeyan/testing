use std::path::PathBuf;
use std::time::Duration;

use apitool_core::store::Workspace;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle, px, size};

use crate::window::ApiWindow;

/// A workspace of its own with one request, `users`, going to `url`.
fn workspace(name: &str, url: &str) -> (Workspace, PathBuf) {
    let dir = std::env::temp_dir().join(format!("apitool-gpui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ws = Workspace::open(dir).unwrap();
    let path = ws.create_request(&ws.collections(), "users").unwrap();
    let mut req = ws.load_request(&path).unwrap();
    req.url = url.into();
    ws.save_request(&path, &req).unwrap();
    (ws, path)
}

fn open(ws: Workspace, cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<ApiWindow>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::window::bind(cx);
    });
    let mut view = None;
    let handle = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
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

fn settle(handle: WindowHandle<Root>, cx: &mut TestAppContext) {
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

fn show(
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
fn paste_url(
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

fn press(key: &str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| window.press(key, cx))
        .unwrap();
    settle(handle, cx);
}

fn click(id: &'static str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| window.click(id, cx))
        .unwrap();
    settle(handle, cx);
}

fn saved_url(view: &Entity<ApiWindow>, path: &std::path::Path, cx: &mut TestAppContext) -> String {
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
