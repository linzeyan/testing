use std::path::PathBuf;
use std::time::Duration;

use apitool_core::appearance::{TITLE_BAR, TRAFFIC_LIGHTS, WINDOW_HANDLE, WINDOW_SIZE};
use apitool_core::i18n::Lang;
use apitool_core::model::{KeyValue, Request};
use apitool_core::store::{HistoryEntry, State, WindowPlace, Workspace};
use apitool_core::update::{CURRENT, Release};
use apitool_core::workbench::chrome::STATUS_FADE;
use apitool_core::workbench::dialogs::{Dialog, Doomed, NameKind};
use apitool_core::workbench::tabs::{SettingsTab, Update};
use apitool_core::workbench::tasks::Msg;
use gpui_kit::base::Root;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::*;
use gpui_kit::{
    AssetSource as _, Bounds, Context, Entity, MenuItem, Pixels, TestAppContext, VisualTestContext,
    Window, WindowBounds, WindowHandle, div, point, px, size,
};

use super::*;
use crate::chrome::{key_label, menus, place_of, window_bounds};
use crate::window::ApiWindow;

type Handle = WindowHandle<Root>;

fn fresh(name: &str) -> Workspace {
    let dir = std::env::temp_dir().join(format!("apitool-gpui-b-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Workspace::open(dir).unwrap()
}

/// One request, `r`, open; `{{host}}` is 127.0.0.1:1 in the active environment.
fn with_request(name: &str, cx: &mut TestAppContext) -> (Handle, Entity<ApiWindow>, PathBuf) {
    let ws = fresh(name);
    let r = ws.create_request(&ws.collections(), "r").unwrap();
    ws.save_env(Some("dev"), &[KeyValue::new("host", "127.0.0.1:1")], &[])
        .unwrap();
    ws.save_state(&State {
        active_env: Some("dev".into()),
        ..Default::default()
    });
    let (handle, view) = open(ws, cx);
    show(&view, r.clone(), handle, cx);
    (handle, view, r)
}

/// Every text the last frame drew; a frame drawn with nothing changed draws none.
fn texts(handle: Handle, cx: &mut TestAppContext) -> Vec<String> {
    cx.update_window(handle.into(), |_, window, _| {
        (gpui_kit::base::test_support::texts(window).iter())
            .map(|t| t.text().to_string())
            .collect()
    })
    .unwrap()
}

fn shows(text: &str, handle: Handle, cx: &mut TestAppContext) -> bool {
    texts(handle, cx).iter().any(|t| t.contains(text))
}

fn edit(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
    f: impl FnOnce(&mut ApiWindow),
) {
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            f(v);
            v.sync(window, cx);
            cx.notify();
        })
    })
    .unwrap();
    settle(handle, cx);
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

fn bounds(
    id: impl Into<gpui_kit::ElementId>,
    handle: Handle,
    cx: &mut TestAppContext,
) -> Bounds<Pixels> {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.find(id).bounds()
    })
    .unwrap()
}

fn found(id: impl Into<gpui_kit::ElementId>, handle: Handle, cx: &mut TestAppContext) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
    .unwrap()
}

fn typing(text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| window.input(text, cx))
        .unwrap();
    settle(handle, cx);
}

fn open_path(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Option<PathBuf> {
    view.read_with(cx, |v, _| v.wb.open.as_ref().map(|o| o.path.clone()))
}

/// The open dialog, closed as Escape would.
fn dialog(view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) -> Option<Dialog> {
    let mut open = None;
    edit(view, handle, cx, |v| open = v.wb.dialog.take());
    open
}

fn refocus(handle: Handle, cx: &mut TestAppContext) {
    VisualTestContext::from_window(handle.into(), cx).deactivate_window();
    cx.update_window(handle.into(), |_, window, _| window.activate_window())
        .unwrap();
    settle(handle, cx);
}

fn leave(handle: Handle, cx: &mut TestAppContext) {
    VisualTestContext::from_window(handle.into(), cx).deactivate_window();
    settle(handle, cx);
}

fn tab_selected(ix: usize, handle: Handle, cx: &mut TestAppContext) -> bool {
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.within("tab-bar").find(ix).selected() == Some(true)
    })
    .unwrap()
}

/// Ctrl+K: Enter on what's typed, ↓ for the next; whether a URL showed as what a request
/// was found by.
fn switch(text: &str, downs: usize, url: &str, handle: Handle, cx: &mut TestAppContext) -> bool {
    press("secondary-k", handle, cx);
    typing(text, handle, cx);
    for _ in 0..downs {
        press("down", handle, cx);
    }
    let by_url = texts(handle, cx).iter().any(|t| t == url);
    press("enter", handle, cx);
    by_url
}

/// The tabs open, the next one to the right; enter on nothing typed is the first tab.
#[gpui_kit::test]
fn ctrl_k_starts_from_the_open_tabs(cx: &mut TestAppContext) {
    let ws = fresh("switch-start");
    let top = ws.collections();
    let zeta = ws.create_request(&top, "zeta").unwrap();
    let yak = ws.create_request(&top, "yak").unwrap();
    ws.create_request(&top, "b").unwrap();
    ws.save_env(Some("prod"), &[], &[]).unwrap();
    let (handle, view) = open(ws, cx);
    edit(&view, handle, cx, |v| {
        v.wb.activate(zeta.clone(), true);
        v.wb.activate(yak, true);
    });
    press("secondary-k", handle, cx);
    assert!(shows("prod", handle, cx), "environments are listed");
    press("enter", handle, cx);
    assert_eq!(open_path(&view, cx), Some(zeta));
}

#[gpui_kit::test]
fn ctrl_k_jumps_to_a_request_folder_or_environment_from_the_keyboard(cx: &mut TestAppContext) {
    let ws = fresh("switch");
    let top = ws.collections();
    let gets: Vec<PathBuf> = (["admin", "users"].iter())
        .map(|folder| {
            let dir = ws.create_folder(&top, folder).unwrap();
            ws.create_request(&dir, "get user").unwrap()
        })
        .collect();
    ws.save_env(Some("prod"), &[], &[]).unwrap();
    let order = ws.create_request(&top, "fetch one").unwrap();
    let url = "{{baseUrl}}/orders/:id";
    let req = Request {
        url: url.into(),
        ..Default::default()
    };
    ws.save_request(&order, &req).unwrap();
    let (handle, view) = open(ws, cx);
    // Scattered letters across the folder and the name.
    switch("adm get", 0, url, handle, cx);
    assert_eq!(open_path(&view, cx).as_ref(), Some(&gets[0]));
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
    // Same name in two folders: the second one is a ↓ away.
    switch("get user", 1, url, handle, cx);
    assert_eq!(open_path(&view, cx).as_ref(), Some(&gets[1]));
    switch("prod", 0, url, handle, cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.active_env.clone())
            .as_deref(),
        Some("prod")
    );
    // Actions do what their buttons do, saved state included.
    switch("network", 0, url, handle, cx);
    let (settings, tab) = view.read_with(cx, |v, _| (v.wb.settings, v.wb.settings_tab));
    assert!(settings && tab == SettingsTab::Network);
    edit(&view, handle, cx, |v| v.wb.settings = false);
    switch("side by", 0, url, handle, cx);
    let (side, stacked) =
        view.read_with(cx, |v, _| (v.wb.side_by_side, v.wb.ws.load_state().stacked));
    assert!(!side && stacked);
    switch("new req", 0, url, handle, cx);
    assert!(matches!(
        dialog(&view, handle, cx),
        Some(Dialog::Name {
            kind: NameKind::NewRequest(_),
            ..
        })
    ));
    settle(handle, cx);
    // A folder opens its settings; it ranks above the longer "users/get user".
    switch("users", 0, url, handle, cx);
    let editing = view.read_with(cx, |v, _| v.wb.folder_editor().map(|f| f.dir.clone()));
    assert_eq!(editing, Some(top.join("users")));
    edit(&view, handle, cx, |v| v.wb.folders.clear());
    assert!(
        !switch("", 0, url, handle, cx),
        "nothing typed lists no URLs"
    );
    // Scattered letters would find most URLs.
    press("secondary-k", handle, cx);
    typing("rdr:i", handle, cx);
    assert!(shows("Nothing matches.", handle, cx));
    press("escape", handle, cx);
    // Nothing in its name says "orders".
    assert!(switch("url}}/Orders", 0, url, handle, cx), "in any case");
    assert_eq!(open_path(&view, cx), Some(order));
}

/// The panel shows what Send would send, variables filled in, in the language last
/// picked, which the next start keeps.
#[gpui_kit::test]
fn code_panel_shows_what_send_sends_and_keeps_the_language(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("code", cx);
    edit(&view, handle, cx, |v| {
        v.wb.open.as_mut().unwrap().draft.url = "{{host}}/items".into()
    });
    click("code", handle, cx);
    let snippet = |cx: &mut TestAppContext| {
        view.read_with(cx, |v, cx| v.chrome.code.read(cx).value().to_string())
    };
    let code = snippet(cx);
    assert!(
        code.contains("curl --location 'http://127.0.0.1:1/items'"),
        "{code}"
    );
    click("code-lang", handle, cx);
    click_label("Go (net/http)", handle, cx);
    let code = snippet(cx);
    assert!(
        code.contains(r#"http.NewRequest("GET", "http://127.0.0.1:1/items", nil)"#),
        "{code}"
    );
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    let (_, again) = open(ws, cx);
    let lang = again.read_with(cx, |v, _| v.wb.code_lang.clone());
    assert_eq!(lang, "Go (net/http)", "kept for next time");
}

/// What was sent is in History by the request's id, and a click brings it back over a
/// later edit; Clear asks first, and Cancel keeps it all.
#[gpui_kit::test]
fn history_brings_back_what_was_sent(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, r) = with_request("history", cx);
    let sent = apitool_core::http::tests::echo_server();
    paste_url(&view, &sent, handle, cx);
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.response.is_some() && v.wb.pending.is_empty()
    });
    let (entry, key, kept) = view.read_with(cx, |v, _| {
        (
            v.wb.history[0].clone(),
            v.wb.ws.key(&r),
            v.wb.ws.load_history(),
        )
    });
    assert_eq!((entry.display().as_str(), entry.status), ("r", 200));
    assert_eq!(entry.path, key, "kept by id, not by its name");
    assert_eq!(
        kept,
        view.read_with(cx, |v, _| v.wb.history.clone()),
        "persisted"
    );

    paste_url(&view, &format!("{sent}/later"), handle, cx);
    click("sidebar-history", handle, cx);
    click_id(("history-row", 0usize), handle, cx);
    click("unsaved-discard", handle, cx);
    assert_eq!(draft(&view, cx).url, sent);

    click("history-clear", handle, cx);
    assert!(view.read_with(cx, |v, _| matches!(
        v.wb.dialog,
        Some(Dialog::Confirm(Doomed::History))
    )));
    assert!(shows("Delete all 1 requests", handle, cx));
    click("history-cancel", handle, cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.history.len()),
        1,
        "Cancel clears nothing"
    );
    click("history-clear", handle, cx);
    click("history-confirm", handle, cx);
    let (dialog, empty, stored) = view.read_with(cx, |v, _| {
        (
            v.wb.dialog.is_some(),
            v.wb.history.is_empty(),
            v.wb.ws.load_history().is_empty(),
        )
    });
    assert!(!dialog && empty && stored);
    assert!(
        !shows("Click to load what was sent.", handle, cx),
        "no rows to click"
    );
}

/// Sends of one request were identical rows: each says when, and a filter finds one by its
/// name or its URL.
#[gpui_kit::test]
fn history_rows_say_when_and_filter_by_name_or_url(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("history-filter", cx);
    let entry = |path: &str, url: &str, secs_ago: u64| {
        let request = Request {
            url: url.into(),
            ..Default::default()
        };
        let mut e = HistoryEntry::new(path.into(), 200, 5, request);
        e.at -= secs_ago;
        e
    };
    edit(&view, handle, cx, |v| {
        v.wb.history = vec![
            entry("users/list", "http://a/u", 7200),
            entry("orders/get", "http://b/orders/1", 0),
        ];
        v.wb.show_history = true;
    });
    eprintln!("PROBE {:?}", texts(handle, cx));
    assert!(shows("2 h ago", handle, cx) && shows("just now", handle, cx));
    let field = view.read_with(cx, |v, _| v.chrome.history_filter.entity_id());
    type_into(field, "B/ORDERS", handle, cx);
    let rows = |cx: &mut TestAppContext| [0usize, 1].map(|i| found(("history-row", i), handle, cx));
    assert_eq!(rows(cx), [false, true], "by URL, in any case");
    edit(&view, handle, cx, |v| v.wb.history_filter = "list".into());
    assert_eq!(rows(cx), [true, false], "by name");
    edit(&view, handle, cx, |v| v.wb.history_filter = "nope".into());
    assert!(shows("Nothing matches.", handle, cx));
}

/// A send's failure is in the status bar, in the error's cell, until the next send.
#[gpui_kit::test]
fn a_send_failure_is_in_the_status_bar_until_the_next_send(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let addr = apitool_core::http::tests::serve(|_| ("200 OK".into(), "ok".into()));
    let (handle, view, _) = with_request("send-fail-status", cx);
    edit(&view, handle, cx, |v| {
        let d = &mut v.wb.open.as_mut().unwrap().draft;
        (d.url, d.pre_request) = (format!("http://{addr}/"), "\n\npm.nope();".into());
    });
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.response.is_some() && v.wb.pending.is_empty()
    });
    let why = "Pre-request script failed, request not sent: TypeError: not a function (line 3:4)";
    let shown = view.read_with(cx, |v, _| {
        let result = &v.wb.response.as_ref().unwrap().result;
        result.as_ref().err().map(|e| e.replace('\n', " "))
    });
    assert_eq!(shown.as_deref(), Some(why), "in the response pane");
    let error = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window
                .try_find("status-error")
                .and_then(|e| e.label().map(str::to_owned))
        })
        .unwrap()
    };
    assert_eq!(error(cx), Some(format!("r: {why}")));

    edit(&view, handle, cx, |v| {
        v.wb.open.as_mut().unwrap().draft.pre_request.clear();
        v.wb.response = None;
    });
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.response.as_ref().is_some_and(|s| s.result.is_ok())
    });
    assert_eq!(error(cx), None);
}

/// What the background hands the window, as its repaint would.
fn receive(view: &Entity<ApiWindow>, msg: Msg, handle: Handle, cx: &mut TestAppContext) {
    view.read_with(cx, |v, _| v.wb.tx.send(msg).unwrap());
    edit(view, handle, cx, |v| v.wb.receive(&v.repaint.clone()));
}

/// A newer release is pointed at from the status bar, which opens it in Settings; the
/// same one is no news.
#[gpui_kit::test]
fn a_newer_release_shows_in_the_status_bar_and_settings(cx: &mut TestAppContext) {
    let (ws, _) = workspace("b-update", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    let release = |version: &str| Release {
        version: version.into(),
        page: "https://example.test/notes".into(),
        archive: None,
    };
    receive(&view, Msg::Latest(Ok(release("999.0.0"))), handle, cx);
    click("status-update", handle, cx);
    let (settings, tab) = view.read_with(cx, |v, _| (v.wb.settings, v.wb.settings_tab));
    assert!(settings && tab == SettingsTab::Updates);
    let available = view.read_with(
        cx,
        |v, _| matches!(&v.wb.update, Update::Available(r) if r.version == "999.0.0"),
    );
    assert!(available);
    assert!(
        !found("install-update", handle, cx),
        "no build for this platform"
    );

    receive(&view, Msg::Latest(Ok(release(CURRENT))), handle, cx);
    assert!(view.read_with(cx, |v, _| matches!(v.wb.update, Update::UpToDate)));
    assert!(!found("status-update", handle, cx));
}

/// A message fades; an error stays until dismissed. Both sit in a cell of their own past
/// RAM and the path, which a message coming and going used to move.
#[gpui_kit::test]
fn a_message_fades_and_an_error_stays_until_dismissed(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("status", cx);
    let before = ["status-ram", "status-path"].map(|id| bounds(id, handle, cx).left());
    edit(&view, handle, cx, |v| v.wb.status = "Saved r".into());
    let after = ["status-ram", "status-path"].map(|id| bounds(id, handle, cx).left());
    assert_eq!(after, before, "nothing moved for the message");
    let path = bounds("status-path", handle, cx);
    assert!(bounds("status-message", handle, cx).left() >= path.right());
    let age = |cx: &mut TestAppContext| {
        edit(&view, handle, cx, |v| {
            let since = &mut v.wb.status_since.1;
            *since = since.checked_sub(STATUS_FADE).unwrap();
        });
    };
    age(cx);
    assert!(!found("status-message", handle, cx));

    edit(&view, handle, cx, |v| v.wb.fail("Saving r: disk full"));
    age(cx);
    let error = bounds("status-error", handle, cx);
    assert!(error.left() >= bounds("status-path", handle, cx).right());
    assert!(error.left() >= bounds("status-ram", handle, cx).right());
    click("status-dismiss", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.status.is_empty()));
    assert!(!found("status-error", handle, cx));
}

/// A message built on a runtime thread, which reads English, still comes in the user's
/// language.
#[gpui_kit::test]
fn a_message_from_a_background_task_follows_the_language(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, _) = workspace("b-zh-network", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    edit(&view, handle, cx, |v| {
        v.wb.appearance.language = Lang::ZhTw;
        apitool_core::i18n::set(Lang::ZhTw);
        let network = apitool_core::net::Network {
            proxy: apitool_core::net::ProxyMode::Manual,
            proxy_url: "not a proxy".into(),
            ..Default::default()
        };
        v.wb.apply_network(network, &v.repaint.clone());
    });
    wait(&view, handle, cx, |v| !v.wb.status.is_empty());
    let status = view.read_with(cx, |v, _| v.wb.status.clone());
    apitool_core::i18n::set(Lang::English);
    assert!(status.starts_with("網路設定："), "{status}");
}

/// 繁體中文 translates what's on screen at once, and is kept.
#[gpui_kit::test]
fn the_language_switches_at_once_and_is_kept(cx: &mut TestAppContext) {
    let (ws, path) = workspace("b-language", "https://example.test/users");
    let root = ws.root.clone();
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let send = |handle: Handle, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.find("send").label().map(str::to_owned)
        })
        .unwrap()
    };
    assert_eq!(send(handle, cx).as_deref(), Some("Send"));
    click("status-settings", handle, cx);
    click_id(("language", 1usize), handle, cx);
    press("escape", handle, cx);
    let label = send(handle, cx);
    drop(view);
    // The request reopens with its tab.
    let (again, _) = open(Workspace::open(root).unwrap(), cx);
    let label_again = send(again, cx);
    apitool_core::i18n::set(Lang::English);
    assert_eq!(label.as_deref(), Some("傳送"));
    assert_eq!(label_again.as_deref(), Some("傳送"));
}

/// Each key does its own thing: tabs around and by number, Save as, Send and download,
/// New collection, Rename, the sidebar, the code panel, zoom and the shortcut list.
#[gpui_kit::test]
fn every_shortcut_does_its_own_thing(cx: &mut TestAppContext) {
    let ws = fresh("shortcuts");
    let dir = ws.collections();
    let paths: Vec<PathBuf> = (["a", "b", "c"].iter())
        .map(|name| ws.create_request(&dir, name).unwrap())
        .collect();
    let (handle, view) = open(ws, cx);
    for path in paths {
        edit(&view, handle, cx, |v| v.wb.activate(path, true));
    }
    let open =
        |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.open.as_ref().unwrap().name());
    // Around and back, then the first and the last.
    press("ctrl-tab", handle, cx);
    assert_eq!(open(cx), "a");
    press("ctrl-shift-tab", handle, cx);
    assert_eq!(open(cx), "c");
    press("secondary-1", handle, cx);
    assert_eq!(open(cx), "a");
    press("secondary-9", handle, cx);
    assert_eq!(open(cx), "c");

    edit(&view, handle, cx, |v| {
        v.wb.open.as_mut().unwrap().draft.url = "http://127.0.0.1:1/x".into()
    });
    press("secondary-shift-s", handle, cx);
    assert!(matches!(
        dialog(&view, handle, cx),
        Some(Dialog::Name {
            kind: NameKind::SaveAs { .. },
            ..
        })
    ));
    assert!(
        view.read_with(cx, |v, _| v.wb.open.as_ref().unwrap().dirty()),
        "saved over by Ctrl+S"
    );
    settle(handle, cx);
    press("secondary-shift-enter", handle, cx);
    assert!(matches!(
        dialog(&view, handle, cx),
        Some(Dialog::SaveBody { download: true, .. })
    ));
    assert!(
        view.read_with(cx, |v, _| v.wb.pending.is_empty()),
        "sent by Ctrl+Enter"
    );
    settle(handle, cx);
    press("secondary-shift-n", handle, cx);
    assert!(matches!(
        dialog(&view, handle, cx),
        Some(Dialog::Name {
            kind: NameKind::NewFolder(_),
            ..
        })
    ));
    settle(handle, cx);
    press("f2", handle, cx);
    let rename = dialog(&view, handle, cx);
    assert!(
        matches!(&rename, Some(Dialog::Name { kind: NameKind::Rename(_), name, .. }) if name == "c")
    );
    settle(handle, cx);
    let shown = view.read_with(cx, |v, _| !v.wb.hide_sidebar);
    press("secondary-\\", handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.hide_sidebar), shown);
    press("secondary-shift-g", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.code));

    // Zoom is the text size, shown at once; ⌘= is ⌘+ unshifted.
    let base = cx.update(|cx| cx.theme().font_size);
    let size = |cx: &mut TestAppContext| {
        let font = cx.update(|cx| cx.theme().font_size);
        (view.read_with(cx, |v, _| v.wb.appearance.size), font)
    };
    let scaled = |s: f32| base * (s / 13.0);
    press("secondary-+", handle, cx);
    assert_eq!(size(cx), (14.0, scaled(14.0)));
    press("secondary-=", handle, cx);
    assert_eq!(size(cx), (15.0, scaled(15.0)));
    press("secondary--", handle, cx);
    assert_eq!(size(cx), (14.0, scaled(14.0)));
    press("secondary-0", handle, cx);
    assert_eq!(size(cx), (13.0, base));
    press("secondary-/", handle, cx);
    assert!(view.read_with(cx, |v, _| matches!(v.wb.dialog, Some(Dialog::Shortcuts))));
    // Like the other keys, not while a dialog is open.
    press("secondary-+", handle, cx);
    assert_eq!(size(cx), (13.0, base));
}

/// Zoom keys can't go past what Settings offers, and the size they leave is the next
/// start's.
#[gpui_kit::test]
fn zoom_is_clamped_and_kept_across_a_restart(cx: &mut TestAppContext) {
    let root = fresh("zoom").root.clone();
    let start = |cx: &mut TestAppContext| open(Workspace::open(root.clone()).unwrap(), cx);
    let press_n = |key: &str,
                   times: usize,
                   handle: Handle,
                   view: &Entity<ApiWindow>,
                   cx: &mut TestAppContext| {
        for _ in 0..times {
            press(key, handle, cx);
        }
        view.read_with(cx, |v, _| v.wb.appearance.size)
    };
    let (handle, view) = start(cx);
    let base = cx.update(|cx| cx.theme().font_size);
    assert_eq!(press_n("secondary-+", 20, handle, &view, cx), 24.0);
    let (handle, view) = start(cx);
    let font = cx.update(|cx| cx.theme().font_size);
    assert_eq!(view.read_with(cx, |v, _| v.wb.appearance.size), 24.0);
    assert_eq!(font, base * (24.0 / 13.0), "the window at that size");
    assert_eq!(press_n("secondary--", 20, handle, &view, cx), 9.0);
    assert_eq!(press_n("secondary-0", 1, handle, &view, cx), 13.0);
    let (_, view) = start(cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.appearance.size), 13.0);
}

/// Off a Mac, keys read as they're printed on the keyboard, as other apps write them.
#[gpui_kit::test]
fn shortcut_keys_read_as_their_symbols(_: &mut TestAppContext) {
    let ctrl = gpui_kit::Modifiers {
        control: true,
        ..Default::default()
    };
    let keys = ["\\", ",", "k"].map(|k| key_label(&ctrl, k, false));
    assert_eq!(keys, ["Ctrl+\\", "Ctrl+,", "Ctrl+K"]);
}

/// Ctrl+/ lists the keys, each with what it does as Ctrl+K names it; Escape closes it,
/// and Ctrl+K finds it too.
#[gpui_kit::test]
fn shortcut_help_lists_the_keys_and_esc_closes_it(cx: &mut TestAppContext) {
    let (handle, view) = open(fresh("shortcut-help"), cx);
    let known = "Go to a request, folder or action";
    assert!(!shows(known, handle, cx));
    press("secondary-/", handle, cx);
    assert!(shows(known, handle, cx));
    let mac = cx.update(|cx| cx.platform_info().is_mac());
    let k = gpui_kit::Modifiers {
        platform: mac,
        control: !mac,
        ..Default::default()
    };
    let all = texts(handle, cx);
    assert!(
        all.contains(&key_label(&k, "k", mac)),
        "with its key: {all:?}"
    );
    assert!(
        all.contains(&key_label(&k, "/", mac)),
        "its own key listed too"
    );
    assert!(shows("Show or hide the sidebar", handle, cx));
    press("escape", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
    assert!(!shows(known, handle, cx));

    press("secondary-k", handle, cx);
    typing("keyboard", handle, cx);
    press("enter", handle, cx);
    assert!(view.read_with(cx, |v, _| matches!(v.wb.dialog, Some(Dialog::Shortcuts))));
}

/// What the Mac's menu bar hands the window for a picked item is the shortcut it names:
/// the sidebar goes and comes back, a new request is asked for.
#[gpui_kit::test]
fn a_menu_bar_pick_acts_as_its_shortcut(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("menu-bar", cx);
    let pick = |name: &str, cx: &mut TestAppContext| {
        let action = (menus().into_iter().flat_map(|m| m.items))
            .find_map(|item| match item {
                MenuItem::Action {
                    name: n, action, ..
                } if n == name => Some(action),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no menu item {name}"));
        cx.update_window(handle.into(), |_, window, cx| {
            window.dispatch_action(action, cx)
        })
        .unwrap();
        settle(handle, cx);
    };
    assert!(!view.read_with(cx, |v, _| v.wb.hide_sidebar));
    for hidden in [true, false] {
        pick("Show or hide the sidebar", cx);
        assert_eq!(view.read_with(cx, |v, _| v.wb.hide_sidebar), hidden);
    }
    pick("New request", cx);
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_some()));
}

/// Like a browser's address bar: Ctrl+L focuses the URL with it all selected, so typing
/// replaces it; Ctrl+N asks for a new request's name.
#[gpui_kit::test]
fn keyboard_reaches_new_request_and_the_url(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("keys", cx);
    paste_url(&view, "http://old.test/x", handle, cx);
    let focus = view.read_with(cx, |v, _| v.focus.clone());
    cx.update_window(handle.into(), |_, window, cx| window.focus(&focus, cx))
        .unwrap();
    press("secondary-l", handle, cx);
    typing("http://new.test", handle, cx);
    assert_eq!(draft(&view, cx).url, "http://new.test");
    press("secondary-n", handle, cx);
    assert!(view.read_with(cx, |v, _| matches!(
        v.wb.dialog,
        Some(Dialog::Name {
            kind: NameKind::NewRequest(_),
            ..
        })
    )));
}

/// New requests land where the user is in the tree; F2 and Delete (shown in the row
/// menus) are for that folder too, but Delete only after a click in the tree.
#[gpui_kit::test]
fn new_requests_and_keys_follow_where_the_tree_is(cx: &mut TestAppContext) {
    let ws = fresh("tree-at");
    let top = ws.collections();
    let api = ws.create_folder(&top, "api").unwrap();
    let users = ws.create_folder(&top, "users").unwrap();
    let r = ws.create_request(&api, "r").unwrap();
    let (handle, view) = open(ws, cx);
    let keyed = |key: &str, cx: &mut TestAppContext| {
        press(key, handle, cx);
        let d = dialog(&view, handle, cx);
        settle(handle, cx);
        d
    };
    let new_in = |cx: &mut TestAppContext| match keyed("secondary-n", cx) {
        Some(Dialog::Name {
            kind: NameKind::NewRequest(dir),
            ..
        }) => dir,
        _ => panic!("no New request dialog"),
    };
    let renames = |d: Option<Dialog>| match d {
        Some(Dialog::Name {
            kind: NameKind::Rename(path),
            ..
        }) => path,
        _ => panic!("no Rename dialog"),
    };
    assert_eq!(new_in(cx), top, "nothing open yet");
    click_id(("row", row(&view, "api", cx)), handle, cx);
    click_id(("row", row(&view, "r", cx)), handle, cx);
    assert_eq!(new_in(cx), api, "beside the open request");
    click_id(("row", row(&view, "users", cx)), handle, cx);
    assert_eq!(new_in(cx), users, "in the folder clicked");
    assert_eq!(renames(keyed("f2", cx)), users);
    assert!(matches!(keyed("delete", cx), Some(Dialog::Delete(p)) if p == [users.clone()]));
    let at = row(&view, "users", cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.right_click(("row", at), cx)
    })
    .unwrap();
    settle(handle, cx);
    assert!(
        texts(handle, cx).iter().any(|t| t == "F2"),
        "Rename's key in the menu"
    );
    press("escape", handle, cx);

    // A click outside the tree: F2 is the open request's again, Delete nobody's.
    click("code", handle, cx);
    assert!(keyed("delete", cx).is_none(), "a stray Delete");
    assert_eq!(renames(keyed("f2", cx)), r);
    // Opening a request moves the tree to it.
    click_id(("row", row(&view, "r", cx)), handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.tree_folder.clone()), None);
}

/// Send ⏷ asks where to put a body too big for RAM (named after the URL's file), and the
/// pane says where it went.
#[gpui_kit::test]
fn send_and_download_puts_the_body_in_the_chosen_file(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, _) = with_request("dl", cx);
    let addr = apitool_core::http::tests::serve(|_| ("200 OK".into(), "a,b\n1,2\n".into()));
    edit(&view, handle, cx, |v| {
        v.wb.open.as_mut().unwrap().draft.url = format!("http://{addr}/files/report.csv?v=2")
    });
    click("send-more", handle, cx);
    click_label("Send and download…", handle, cx);
    let file = view.read_with(cx, |v, _| v.wb.ws.root.join("saved.csv"));
    let path = view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::SaveBody {
            path,
            download: true,
            ..
        }) => path.clone(),
        _ => panic!("the download dialog should be open"),
    });
    assert!(path.ends_with("report.csv"), "named after the URL: {path}");
    edit(&view, handle, cx, |v| {
        if let Some(Dialog::SaveBody { path, .. }) = &mut v.wb.dialog {
            *path = file.display().to_string();
        }
    });
    press("enter", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.pending.is_empty() && v.wb.response.is_some()
    });
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "a,b\n1,2\n");
    let text = view.read_with(cx, |v, _| {
        v.wb.response
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .text
            .clone()
    });
    assert!(text.contains("saved.csv"), "{text}");
}

/// Repeat sends now, then again on its interval, until stopped.
#[gpui_kit::test]
fn repeat_sends_again_on_its_interval_until_stopped(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, _) = with_request("repeat", cx);
    edit(&view, handle, cx, |v| {
        v.wb.open.as_mut().unwrap().draft.url = apitool_core::http::tests::echo_server()
    });
    let before = view.read_with(cx, |v, _| v.wb.history.len());
    // Beside Send, on its row.
    let (send, more) = (bounds("send", handle, cx), bounds("send-more", handle, cx));
    assert!((f32::from(send.center().y) - f32::from(more.center().y)).abs() < 4.0);
    click("send-more", handle, cx);
    click_label("Repeat every 5 s", handle, cx);
    let back = |n: usize| move |v: &ApiWindow| v.wb.pending.is_empty() && v.wb.history.len() == n;
    wait(&view, handle, cx, back(before + 1));
    assert!(found("stop-repeat", handle, cx));
    // Nothing more until the interval is up; then the same request again.
    assert_eq!(view.read_with(cx, |v, _| v.wb.history.len()), before + 1);
    view.update(cx, |v, _| {
        v.wb.repeat.as_mut().unwrap().next = std::time::Instant::now();
        v.repaint.now();
    });
    wait(&view, handle, cx, back(before + 2));
    click("stop-repeat", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.repeat.is_none()));
    assert!(found("send", handle, cx));
}

/// Save as forks a variant without touching the original, and the copy picks up what its
/// new folder passes down.
#[gpui_kit::test]
fn save_as_forks_the_edits_and_leaves_the_original_as_saved(cx: &mut TestAppContext) {
    let (handle, view, original) = with_request("save-as", cx);
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    let team = ws.collections().join("team");
    let folder = apitool_core::model::Folder {
        vars: vec![KeyValue::new("tenant", "t1")],
        ..Default::default()
    };
    ws.save_folder(&team, &folder).unwrap();
    edit(&view, handle, cx, |v| {
        v.wb.refresh_from_disk();
        v.wb.open.as_mut().unwrap().draft.url = "http://api.test/v2".into();
    });
    click("save-more", handle, cx);
    click_label("Save as…", handle, cx);
    let rename = |v: &mut ApiWindow, to: &std::path::Path, as_name: &str| {
        let Some(Dialog::Name { name, kind, .. }) = &mut v.wb.dialog else {
            panic!("the save-as dialog should be open");
        };
        let NameKind::SaveAs { folder, .. } = kind else {
            panic!("save as")
        };
        *folder = to.to_path_buf();
        *name = as_name.into();
    };
    let (name, folder) = view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::Name {
            name,
            kind: NameKind::SaveAs { folder, .. },
            ..
        }) => (name.clone(), folder.clone()),
        _ => panic!("the save-as dialog should be open"),
    });
    assert_eq!(name, "r copy", "free by default, next to the original");
    assert_eq!(folder, ws.collections(), "in the original's folder");
    edit(&view, handle, cx, |v| rename(v, &team, "r v2"));
    click("name-submit", handle, cx);

    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
    let copy = ws.request_path("team/r v2").unwrap();
    assert_eq!(copy.parent(), Some(team.as_path()));
    assert_eq!(ws.load_request(&copy).unwrap().url, "http://api.test/v2");
    assert_eq!(ws.load_request(&original).unwrap().url, "", "kept as saved");
    let (path, dirty, tenant, tabs) = view.read_with(cx, |v, _| {
        let open = v.wb.open.as_ref().unwrap();
        let tenant = open.draft.inherited.vars.get("tenant").cloned();
        (open.path.clone(), open.dirty(), tenant, v.wb.tabs.len())
    });
    assert_eq!(path, copy, "the tab follows the copy");
    assert!(!dirty);
    assert_eq!(tenant.as_deref(), Some("t1"));
    assert_eq!(tabs, 1);

    // A name taken in that folder is no obstacle: names aren't keys.
    press("secondary-shift-s", handle, cx);
    let top = ws.collections();
    edit(&view, handle, cx, |v| rename(v, &top, "r"));
    click("name-submit", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
    assert_eq!(
        ws.load_request(&original).unwrap().url,
        "",
        "the first r as it was"
    );
}

/// Quitting asks nothing: unsaved edits are kept, a background tab's too, and come back
/// at the next start still unsaved. They're written a while after an edit as well.
#[gpui_kit::test]
fn quitting_keeps_unsaved_edits_for_the_next_start(cx: &mut TestAppContext) {
    let ws = fresh("drafts");
    let a = ws.create_request(&ws.collections(), "a").unwrap();
    let b = ws.create_request(&ws.collections(), "b").unwrap();
    let root = ws.root.clone();
    let (handle, view) = open(ws.clone(), cx);
    show(&view, a.clone(), handle, cx);
    paste_url(&view, "http://a-edited", handle, cx);
    show(&view, b.clone(), handle, cx);
    paste_url(&view, "http://b-edited", handle, cx);
    let urls = |ws: &Workspace| -> Vec<(PathBuf, String)> {
        ws.load_drafts()
            .into_iter()
            .map(|(p, r)| (p, r.url))
            .collect()
    };
    let both = [
        (a.clone(), "http://a-edited".to_owned()),
        (b.clone(), "http://b-edited".to_owned()),
    ];
    cx.executor().advance_clock(Duration::from_secs(3));
    settle(handle, cx);
    assert_eq!(urls(&ws), both, "written a while after the edit");

    paste_url(&view, "http://b-edited/more", handle, cx);
    let closed = VisualTestContext::from_window(handle.into(), cx).simulate_close();
    assert!(closed);
    assert!(
        view.read_with(cx, |v, _| v.wb.dialog.is_none()),
        "quitting asks nothing"
    );
    let more = "http://b-edited/more".to_owned();
    assert_eq!(urls(&ws), [both[0].clone(), (b.clone(), more.clone())]);

    let (handle, view) = open(Workspace::open(root).unwrap(), cx);
    let (url, dirty) = view.read_with(cx, |v, _| {
        let open = v.wb.open.as_ref().unwrap();
        (open.draft.url.clone(), open.dirty())
    });
    assert_eq!((url, dirty), (more.clone(), true));
    assert_eq!(ws.load_request(&b).unwrap().url, "", "file untouched");
    show(&view, a.clone(), handle, cx);
    assert_eq!(draft(&view, cx).url, "http://a-edited");
    // Saved, a request's edits are no longer kept; the other's still are.
    press("secondary-s", handle, cx);
    view.update(cx, |v, _| v.wb.keep_drafts());
    assert_eq!(urls(&ws), [(b, more)]);
}

/// Editing keeps the tab, and switching away never asks; closing an edited tab does,
/// with it in front.
#[gpui_kit::test]
fn tabs_keep_unsaved_edits_and_ask_only_when_closing(cx: &mut TestAppContext) {
    let ws = fresh("tabs");
    for name in ["a", "b", "c"] {
        ws.create_request(&ws.collections(), name).unwrap();
    }
    let b = ws.request_path("b").unwrap();
    let (handle, view) = open(ws, cx);
    let tabs = |cx: &mut TestAppContext| -> Vec<String> {
        view.read_with(cx, |v, _| {
            v.wb.tabs.iter().map(|t| v.wb.name_of(&t.path)).collect()
        })
    };
    click_id(("row", row(&view, "a", cx)), handle, cx);
    // A plain click previews: the next one reuses the tab instead of piling them up.
    click_id(("row", row(&view, "b", cx)), handle, cx);
    assert_eq!(tabs(cx), ["b"]);
    paste_url(&view, "http://edited", handle, cx);
    click_id(("row", row(&view, "c", cx)), handle, cx);
    assert_eq!(tabs(cx), ["b", "c"]);
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
    let dirty = view.read_with(cx, |v, _| {
        (0..v.wb.tabs.len()).filter(|&i| v.wb.tab_dirty(i)).count()
    });
    assert_eq!(
        dirty, 1,
        "b's tab keeps its unsaved dot while c is in front"
    );
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("tab-bar").click(0usize, cx)
    })
    .unwrap();
    settle(handle, cx);
    assert_eq!(draft(&view, cx).url, "http://edited");

    cx.update_window(handle.into(), |_, window, cx| {
        window.within("tab-bar").click(1usize, cx)
    })
    .unwrap();
    settle(handle, cx);
    let kept: Vec<_> = view.read_with(cx, |v, _| {
        v.wb.drafts().into_iter().map(|(p, _)| p).collect()
    });
    assert_eq!(kept, std::slice::from_ref(&b));
    // Closing the edited tab asks, with it in front so Save saves what's shown.
    click_id(("close-tab", 0usize), handle, cx);
    assert_eq!(draft(&view, cx).url, "http://edited");
    click("unsaved-discard", handle, cx);
    assert_eq!(tabs(cx), ["c"]);
    let file = view.read_with(cx, |v, _| v.wb.ws.load_request(&b).unwrap().url);
    assert_eq!(file, "", "file untouched");
    // A clean tab closes without asking.
    press("secondary-w", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.tabs.is_empty() && v.wb.open.is_none()));
}

/// What an MCP client or a git pull wrote while the user was in another window shows when
/// the window is back; unsaved typing survives, and the user is told.
#[gpui_kit::test]
fn edits_made_while_away_show_up_when_the_window_regains_focus(cx: &mut TestAppContext) {
    let (handle, view, path) = with_request("refocus", cx);
    let ws = view.read_with(cx, |v, _| v.wb.ws.clone());
    let external = |url: &str| {
        let req = Request {
            url: url.into(),
            ..Default::default()
        };
        ws.save_request(&path, &req).unwrap();
        ws.save_env(Some("dev"), &[KeyValue::new("host", url)], &[])
            .unwrap();
        ws.create_request(&ws.collections(), url.trim_start_matches("http://"))
            .unwrap();
    };
    external("http://first");
    refocus(handle, cx);
    assert_eq!(draft(&view, cx).url, "http://first");
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.vars["host"].clone()),
        "http://first"
    );
    assert!(rows(&view, cx).contains(&"first".to_owned()));

    paste_url(&view, "http://first/mine", handle, cx);
    external("http://second");
    refocus(handle, cx);
    assert_eq!(draft(&view, cx).url, "http://first/mine");
    assert!(view.read_with(cx, |v, _| v.wb.status.contains("changed on disk")));
    assert!(rows(&view, cx).contains(&"second".to_owned()));
}

/// The git round trip with nothing to click: leaving the window writes the workspace
/// files, coming back reads what a pull changed, and when both sides changed the user
/// picks.
#[gpui_kit::test]
fn the_workspace_files_follow_the_window_in_and_out(cx: &mut TestAppContext) {
    let (handle, view, file) = with_request("files-sync", cx);
    let root = view.read_with(cx, |v, _| v.wb.ws.root.clone());
    let env = root.join("environments/dev.toml");
    let read = || std::fs::read_to_string(&file).unwrap();
    assert!(file.exists() && env.exists(), "written on start");

    paste_url(&view, "http://mine.test", handle, cx);
    press("secondary-s", handle, cx);
    leave(handle, cx);
    assert!(read().contains("http://mine.test"));

    std::fs::write(&file, "url = 'http://pulled.test'\n").unwrap();
    std::fs::remove_file(&env).unwrap();
    refocus(handle, cx);
    assert_eq!(draft(&view, cx).url, "http://pulled.test");
    assert!(
        view.read_with(cx, |v, _| v.wb.envs.is_empty()),
        "deleted by the pull"
    );

    std::fs::write(&file, "url = 'http://theirs.test'\n").unwrap();
    paste_url(&view, "http://pulled.test/ours", handle, cx);
    press("secondary-s", handle, cx);
    leave(handle, cx);
    assert!(
        read().contains("theirs"),
        "nothing moves until the user picks"
    );
    cx.update_window(handle.into(), |_, window, _| window.activate_window())
        .unwrap();
    settle(handle, cx);
    click("sync-files", handle, cx);
    assert_eq!(draft(&view, cx).url, "http://theirs.test");
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
}

fn screen(w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(0.), px(0.)), size(px(w), px(h)))
}

/// The default window on a screen it doesn't fit (Windows at 175%: the status bar went
/// under the taskbar) starts maximized; on one it fits, it doesn't. Once un-maximized
/// and saved, it comes back as it was.
#[gpui_kit::test]
fn a_window_too_big_for_the_screen_is_maximized_once(_: &mut TestAppContext) {
    let first = |w, h| {
        matches!(
            window_bounds(None, screen(w, h)),
            WindowBounds::Maximized(_)
        )
    };
    assert!(first(1164.0, 907.0));
    assert!(!first(1920.0, 1080.0));
    let saved = WindowPlace {
        x: 130.0,
        y: 124.0,
        width: WINDOW_SIZE[0],
        height: WINDOW_SIZE[1],
        ..Default::default()
    };
    let again = window_bounds(Some(saved), screen(1164.0, 907.0));
    assert!(
        matches!(again, WindowBounds::Windowed(_)),
        "left as the user left it"
    );
}

/// Maximized or full screen, the window is saved with its size from before, which it
/// comes back to when un-maximized.
#[gpui_kit::test]
fn a_maximized_window_is_saved_with_its_size_from_before(_: &mut TestAppContext) {
    let normal = Bounds::new(point(px(1440.), px(414.)), size(px(900.), px(600.)));
    let place = place_of(WindowBounds::Maximized(normal));
    assert_eq!(
        place,
        WindowPlace {
            x: 1440.0,
            y: 414.0,
            width: 900.0,
            height: 600.0,
            maximized: true,
            fullscreen: false,
        }
    );
    let any = screen(2240.0, 1240.0);
    assert_eq!(
        window_bounds(Some(place), any),
        WindowBounds::Maximized(normal)
    );
    let full = place_of(WindowBounds::Fullscreen(normal));
    assert!(full.fullscreen && !full.maximized);
    assert_eq!(
        window_bounds(Some(full), any),
        WindowBounds::Fullscreen(normal)
    );
    let back = place_of(WindowBounds::Windowed(normal));
    assert_eq!(
        window_bounds(Some(back), any),
        WindowBounds::Windowed(normal)
    );
}

/// On a Mac the content runs under the title bar: the sidebar starts below the traffic
/// lights, and with it hidden the tabs start to their right.
#[gpui_kit::test]
fn the_merged_title_bar_keeps_clear_of_the_traffic_lights(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("title-bar", cx);
    let top = |cx: &mut TestAppContext| f32::from(bounds("sidebar-collections", handle, cx).top());
    assert!(top(cx) < TITLE_BAR, "elsewhere the window has its own bar");
    edit(&view, handle, cx, |v| v.chrome.in_title_bar = true);
    assert!(top(cx) >= TITLE_BAR, "{}", top(cx));
    edit(&view, handle, cx, |v| v.wb.hide_sidebar = true);
    let left = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.find("sidebar-toggle").bounds().left()
        })
        .unwrap();
    assert!(f32::from(left) >= TRAFFIC_LIGHTS, "{left:?}");
}

/// Without the system's title bar the top row is one: the window's buttons at its end, a
/// stretch to move it by beside them, and nothing else under them, whatever is up there.
#[gpui_kit::test]
fn a_window_without_a_title_bar_has_its_own_buttons(cx: &mut TestAppContext) {
    let (handle, view, r) = with_request("frameless", cx);
    let shown = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
            .unwrap()
    };
    assert!(!shown("window-close", cx), "the system's has them");
    hide_title_bar(&view, handle, cx);
    let top = |row: &str, cx: &mut TestAppContext| {
        let [min, max, close, end] = [
            "window-minimize",
            "window-maximize",
            "window-close",
            "window-handle",
        ]
        .map(|id| bounds(id, handle, cx));
        assert_eq!((close.right(), close.top()), (px(1200.), px(0.)), "{row}");
        assert_eq!((min.right(), max.right()), (max.left(), close.left()));
        assert_eq!(close.bottom(), end.bottom(), "{row}: the row's height");
        (min, end)
    };
    let (min, end) = top("tabs", cx);
    assert_eq!(end.left(), min.left() - px(WINDOW_HANDLE));

    edit(&view, handle, cx, |v| v.wb.hide_sidebar = true);
    top("tabs beside the environment", cx);
    let env = bounds("env-picker", handle, cx);
    let end = bounds("window-handle", handle, cx);
    assert!(env.right() <= end.left(), "{env:?} {end:?}");

    let dir = r.parent().unwrap().to_owned();
    edit(&view, handle, cx, |v| v.wb.open_folder_editor(dir));
    let (_, end) = top("chips", cx);
    let tabs = bounds("sidebar-toggle", handle, cx);
    assert!(tabs.top() >= end.bottom() - px(1.), "{tabs:?} {end:?}");

    edit(&view, handle, cx, |v| v.wb.quick_look = true);
    let (panel, close) = (
        bounds("ql-close", handle, cx),
        bounds("window-close", handle, cx),
    );
    assert!(panel.top() >= close.bottom(), "{panel:?} {close:?}");
}

/// The system's buttons work while a dialog is open, and so do the window's own. A folder
/// page's unsaved edits are still asked about first.
#[cfg(not(windows))]
#[gpui_kit::test]
fn the_windows_own_close_button_works_over_a_dialog_and_asks_as_ever(cx: &mut TestAppContext) {
    let (handle, view, r) = with_request("frameless-close", cx);
    hide_title_bar(&view, handle, cx);
    let dir = r.parent().unwrap().to_owned();
    edit(&view, handle, cx, |v| {
        v.wb.open_folder_editor(dir);
        v.wb.folders[0].folder.description = "unsaved".into();
    });
    click("window-close", handle, cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.folders[0].confirm_discard),
        "asked"
    );
    edit(&view, handle, cx, |v| {
        v.wb.folders.clear();
        v.wb.settings = true;
    });
    cx.update_window(handle.into(), |_, window, cx| {
        window.click("window-close", cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

/// Seen in the other edition on Windows: a request's name drawn over the folders before
/// it. Short of room the folders give way, the outermost first.
#[gpui_kit::test]
fn a_requests_name_and_its_folders_fit_side_by_side(cx: &mut TestAppContext) {
    let ws = fresh("title-row");
    let mut dir = ws.collections();
    for name in ["forecastmarket", "wallet", "transactions by account"] {
        dir = ws.create_folder(&dir, name).unwrap();
    }
    let r = ws.create_request(&dir, "engine").unwrap();
    for (w, h) in [(1200., 800.), (720., 480.)] {
        let (handle, view) = open_sized(ws.clone(), size(px(w), px(h)), cx);
        show(&view, r.clone(), handle, cx);
        let (folders, name) = (
            bounds("request-folders", handle, cx),
            bounds("request-name", handle, cx),
        );
        assert!(folders.right() <= name.left(), "{w}: {folders:?} {name:?}");
        assert!(folders.size.width > px(40.), "{w}: {folders:?}");
        assert!(folders.size.height < px(24.), "{w}: one line, {folders:?}");
        let code = bounds("code", handle, cx);
        assert!(name.right() <= code.left(), "{w}: {name:?} {code:?}");
        let last = bounds(("crumb", 2usize), handle, cx);
        assert!(last.right() <= name.left(), "{w}: {last:?} {name:?}");
    }
}

/// Import is where a first-time user looks: on the sidebar's toolbar and in the empty
/// tree.
#[gpui_kit::test]
fn import_is_offered_on_the_toolbar_and_in_the_empty_tree(cx: &mut TestAppContext) {
    let (handle, view) = open(fresh("import-offer"), cx);
    for id in ["import", "empty-import"] {
        edit(&view, handle, cx, |v| v.wb.dialog = None);
        click(id, handle, cx);
        assert!(
            view.read_with(cx, |v, _| matches!(v.wb.dialog, Some(Dialog::Paste { .. }))),
            "{id}"
        );
    }
}

/// The runner is a chip, lit while it covers the requests. Opening a request hides it
/// with its results kept, the chip brings it back, Ctrl+Tab goes from it to the first
/// tab, and × closes it.
#[gpui_kit::test]
fn the_runner_waits_behind_its_chip_while_a_request_is_open(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("runner-chip", cx);
    edit(&view, handle, cx, |v| {
        let root = v.wb.ws.collections();
        v.wb.open_runner(root);
    });
    let runner = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.runner_in_front());
    assert!(runner(cx) && !tab_selected(0, handle, cx));
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("tab-bar").click(0usize, cx)
    })
    .unwrap();
    settle(handle, cx);
    assert!(!runner(cx) && tab_selected(0, handle, cx));
    assert!(
        view.read_with(cx, |v, _| v.wb.runner.is_some()),
        "kept behind the chip"
    );
    click("runner-chip", handle, cx);
    assert!(runner(cx) && !tab_selected(0, handle, cx));
    press("ctrl-tab", handle, cx);
    assert!(!runner(cx) && tab_selected(0, handle, cx));
    click("runner-chip-close", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.runner.is_none()));
    assert!(!found("runner-chip", handle, cx));
}

/// Cmd+Shift+T brings back the tab closed last, with its request.
#[gpui_kit::test]
fn reopen_tab_brings_back_the_last_one_closed(cx: &mut TestAppContext) {
    let (handle, view, r) = with_request("reopen", cx);
    press("secondary-w", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.tabs.is_empty()));
    press("secondary-shift-t", handle, cx);
    assert_eq!(open_path(&view, cx), Some(r));
    assert_eq!(view.read_with(cx, |v, _| v.wb.tabs.len()), 1);
}

/// Cmd+E is the way to the variables of the environment in use: it opens that
/// environment's editor on screen, not only its state.
#[gpui_kit::test]
fn cmd_e_opens_the_active_environment_on_screen(cx: &mut TestAppContext) {
    let (handle, view, _) = with_request("cmd-e", cx);
    press("secondary-e", handle, cx);
    let env = view.read_with(cx, |v, _| v.wb.env_editor.as_ref().map(|e| e.env.clone()));
    assert_eq!(env, Some(Some("dev".into())));
    assert!(found("env-secrets-eye", handle, cx));
}

/// The RAM reading grows a digit now and then; the path beside it must not shift when it
/// does, or the status bar twitches while nothing was touched.
#[gpui_kit::test]
fn the_ram_reading_keeps_its_width_as_it_grows(cx: &mut TestAppContext) {
    struct Readings;
    impl Render for Readings {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let cell = |(ix, mb)| {
                let cell = crate::chrome::ram_cell(mb).id(("ram", ix));
                div().flex().child(cell.test_support())
            };
            div().children([9., 99., 100., 1000.].into_iter().enumerate().map(cell))
        }
    }
    cx.update(gpui_kit::init);
    let handle = cx.open_window(size(px(400.), px(300.)), |window, cx| {
        let readings = cx.new(|_| Readings);
        Root::new(readings, window, cx)
    });
    settle(handle, cx);
    let widths = cx
        .update_window(handle.into(), |_, window, _| {
            [0usize, 1, 2, 3].map(|ix| window.find(("ram", ix)).bounds().size.width)
        })
        .unwrap();
    assert!(widths[0] > px(40.), "{widths:?}");
    assert_eq!(widths, [widths[0]; 4]);
}

/// An icon that isn't in the assets is drawn as nothing, with no error: its button is
/// there, blank.
#[test]
fn every_icon_the_window_uses_is_in_its_assets() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
    let mut missing = std::collections::BTreeSet::new();
    let mut found = 0;
    for file in std::fs::read_dir(dir).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for used in text.split("Lucide::").skip(1) {
            let name = used.split(|c: char| !c.is_alphanumeric()).next().unwrap();
            let mut file = String::new();
            for c in name.chars() {
                let digit = c.is_ascii_digit() && !file.ends_with(|c: char| c.is_ascii_digit());
                if !file.is_empty() && (c.is_uppercase() || digit) {
                    file.push('-');
                }
                file.push(c.to_ascii_lowercase());
            }
            found += 1;
            if !matches!(
                crate::Assets.load(&format!("icons/{file}.svg")),
                Ok(Some(_))
            ) {
                missing.insert(name.to_owned());
            }
        }
    }
    assert!(found > 40, "{found}");
    assert!(missing.is_empty(), "{missing:?}");
}

/// A stream's or RPC's kind is an icon with its name, as in the egui edition: its name
/// spelled out wrapped onto two lines and ran into the row below.
#[gpui_kit::test]
fn every_kind_of_request_keeps_to_its_own_row_in_the_tree(cx: &mut TestAppContext) {
    let ws = fresh("badges");
    for (name, method) in [
        ("a", "GRAPHQL"),
        ("b", "GET"),
        ("c", "SOCKETIO"),
        ("d", "DELETE"),
    ] {
        let req = Request {
            method: method.into(),
            url: "https://api.test/".into(),
            ..Default::default()
        };
        ws.save_request(&ws.collections().join(format!("{name}.toml")), &req)
            .unwrap();
    }
    let (handle, _) = open(ws, cx);
    let id = |m: &str| gpui_kit::SharedString::from(format!("method-{m}"));
    let labels: Vec<Bounds<Pixels>> = ["GRAPHQL", "GET", "SOCKETIO", "DELETE"]
        .map(|m| bounds(id(m), handle, cx))
        .to_vec();
    for pair in labels.windows(2) {
        assert!(pair[0].bottom() <= pair[1].top(), "{labels:?}");
    }
    assert!(labels.iter().all(|l| l.size.height < px(24.)), "{labels:?}");
    let named = |m: &str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            window.find(id(m)).label().map(str::to_owned)
        })
        .unwrap()
    };
    assert_eq!(named("GRAPHQL", cx).as_deref(), Some("GraphQL"));
    assert_eq!(named("SOCKETIO", cx).as_deref(), Some("Socket.IO"));
    assert_eq!(named("GET", cx), None);
}
