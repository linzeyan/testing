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
    cx.update(gpui_kit::init);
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
