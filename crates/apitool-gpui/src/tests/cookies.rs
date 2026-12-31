use std::time::Duration;

use apitool_core::workbench::dialogs::{Dialog, Doomed};
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle};

use super::{click, click_id, open, paste_url, press, settle, show, workspace};
use crate::window::ApiWindow;

/// Send, and the response's text once it's in.
fn send(view: &Entity<ApiWindow>, handle: WindowHandle<Root>, cx: &mut TestAppContext) -> String {
    view.update(cx, |v, _| v.wb.response = None);
    click("send", handle, cx);
    for _ in 0..300 {
        settle(handle, cx);
        let text = view.read_with(cx, |v, _| {
            Some(v.wb.response.as_ref()?.result.as_ref().ok()?.text.clone())
        });
        if let Some(text) = text {
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("no response");
}

/// The sidebar's ⋯ menu, then its Cookies.
fn open_jar(handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    click("more", handle, cx);
    // Copy as, Export, a separator, Import…, Run all collections, Cookies.
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(5usize, cx)
    })
    .unwrap();
    settle(handle, cx);
}

/// A login's cookie goes back with the next request and outlives the window; the jar
/// lists it and Delete takes it out. Clear all asks first, over the jar, and Cancel
/// keeps every login.
#[gpui_kit::test]
fn cookies_from_a_login_are_sent_back_and_can_be_deleted(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let addr = apitool_core::http::tests::serve(|req| match req.starts_with("GET /login ") {
        true => ("200 OK\r\nset-cookie: sid=abc; Path=/".into(), "ok".into()),
        false => ("200 OK\r\ncontent-type: text/plain".into(), req.to_owned()),
    });
    let (ws, path) = workspace("cookies", &format!("http://{addr}/login"));
    let (handle, view) = open(ws.clone(), cx);
    show(&view, path, handle, cx);
    send(&view, handle, cx);
    paste_url(&view, &format!("http://{addr}/me"), handle, cx);
    let echoed = send(&view, handle, cx);
    assert!(echoed.contains("\r\ncookie: sid=abc\r\n"), "{echoed}");
    assert!(ws.load_cookies().unwrap().contains("sid"));

    open_jar(handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.cookie_manager));
    click_id(("cookie-delete", 0usize), handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.cookies.rows().is_empty()));
    assert!(!ws.load_cookies().unwrap().contains("sid"));
    press("escape", handle, cx);
    assert!(
        !view.read_with(cx, |v, _| v.wb.cookie_manager),
        "Escape, as any dialog"
    );

    paste_url(&view, &format!("http://{addr}/login"), handle, cx);
    send(&view, handle, cx);
    open_jar(handle, cx);
    click("cookies-clear", handle, cx);
    let asked = view.read_with(cx, |v, _| {
        matches!(v.wb.dialog, Some(Dialog::Confirm(Doomed::Cookies)))
    });
    assert!(asked);
    click("confirm-cancel", handle, cx);
    let (rows, jar) = view.read_with(cx, |v, _| (v.wb.cookies.rows().len(), v.wb.cookie_manager));
    assert_eq!(rows, 1);
    assert!(jar, "the jar stays open");
    click("cookies-clear", handle, cx);
    click("confirm-go", handle, cx);
    let (rows, dialog, jar) = view.read_with(cx, |v, _| {
        (
            v.wb.cookies.rows().len(),
            v.wb.dialog.is_some(),
            v.wb.cookie_manager,
        )
    });
    assert_eq!((rows, dialog, jar), (0, false, true));
    press("escape", handle, cx);
    assert!(
        !view.read_with(cx, |v, _| v.wb.cookie_manager),
        "the focus came back to the jar"
    );
    let open = cx
        .update_window(handle.into(), |_, window, _| {
            window.try_find("cookies").is_some()
        })
        .unwrap();
    assert!(!open);
}
