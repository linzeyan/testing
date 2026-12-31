use std::path::PathBuf;

use apitool_core::model::{
    Auth, AwsV4, Body, EdgeGrid, Folder, Grant, Hawk, Jwt, KeyValue, Ntlm, OAuth1, OAuth2, Request,
    Scope,
};
use apitool_core::stream::Event;
use apitool_core::workbench::dialogs::{Dialog, NameKind};
use apitool_core::workbench::tabs::{ReqTab, ScriptTab};
use gpui_kit::base::Root;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, ClipboardItem, ElementId, Entity, EntityId, Modifiers, Pixels,
    SharedString, TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};

use super::auth::{edit_draft, found, pick, tab};
use super::{
    click, click_id, click_label, draft, open, open_sized, paste_url, press, row, settle, show,
    type_into, workspace,
};
use crate::settings::Field;
use crate::window::ApiWindow;

type Handle = WindowHandle<Root>;

const BEARER: usize = 2;

fn id(name: &str) -> SharedString {
    SharedString::from(name.to_owned())
}

fn bounds(target: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> Bounds<Pixels> {
    let target = target.into();
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.find(target).bounds()
    })
    .unwrap()
}

fn input_bounds(input: EntityId, handle: Handle, cx: &mut TestAppContext) -> Bounds<Pixels> {
    bounds(("input", input), handle, cx)
}

/// Where the text `text` was painted, among the texts tests can read.
fn text_at(
    handle: Handle,
    cx: &mut TestAppContext,
    pick: impl Fn(&str, Bounds<Pixels>) -> bool,
) -> Option<Bounds<Pixels>> {
    cx.update_window(handle.into(), |_, window, cx| {
        window.render_frame(cx);
        (gpui_kit::base::test_support::texts(window).iter())
            .find(|t| t.visible() && pick(t.text(), t.bounds()))
            .map(|t| t.bounds())
    })
    .unwrap()
}

fn shows(needle: &str, handle: Handle, cx: &mut TestAppContext) -> bool {
    text_at(handle, cx, |t, _| t.contains(needle)).is_some()
}

fn disabled(target: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> bool {
    let target = target.into();
    cx.update_window(handle.into(), |_, window, _| {
        window.find(target).disabled().unwrap_or(false)
    })
    .unwrap()
}

/// Selects everything in `input` and types `text` over it.
fn retype(input: EntityId, text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", input), cx);
        window.press("secondary-a", cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(handle, cx);
}

fn paste_into(input: EntityId, text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", input), cx);
        window.press("secondary-a", cx);
        window.press("secondary-v", cx);
    })
    .unwrap();
    settle(handle, cx);
}

fn on_request(
    name: &str,
    url: &str,
    edit: impl FnOnce(&mut Request),
    cx: &mut TestAppContext,
) -> (Handle, Entity<ApiWindow>, PathBuf) {
    let (ws, path) = workspace(name, url);
    let mut req = ws.load_request(&path).unwrap();
    edit(&mut req);
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    (handle, view, path)
}

fn kv_field(
    view: &Entity<ApiWindow>,
    table: fn(&ApiWindow) -> &Entity<crate::kv::KvTable>,
    row: Option<usize>,
    col: usize,
    cx: &mut TestAppContext,
) -> EntityId {
    view.read_with(cx, |v, cx| table(v).read(cx).field(row, col))
}

fn click_row(name: &str, view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) {
    let ix = row(view, name, cx);
    click_id(("row", ix), handle, cx);
}

/// Waits for the workbench's background (a connection, a send) to get to `done`.
fn wait(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
    done: impl Fn(&ApiWindow) -> bool,
) {
    for _ in 0..500 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(250));
        settle(handle, cx);
        if view.read_with(cx, |v, _| done(v)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let events = view.read_with(cx, |v, _| v.wb.stream.as_ref().map(|s| s.events()));
    panic!("timed out; events: {events:?}");
}

fn events(v: &ApiWindow) -> Vec<Event> {
    (v.wb.stream.as_ref())
        .map(|s| s.events().into_iter().map(|(_, e)| e).collect())
        .unwrap_or_default()
}

/// Filled rows lose their hints; titles over the columns keep saying which is which, each
/// where its column's text starts.
#[gpui_kit::test]
fn a_filled_table_keeps_its_column_titles(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("titles", "https://example.test/users", |_| {}, cx);
    tab(&view, ReqTab::Headers, handle, cx);
    assert!(
        !found(id("headers-title-key"), handle, cx),
        "an empty table has its hints"
    );
    edit_draft(&view, handle, cx, |d| {
        d.headers = vec![KeyValue::new("X-A", "1")]
    });
    let inset = gpui_kit::component::Size::Small.input_px() + px(1.);
    for (title, col) in [("headers-title-key", 0), ("headers-title-value", 1)] {
        let field = kv_field(&view, |v| &v.headers, Some(0), col, cx);
        let text = input_bounds(field, handle, cx).left() + inset;
        let title = bounds(id(title), handle, cx).left();
        assert!((title - text).abs() < px(1.), "{title:?} {text:?}");
    }
    assert!(found(id("headers-title-description"), handle, cx));
}

/// Key/value rows reorder by their grip, as Postman's do: the order is what a later
/// variable overrides and what's sent. The row moves whole (ticked or not, its
/// description), never below the blank row, and the rows from above line up with the
/// table's columns.
#[gpui_kit::test]
fn a_key_value_row_is_dragged_to_a_new_place(cx: &mut TestAppContext) {
    let (ws, _) = workspace("kv-drag", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let folder = Folder {
        scope: Scope {
            headers: vec![KeyValue::new("base", "v")],
            ..Default::default()
        },
        ..Default::default()
    };
    ws.save_folder(&api, &folder).unwrap();
    let path = ws.create_request(&api, "r").unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let kv = |k: &str, on: bool| KeyValue {
        enabled: on,
        description: format!("about {k}"),
        ..KeyValue::new(k, "v")
    };
    edit_draft(&view, handle, cx, |d| {
        d.headers = vec![kv("a", true), kv("b", false), kv("c", true)]
    });
    tab(&view, ReqTab::Headers, handle, cx);
    let keys = |cx: &mut TestAppContext| -> Vec<(String, bool, String)> {
        (draft(&view, cx).headers.iter())
            .map(|r| (r.key.clone(), r.enabled, r.description.clone()))
            .collect()
    };
    let want = |order: [(&str, bool); 3]| -> Vec<(String, bool, String)> {
        (order.into_iter())
            .map(|(k, on)| (k.to_owned(), on, format!("about {k}")))
            .collect()
    };
    // One grip per row of its own: the blank row and the inherited one have none.
    let grips = (0..4)
        .filter(|i| found((id("headers-grip"), *i), handle, cx))
        .count();
    assert_eq!(grips, 3);
    let drag = |from: usize, onto: ElementId, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.drag_to((id("headers-grip"), from), onto, cx)
        })
        .unwrap();
        settle(handle, cx);
    };
    drag(0, (id("headers-row"), 1).into(), cx);
    assert_eq!(keys(cx), want([("b", false), ("a", true), ("c", true)]));
    drag(2, (id("headers-row"), 0).into(), cx);
    assert_eq!(keys(cx), want([("c", true), ("b", false), ("a", true)]));
    // Onto the inherited row: last, the blank row still after it.
    drag(0, (id("headers-override"), 0).into(), cx);
    assert_eq!(keys(cx), want([("b", false), ("a", true), ("c", true)]));
    // Its cell is drawn as a field is, text inset alike.
    let base = text_at(handle, cx, |t, _| t == "base").expect("the inherited row");
    let key = kv_field(&view, |v| &v.headers, Some(0), 0, cx);
    let left = input_bounds(key, handle, cx).left();
    assert_eq!(base.left(), left);
    assert_eq!(
        draft(&view, cx).headers.len(),
        3,
        "the inherited one isn't copied"
    );
    // Override copies it in, and the request's own row hides the one from above.
    click_id((id("headers-override"), 0usize), handle, cx);
    assert_eq!(draft(&view, cx).headers[3].key, "base");
    assert!(!found((id("headers-override"), 0usize), handle, cx));
}

/// A path field with its file button takes one row: it once took all the height left and
/// pushed what follows to the bottom.
#[gpui_kit::test]
fn a_file_field_takes_one_row(cx: &mut TestAppContext) {
    let (ws, _) = workspace("file-field", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    press("secondary-,", handle, cx);
    click_id(("settings-tab", 1usize), handle, cx);
    let input = |f: Field, cx: &mut TestAppContext| {
        view.read_with(cx, |v, _| v.settings_ui.input(f).unwrap().entity_id())
    };
    let ca = input_bounds(input(Field::CaFile, cx), handle, cx);
    let cert = input_bounds(input(Field::ClientCert, cx), handle, cx);
    assert!(cert.top() - ca.bottom() < px(40.), "{ca:?} then {cert:?}");
}

/// Bulk Edit takes what devtools shows, a `//` line switched off, and a row that stays
/// keeps its description; Key-Value Edit goes back to the table.
#[gpui_kit::test]
fn bulk_edit_takes_pasted_lines_and_keeps_descriptions(cx: &mut TestAppContext) {
    let user = |name: &str| KeyValue {
        description: "who is asking".into(),
        ..KeyValue::new("x-user", name)
    };
    let (handle, view, _) = on_request(
        "bulk-desc",
        "https://example.test/users",
        |r| r.headers = vec![user("bob")],
        cx,
    );
    tab(&view, ReqTab::Headers, handle, cx);
    click_id(id("headers-bulk"), handle, cx);
    let bulk = view.read_with(cx, |v, cx| v.headers.read(cx).bulk().unwrap());
    let text = cx
        .update_window(handle.into(), |_, window, _| {
            window.find(("input", bulk)).value().map(str::to_owned)
        })
        .unwrap();
    assert_eq!(text.as_deref(), Some("x-user: bob"));
    retype(bulk, "x-user: alice\n//x-debug: 1", handle, cx);
    let debug = KeyValue {
        enabled: false,
        ..KeyValue::new("x-debug", "1")
    };
    assert_eq!(draft(&view, cx).headers, [user("alice"), debug]);
    click_id(id("headers-bulk"), handle, cx);
    let bulk = view.read_with(cx, |v, cx| v.headers.read(cx).bulk());
    assert_eq!(bulk, None, "back to the table");
}

/// Header names complete while typed, Enter taking the first, and a Content-Type's value
/// completes to media types; a query parameter isn't a header.
#[gpui_kit::test]
fn header_names_and_content_types_complete_while_typing(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("hdr-complete", "https://example.test/users", |_| {}, cx);
    tab(&view, ReqTab::Headers, handle, cx);
    let blank = kv_field(&view, |v| &v.headers, None, 0, cx);
    type_into(blank, "content-t", handle, cx);
    assert!(found((id("headers-hint"), 0usize), handle, cx));
    press("enter", handle, cx);
    assert_eq!(draft(&view, cx).headers[0].key, "Content-Type");
    let value = kv_field(&view, |v| &v.headers, Some(0), 1, cx);
    type_into(value, "json", handle, cx);
    click_id((id("headers-hint"), 0usize), handle, cx);
    assert_eq!(draft(&view, cx).headers[0].value, "application/json");
    tab(&view, ReqTab::Params, handle, cx);
    let blank = kv_field(&view, |v| &v.params, None, 0, cx);
    type_into(blank, "acc", handle, cx);
    assert!(!found((id("params-hint"), 0usize), handle, cx));
}

/// Under the table, folded away, what Send adds: they explain the Timeline without
/// crowding the table. A credential stays masked, as on the Auth tab (the screen may be
/// shared); what only says what will go there isn't. Each sits in the table's columns.
#[gpui_kit::test]
fn the_headers_tab_lists_what_send_adds(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request(
        "auto-headers",
        "http://api.test/a",
        |r| {
            r.auth = Auth::Bearer {
                token: "t0k".into(),
            }
        },
        cx,
    );
    tab(&view, ReqTab::Headers, handle, cx);
    assert!(!shows("from Auth", handle, cx), "folded");
    click("auto-headers", handle, cx);
    assert!(shows("from Auth", handle, cx));
    assert!(!shows("t0k", handle, cx));
    // Each cell is drawn as a field is, text inset alike.
    for (text, col) in [("host", 0), ("api.test", 1)] {
        let at = text_at(handle, cx, |t, _| t == text).unwrap();
        let field = kv_field(&view, |v| &v.headers, None, col, cx);
        assert_eq!(at.left(), input_bounds(field, handle, cx).left(), "{text}");
    }
    edit_draft(&view, handle, cx, |d| {
        d.auth = Auth::Digest {
            username: "u".into(),
            password: "p".into(),
        }
    });
    assert!(shows("Digest … (", handle, cx));
    click("auto-headers-change", handle, cx);
    let settings = view.read_with(cx, |v, _| (v.wb.settings, v.wb.settings_tab));
    assert!(settings.0 && settings.1 == apitool_core::workbench::tabs::SettingsTab::Network);
}

/// A `:name` in the URL gets a row on Params whose value goes with the request, while the
/// URL keeps the name.
#[gpui_kit::test]
fn path_variables_appear_with_the_url_and_take_values(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("pathvars", "https://example.test/users", |_| {}, cx);
    paste_url(&view, "{{host}}/users/:id", handle, cx);
    let rows = view.read_with(cx, |v, cx| v.path_vars.read(cx).rows(cx));
    assert_eq!(rows, [KeyValue::new("id", "")]);
    let value = kv_field(&view, |v| &v.path_vars, Some(0), 1, cx);
    type_into(value, "{{uid}}", handle, cx);
    assert_eq!(draft(&view, cx).path_vars, [KeyValue::new("id", "{{uid}}")]);
    assert_eq!(
        draft(&view, cx).url,
        "{{host}}/users/:id",
        "the URL keeps the name"
    );
}

/// The URL's query and the Params table are one: typed in either shows in the other; a
/// description stays in the table, and an unticked row leaves the URL but not the table.
#[gpui_kit::test]
fn url_query_and_params_table_stay_in_sync(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("params-sync", "https://example.test/users", |_| {}, cx);
    paste_url(&view, "http://x/a?page=2&q=b", handle, cx);
    assert_eq!(
        draft(&view, cx).params,
        [KeyValue::new("page", "2"), KeyValue::new("q", "b")]
    );
    let blank = kv_field(&view, |v| &v.params, None, 0, cx);
    type_into(blank, "debug", handle, cx);
    assert_eq!(draft(&view, cx).url, "http://x/a?page=2&q=b&debug");
    let about = kv_field(&view, |v| &v.params, Some(0), 2, cx);
    type_into(about, "1-based", handle, cx);
    assert_eq!(draft(&view, cx).params[0].description, "1-based");
    assert_eq!(draft(&view, cx).url, "http://x/a?page=2&q=b&debug");
    click_id((id("params-on"), 0usize), handle, cx);
    assert_eq!(draft(&view, cx).url, "http://x/a?q=b&debug");
    assert_eq!(draft(&view, cx).params.len(), 3);
}

/// A curl command pasted into the URL becomes the request: its method, URL, headers and
/// form body, the line continuations of a copied one included.
#[gpui_kit::test]
fn pasting_a_curl_command_into_the_url_imports_it(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("curl-full", "https://example.test/users", |_| {}, cx);
    let url = view.read_with(cx, |v, _| v.url.entity_id());
    paste_into(
        url,
        "curl 'https://api.test/x?a=1' \\\n  -H 'accept: text/plain' \\\n  --data-raw 'k=v'",
        handle,
        cx,
    );
    let d = draft(&view, cx);
    assert_eq!(
        (d.method.as_str(), d.url.as_str()),
        ("POST", "https://api.test/x?a=1")
    );
    assert_eq!(d.headers, [KeyValue::new("accept", "text/plain")]);
    assert_eq!(
        d.body,
        Body::Form {
            fields: vec![KeyValue::new("k", "v")]
        }
    );
}

/// Picks `method` from the method menu, as a user does.
fn pick_method(method: &str, handle: Handle, cx: &mut TestAppContext) {
    use apitool_core::model::METHODS;
    click("method", handle, cx);
    let at = METHODS.iter().position(|m| *m == method).unwrap();
    let graphql = METHODS.iter().position(|m| *m == "GRAPHQL").unwrap();
    let ix = at + usize::from(at >= graphql);
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(ix, cx)
    })
    .unwrap();
    settle(handle, cx);
}

/// Each kind of request shows the tabs it uses and no others: a WebSocket's Body went
/// out on its handshake, gRPC's Params broke the call's path, and streams had Scripts
/// that never run. A body from another kind doesn't come along either.
#[gpui_kit::test]
fn each_kind_shows_the_tabs_it_uses_and_drops_what_it_cannot_send(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("kind-tabs", "https://example.test/users", |_| {}, cx);
    let tab_at = |label: &str, cx: &mut TestAppContext| {
        let pane = bounds("request-pane", handle, cx);
        text_at(handle, cx, |t, b| t == label && pane.contains(&b.center()))
    };
    tab(&view, ReqTab::Scripts, handle, cx);
    pick_method("WS", handle, cx);
    for gone in ["Body", "Scripts", "Asserts"] {
        assert!(tab_at(gone, cx).is_none(), "WS: {gone}");
    }
    assert!(found(id("ws-encoding"), handle, cx) || tab_at("Params", cx).is_some());
    pick_method("MQTT", handle, cx);
    assert!(tab_at("Topics", cx).is_some());
    assert!(tab_at("Scripts", cx).is_none() && tab_at("Params", cx).is_none());
    pick_method("SOCKETIO", handle, cx);
    assert!(tab_at("Auth payload", cx).is_some() && tab_at("Vars", cx).is_none());
    pick_method("GRPC", handle, cx);
    for shown in ["Message", "Metadata", "Scripts"] {
        assert!(tab_at(shown, cx).is_some(), "gRPC: {shown}");
    }
    assert!(tab_at("Params", cx).is_none());
    assert!(disabled("send", handle, cx), "nothing to call yet");
    edit_draft(&view, handle, cx, |d| d.rpc = "pkg.Svc/Get".into());
    assert!(!disabled("send", handle, cx));
    pick_method("GRAPHQL", handle, cx);
    let (query, params) = (tab_at("Query", cx).unwrap(), tab_at("Params", cx).unwrap());
    assert!(query.left() < params.left(), "the query comes first");
    pick_method("WS", handle, cx);
    assert_eq!(draft(&view, cx).body, Body::None);
}

/// Another kind of request opens on its main tab, not on the tab read in the last one (a
/// gRPC call on Message, not Metadata); between HTTP requests the tab stays.
#[gpui_kit::test]
fn another_kind_of_request_opens_on_its_main_tab(cx: &mut TestAppContext) {
    let (ws, _) = workspace("kind-tab", "https://example.test/users");
    let top = ws.collections();
    let [_, _, call] = ["a", "b", "call"].map(|n| ws.create_request(&top, n).unwrap());
    let grpc = Request {
        method: "GRPC".into(),
        ..Default::default()
    };
    ws.save_request(&call, &grpc).unwrap();
    let (handle, view) = open(ws, cx);
    let req_tab = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.req_tab);
    click_row("a", &view, handle, cx);
    tab(&view, ReqTab::Headers, handle, cx);
    click_row("b", &view, handle, cx);
    assert!(req_tab(cx) == ReqTab::Headers, "HTTP to HTTP");
    click_row("call", &view, handle, cx);
    assert!(req_tab(cx) == ReqTab::Body, "gRPC's Message");
    click_row("b", &view, handle, cx);
    assert!(req_tab(cx) == ReqTab::Params);
}

/// Clicking a body type or an auth type changes nothing saved, so it isn't an edit;
/// typing into it is, and Save makes it saved again.
#[gpui_kit::test]
fn picking_a_body_or_auth_type_alone_is_not_an_edit(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("pick-type", "https://example.test/users", |_| {}, cx);
    let dirty = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.tab_dirty(0));
    tab(&view, ReqTab::Body, handle, cx);
    for kind in [1usize, 2, 3, 4, 5, 0, 1] {
        click_id(("body-kind", kind), handle, cx);
        assert!(!dirty(cx), "body kind {kind}");
    }
    assert!(disabled("save", handle, cx));
    tab(&view, ReqTab::Auth, handle, cx);
    pick("auth-kind", BEARER, handle, cx);
    assert!(!dirty(cx) && matches!(draft(&view, cx).auth, Auth::Bearer { .. }));
    let token = view.read_with(cx, |v, cx| v.auth.read(cx).field("token").unwrap());
    type_into(token, "tok", handle, cx);
    assert!(dirty(cx));
    assert!(!disabled("save", handle, cx));
    press("secondary-s", handle, cx);
    assert!(!dirty(cx));
}

/// Undo in the URL never brings back the request open before, and each request keeps
/// its own history across a trip to another tab and back; its own field still says what
/// goes in it.
#[gpui_kit::test]
fn undo_in_a_field_never_brings_back_another_requests_text(cx: &mut TestAppContext) {
    let (ws, _) = workspace("undo-switch", "https://example.test/users");
    for (name, url) in [("a", "http://a.test"), ("b", "http://b.test")] {
        let path = ws.create_request(&ws.collections(), name).unwrap();
        let req = Request {
            url: url.into(),
            ..Default::default()
        };
        ws.save_request(&path, &req).unwrap();
    }
    let (handle, view) = open(ws, cx);
    let url = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.url.entity_id());
    let undo = |cx: &mut TestAppContext| {
        let url = url(cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.click(("input", url), cx);
            window.press("secondary-z", cx);
        })
        .unwrap();
        settle(handle, cx);
    };
    click_row("a", &view, handle, cx);
    let field = url(cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", field), cx);
        window.press("end", cx);
        window.input("/x", cx);
    })
    .unwrap();
    settle(handle, cx);
    assert_eq!(draft(&view, cx).url, "http://a.test/x");
    click_row("b", &view, handle, cx);
    let field = url(cx);
    let hint = cx
        .update_window(handle.into(), |_, window, _| {
            window
                .find(("input", field))
                .placeholder()
                .map(str::to_owned)
        })
        .unwrap();
    assert_eq!(hint.as_deref(), Some("https://{{host}}/path"));
    undo(cx);
    assert_eq!(draft(&view, cx).url, "http://b.test");
    click_row("a", &view, handle, cx);
    undo(cx);
    assert_eq!(draft(&view, cx).url, "http://a.test");
}

/// Renaming starts with the whole name selected, wherever the last rename left the
/// cursor: typing replaces it.
#[gpui_kit::test]
fn rename_starts_with_the_whole_name_selected(cx: &mut TestAppContext) {
    let (ws, _) = workspace("rename-select", "https://example.test/users");
    for name in ["abc", "hello"] {
        ws.create_request(&ws.collections(), name).unwrap();
    }
    let (handle, view) = open(ws, cx);
    for (name, typed) in [("abc", "z"), ("hello", "y")] {
        let ix = row(&view, name, cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.right_click(("row", ix), cx)
        })
        .unwrap();
        settle(handle, cx);
        click_label("Rename", handle, cx);
        cx.update_window(handle.into(), |_, window, cx| window.input(typed, cx))
            .unwrap();
        settle(handle, cx);
        let name = view.read_with(cx, |v, _| match &v.wb.dialog {
            Some(Dialog::Name { name, .. }) => name.clone(),
            _ => panic!("no rename dialog"),
        });
        assert_eq!(name, typed);
        press("escape", handle, cx);
    }
}

/// The name above the URL renames on a double-click, as a tab or a file name does.
#[gpui_kit::test]
fn double_clicking_the_request_name_renames_it(cx: &mut TestAppContext) {
    let (handle, view, path) = on_request("rename-name", "https://example.test/users", |_| {}, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        window.double_click("request-name", cx)
    })
    .unwrap();
    settle(handle, cx);
    let renaming = view.read_with(cx, |v, _| {
        matches!(
            &v.wb.dialog,
            Some(Dialog::Name { kind: NameKind::Rename(p), .. }) if *p == path
        )
    });
    assert!(renaming);
}

/// The request's name is drawn whole above the URL: in a tall CJK font its lower half
/// was cut off, as if the URL row covered it.
#[gpui_kit::test]
fn the_request_name_is_drawn_whole(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("name-whole", "http://x.test", |_| {}, cx);
    let name = bounds("request-name", handle, cx);
    let url = view.read_with(cx, |v, _| v.url.entity_id());
    let url = input_bounds(url, handle, cx);
    assert!(name.size.height >= px(14.), "{name:?}");
    assert!(name.bottom() <= url.top(), "{name:?} runs into {url:?}");
}

/// A tree row's name follows the method at one place whether or not a status follows
/// it, and the last status sits at the row's end.
#[gpui_kit::test]
fn a_tree_row_shows_its_name_after_the_method_and_the_status_at_the_end(cx: &mut TestAppContext) {
    let (ws, users) = workspace("tree-status", "https://example.test/users");
    ws.create_request(&ws.collections(), "orders").unwrap();
    let (handle, view) = open(ws, cx);
    view.update(cx, |v, cx| {
        v.wb.statuses.insert(users, 200);
        cx.notify();
    });
    settle(handle, cx);
    let in_tree = |text: &'static str, cx: &mut TestAppContext| {
        text_at(handle, cx, |t, b| t == text && b.left() < px(260.)).unwrap()
    };
    let (users, orders, status) = (
        in_tree("users", cx),
        in_tree("orders", cx),
        in_tree("200", cx),
    );
    assert_eq!(users.left(), orders.left());
    assert!(users.right() <= status.left(), "{users:?} {status:?}");
    assert!(status.right() > px(200.), "at the row's end: {status:?}");
}

/// In a script, VS Code's line keys act on the script, ahead of the window's: ⌘/
/// comments, ⇧⌘K deletes the line, ⇧⌥↑ copies it up.
#[gpui_kit::test]
fn script_editor_keys_come_before_the_apps(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request(
        "editor-keys",
        "https://example.test/users",
        |r| r.tests = "a\nb".into(),
        cx,
    );
    view.update(cx, |v, _| v.wb.script_tab = ScriptTab::Post);
    tab(&view, ReqTab::Scripts, handle, cx);
    let editor = view.read_with(cx, |v, cx| v.scripts.read(cx).post.clone());
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", editor.entity_id()), cx);
        editor.update(cx, |e, cx| e.set_selected_range(2..2, cx));
    })
    .unwrap();
    settle(handle, cx);
    let tests = |cx: &mut TestAppContext| draft(&view, cx).tests;
    press("secondary-/", handle, cx);
    assert_eq!(tests(cx), "a\n// b");
    press("secondary-shift-k", handle, cx);
    assert_eq!(tests(cx), "a");
    press("shift-alt-up", handle, cx);
    assert_eq!(tests(cx), "a\na");
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_none()));
}

/// Scripts and docs start empty: grey example text in the box read as if a script were
/// already set. The template is a click away, offered only while empty.
#[gpui_kit::test]
fn scripts_and_docs_start_empty_with_a_template_to_insert(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("template", "https://example.test/users", |_| {}, cx);
    view.update(cx, |v, _| v.wb.script_tab = ScriptTab::Post);
    for (req_tab, button, written) in [
        (
            ReqTab::Scripts,
            "scripts-template",
            "// Runs after the response arrives.",
        ),
        (ReqTab::Docs, "docs-template", "## What it's for"),
    ] {
        tab(&view, req_tab, handle, cx);
        click_id(id(button), handle, cx);
        let req = draft(&view, cx);
        let text = match req_tab {
            ReqTab::Scripts => &req.tests,
            _ => &req.description,
        };
        assert!(text.starts_with(written), "{text}");
        assert!(!found(id(button), handle, cx), "only while empty");
    }
}

/// Docs read as written: Preview lays the Markdown out in place of its source, and empty
/// docs say so rather than show a blank pane.
#[gpui_kit::test]
fn docs_preview_lays_out_the_markdown(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("docs-preview", "https://example.test/users", |_| {}, cx);
    tab(&view, ReqTab::Docs, handle, cx);
    let text = view.read_with(cx, |v, cx| v.docs.read(cx).text.entity_id());
    assert!(found(("input", text), handle, cx));
    click_id(id("docs-preview"), handle, cx);
    assert!(shows("Nothing written yet.", handle, cx));
    edit_draft(&view, handle, cx, |d| {
        d.description = "# Orders\n\nSee [the guide](https://example.com/guide).".into()
    });
    assert!(!shows("Nothing written yet.", handle, cx));
    assert!(
        !found(("input", text), handle, cx),
        "the source isn't shown"
    );
    assert!(shows("Orders", handle, cx));
    assert!(shows("the guide", handle, cx));
    assert!(
        !shows("](https://", handle, cx),
        "the link, not its Markdown"
    );
}

/// Docs come in with a collection, and the system's opener starts programs and signs in to
/// file servers too: only a web page or a mail address goes to it.
#[gpui_kit::test]
fn regression_fb20261231e_docs_open_only_web_links(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("docs-links", "https://example.test/users", |_| {}, cx);
    tab(&view, ReqTab::Docs, handle, cx);
    click_id(id("docs-preview"), handle, cx);
    let mut open = |url: &str| {
        let text = format!("open {}", url.len());
        edit_draft(&view, handle, cx, |d| {
            d.description = format!("[{text}]({url})")
        });
        let at = text_at(handle, cx, |t, _| t == text).expect("the link");
        let mut window = VisualTestContext::from_window(handle.into(), cx);
        window.simulate_click(at.origin + point(px(4.), px(4.)), Modifiers::default());
        cx.opened_url()
    };
    for url in [
        "file:///System/Applications/Calculator.app",
        "smb://files.example/share",
    ] {
        assert_eq!(open(url), None);
    }
    for url in ["https://example.com/guide", "mailto:help@example.com"] {
        assert_eq!(open(url).as_deref(), Some(url));
    }
}

/// Each editor says what goes in it: Vars name a variable and take a path, an assert's
/// path gets the wide column (it's the long part), a Settings checkbox carries its row's
/// name for a screen reader, and No auth says it overrides the folders.
#[gpui_kit::test]
fn each_editor_says_what_goes_in_it(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("says", "https://example.test/users", |_| {}, cx);
    let hint = |input: EntityId, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            window
                .find(("input", input))
                .placeholder()
                .map(str::to_owned)
        })
        .unwrap()
    };
    tab(&view, ReqTab::Vars, handle, cx);
    let (name, path) = (
        kv_field(&view, |v| &v.vars, None, 0, cx),
        kv_field(&view, |v| &v.vars, None, 1, cx),
    );
    assert_eq!(hint(name, cx).as_deref(), Some("Variable"));
    assert_eq!(hint(path, cx).as_deref(), Some("res.body.token"));
    let var = input_bounds(name, handle, cx);
    tab(&view, ReqTab::Asserts, handle, cx);
    let (path, op) = (
        kv_field(&view, |v| &v.asserts, None, 0, cx),
        kv_field(&view, |v| &v.asserts, None, 1, cx),
    );
    assert_eq!(hint(path, cx).as_deref(), Some("res.body.items.length"));
    assert_eq!(hint(op, cx).as_deref(), Some("gt 0"));
    let path = input_bounds(path, handle, cx);
    assert!(path.size.width > var.size.width * 1.5, "{path:?} {var:?}");
    tab(&view, ReqTab::Settings, handle, cx);
    let named = cx
        .update_window(handle.into(), |_, window, cx| {
            window.render_frame(cx);
            (window.find_all_by_label("Follow redirects").iter())
                .any(|e| e.role() == Some(gpui_kit::Role::CheckBox))
        })
        .unwrap();
    assert!(named, "the checkbox reads as its row");
    tab(&view, ReqTab::Auth, handle, cx);
    edit_draft(&view, handle, cx, |d| d.auth = Auth::None);
    assert!(shows(
        "Sent without credentials, whatever is set above.",
        handle,
        cx
    ));
}

/// Switching auth types doesn't slide the form: every type's fields start at one x, and
/// a secret is as wide as the field above it. An algorithm an import left empty shows the
/// one signing uses, and JWT asks for the HS256 secret it signs with.
#[gpui_kit::test]
fn auth_forms_line_up_and_an_empty_algorithm_shows_its_default(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("auth-forms", "https://example.test/users", |_| {}, cx);
    press("secondary-j", handle, cx);
    tab(&view, ReqTab::Auth, handle, cx);
    let field = |key: &str, cx: &mut TestAppContext| {
        view.read_with(cx, |v, cx| v.auth.read(cx).field(key))
            .unwrap_or_else(|| panic!("no {key}"))
    };
    let basic = Auth::Basic {
        username: "ada".into(),
        password: String::new(),
    };
    let kinds = [
        ("token", Auth::Bearer { token: "t".into() }),
        ("username", basic.clone()),
        (
            "key",
            Auth::ApiKey {
                key: "k".into(),
                value: "v".into(),
                in_query: false,
            },
        ),
        ("aws-access", Auth::AwsV4(AwsV4::default())),
        ("o1-consumer-key", Auth::OAuth1(OAuth1::default())),
        ("jwt-secret", Auth::Jwt(Jwt::default())),
        ("hawk-id", Auth::Hawk(Hawk::default())),
        ("eg-access", Auth::EdgeGrid(EdgeGrid::default())),
        ("password", Auth::Ntlm(Ntlm::default())),
    ];
    let mut starts = Vec::new();
    for (key, auth) in kinds {
        edit_draft(&view, handle, cx, |d| d.auth = auth);
        let input = field(key, cx);
        starts.push((key, input_bounds(input, handle, cx).left()));
    }
    assert!(starts.iter().all(|(_, x)| *x == starts[0].1), "{starts:?}");

    edit_draft(&view, handle, cx, |d| d.auth = basic);
    let username = input_bounds(field("username", cx), handle, cx);
    let password = input_bounds(field("password", cx), handle, cx);
    assert_eq!(
        (password.left(), password.size.width),
        (username.left(), username.size.width)
    );

    let label = |of: &str, cx: &mut TestAppContext| {
        let of = id(of);
        cx.update_window(handle.into(), |_, window, _| {
            window.find(of).label().map(str::to_owned)
        })
        .unwrap()
        .unwrap_or_default()
    };
    edit_draft(&view, handle, cx, |d| d.auth = Auth::Jwt(Jwt::default()));
    assert!(label("auth-jwt-alg", cx).contains("HS256"));
    assert!(found(("input", field("jwt-secret", cx)), handle, cx));
    assert!(found(("input", field("jwt-prefix", cx)), handle, cx));
    click_id((id("auth-jwt-in"), 1usize), handle, cx);
    assert!(matches!(&draft(&view, cx).auth, Auth::Jwt(j) if j.in_query));
    assert!(found(("input", field("jwt-param", cx)), handle, cx));
    assert!(!found(("input", field("jwt-prefix", cx)), handle, cx));
    click_id(id("auth-jwt-base64"), handle, cx);
    assert!(matches!(&draft(&view, cx).auth, Auth::Jwt(j) if j.base64_secret));
    edit_draft(&view, handle, cx, |d| {
        d.auth = Auth::OAuth1(OAuth1::default())
    });
    assert!(label("auth-oauth1-method", cx).contains("HMAC-SHA1"));
    edit_draft(&view, handle, cx, |d| d.auth = Auth::Hawk(Hawk::default()));
    assert!(label("auth-hawk-alg", cx).contains("sha256"));
}

/// OAuth 2.0's four grants in a line were wider than the request's pane in a window 720
/// wide, Implicit past its edge: they wrap there, above the row under them.
#[gpui_kit::test]
fn the_oauth_grants_take_two_lines_in_a_narrow_pane(cx: &mut TestAppContext) {
    let (ws, path) = workspace("grants", "https://example.test/users");
    let (handle, view) = open_sized(ws, size(px(720.), px(480.)), cx);
    show(&view, path, handle, cx);
    press("secondary-j", handle, cx);
    edit_draft(&view, handle, cx, |d| {
        d.auth = Auth::OAuth2(OAuth2 {
            grant: Grant::AuthorizationCode,
            ..Default::default()
        })
    });
    tab(&view, ReqTab::Auth, handle, cx);
    let first = bounds((id("auth-grant"), 0usize), handle, cx);
    let last = bounds((id("auth-grant"), 3usize), handle, cx);
    assert!(last.right() <= px(720.), "{last:?}");
    assert!(
        last.top() >= first.bottom(),
        "a second line: {first:?} {last:?}"
    );
    let url = view.read_with(cx, |v, cx| v.auth.read(cx).field("o2-auth-url").unwrap());
    let under = input_bounds(url, handle, cx);
    assert!(under.top() >= last.bottom(), "{under:?} under {last:?}");
}

/// Body, script and docs editors reach the bottom of the pane: a fixed height stopped
/// above empty space, which read as the end of the page.
#[gpui_kit::test]
fn editors_reach_the_bottom_of_the_pane(cx: &mut TestAppContext) {
    let (ws, path) = workspace("fill", "https://example.test/users");
    let mut req = ws.load_request(&path).unwrap();
    (req.method, req.body) = ("POST".into(), Body::Text { text: "x".into() });
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open_sized(ws, size(px(1600.), px(900.)), cx);
    show(&view, path, handle, cx);
    for (i, req_tab) in [ReqTab::Body, ReqTab::Scripts, ReqTab::Docs]
        .into_iter()
        .enumerate()
    {
        tab(&view, req_tab, handle, cx);
        let editor = view.read_with(cx, |v, cx| match req_tab {
            ReqTab::Body => v.body.text.entity_id(),
            ReqTab::Scripts => {
                let s = v.scripts.read(cx);
                match s.tab {
                    ScriptTab::Pre => s.pre.entity_id(),
                    ScriptTab::Post => s.post.entity_id(),
                }
            }
            _ => v.docs.read(cx).text.entity_id(),
        });
        let bottom = input_bounds(editor, handle, cx).bottom();
        assert!(
            bottom > px(820.) && bottom <= px(900.),
            "tab {i}: {bottom:?}"
        );
    }
}

/// Socket.IO's settings reach a 2.x server mounted elsewhere (it drops clients that don't
/// ping); v2 says a JSON body won't go as auth; a message that isn't an event is refused
/// beside the box while the connection goes on; the event named in its own field goes
/// with an ack id.
#[gpui_kit::test]
fn socketio_settings_reach_a_v2_server_mounted_elsewhere(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (addr, server) = apitool_core::stream::tests::socketio_v2_server("/chat");
    let (handle, view, _) = on_request(
        "sio-v2",
        &format!("http://{addr}/chat"),
        |r| r.method = "SOCKETIO".into(),
        cx,
    );
    tab(&view, ReqTab::Settings, handle, cx);
    let field = view.read_with(cx, |v, cx| {
        v.settings.read(cx).field_id("sio_path").unwrap()
    });
    type_into(field, "/rt", handle, cx);
    pick("settings-sio-version", 1, handle, cx);
    let s = draft(&view, cx).settings;
    assert_eq!((s.sio_path.as_str(), s.sio_v2), ("/rt", true));
    tab(&view, ReqTab::Body, handle, cx);
    assert!(
        shows("v2 has no auth payload", handle, cx)
            || {
                let note = apitool_core::i18n::t(
                    "v2 has no auth payload: a JSON body isn't sent. Put what the server checks in Params; they go on the handshake's query.",
                );
                found(id(&format!("said:{note}")), handle, cx)
            }
    );
    assert!(
        disabled("compose-send", handle, cx),
        "Send waits for Connect"
    );
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        (events(v).iter()).any(|e| matches!(e, Event::In(t) if t == r#"welcome {"n":1}"#))
    });
    let compose = view.read_with(cx, |v, _| v.streams.compose.entity_id());
    retype(compose, "[1, 2]", handle, cx);
    click("compose-send", handle, cx);
    let error = view.read_with(cx, |v, _| v.wb.compose.error.clone());
    assert!(error.contains("event name"), "{error}");
    assert!(found("compose-error", handle, cx), "beside the box");
    let (status, live) = view.read_with(cx, |v, _| {
        (v.wb.status.clone(), v.wb.stream.as_ref().unwrap().live)
    });
    assert!(!status.contains("event name") && live);
    let event = view.read_with(cx, |v, _| v.streams.event.input.entity_id());
    type_into(event, "say", handle, cx);
    click("ack", handle, cx);
    retype(compose, r#"{"text": "hi"}"#, handle, cx);
    click("compose-send", handle, cx);
    wait(&view, handle, cx, |v| {
        (events(v).iter()).any(|e| matches!(e, Event::Out(_)))
    });
    click("disconnect", handle, cx);
    let (pings, sent) = server.join().unwrap();
    assert!(pings >= 2, "{pings} pings");
    let say = r#"42/chat,1["say",{"text":"hi"}]"#;
    assert_eq!(sent, ["40/chat,", say, "41/chat,", ""]);
}

/// MQTT 5 properties can't be set on 3.1.1 (they failed only on Publish), and the tab
/// says how to get them; the fields are as wide as asked. Reset on MQTT keeps the topics.
#[gpui_kit::test]
fn mqtt_properties_wait_for_5_and_reset_keeps_the_topics(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request(
        "mqtt-props",
        "mqtt://127.0.0.1:1",
        |r| {
            r.method = "MQTT".into();
            r.mqtt.topics = vec![apitool_core::model::Topic {
                filter: "a/#".into(),
                ..Default::default()
            }];
        },
        cx,
    );
    tab(&view, ReqTab::Properties, handle, cx);
    let field = view.read_with(cx, |v, _| v.streams.content_type.input.entity_id());
    assert!(found("mqtt-properties-off", handle, cx));
    type_into(field, "text/plain", handle, cx);
    assert_eq!(draft(&view, cx).mqtt.content_type, "", "not on 3.1.1");
    click("use-mqtt5", handle, cx);
    assert!(draft(&view, cx).settings.mqtt_v5);
    assert!(!found("mqtt-properties-off", handle, cx));
    type_into(field, "text/plain", handle, cx);
    assert_eq!(draft(&view, cx).mqtt.content_type, "text/plain");
    let width = input_bounds(field, handle, cx).size.width;
    assert!(width >= px(240.), "{width:?}");
    tab(&view, ReqTab::Settings, handle, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        let down = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-3000.)));
        window.scroll("request-pane", down, cx)
    })
    .unwrap();
    settle(handle, cx);
    click_id(id("settings-reset"), handle, cx);
    let d = draft(&view, cx);
    assert!(
        !d.settings.mqtt_v5 && d.mqtt.topics.len() == 1,
        "{:?}",
        d.mqtt
    );
    assert!(disabled(id("settings-reset"), handle, cx));
}

/// Only the rows in view are drawn: the one being typed in stays, or what's typed after a
/// scroll would be lost.
#[gpui_kit::test]
fn a_long_table_keeps_the_field_being_typed_in(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request(
        "long-table",
        "https://example.test/",
        |r| {
            r.headers = (0..300)
                .map(|i| KeyValue::new(format!("X-{i}"), "v"))
                .collect();
        },
        cx,
    );
    tab(&view, ReqTab::Headers, handle, cx);
    let field = |row, cx: &mut TestAppContext| kv_field(&view, |v| &v.headers, Some(row), 1, cx);
    let (first, last) = (field(1, cx), field(299, cx));
    assert!(!found(("input", last), handle, cx), "far below, not drawn");
    type_into(first, "typed", handle, cx);
    cx.update_window(handle.into(), |_, window, cx| {
        let down = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-30000.)));
        window.scroll("request-pane", down, cx)
    })
    .unwrap();
    settle(handle, cx);
    assert!(found(("input", last), handle, cx), "scrolled to");
    cx.update_window(handle.into(), |_, window, cx| window.input(" more", cx))
        .unwrap();
    settle(handle, cx);
    let value = draft(&view, cx).headers[1].value.clone();
    assert!(value.contains("typed more"), "{value}");
}

/// A connected stream keeps its tab: the next request clicked took the place of its
/// preview tab, the stream going on with no tab to reach it by.
#[gpui_kit::test]
fn a_connected_stream_keeps_its_tab(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let addr = apitool_core::stream::tests::ws_echo();
    let (ws, _) = workspace("stream-tab", "https://example.test/users");
    let socket = ws.create_request(&ws.collections(), "socket").unwrap();
    let req = Request {
        method: "WS".into(),
        url: format!("ws://{addr}/"),
        ..Default::default()
    };
    ws.save_request(&socket, &req).unwrap();
    let other = ws.create_request(&ws.collections(), "other").unwrap();
    let (handle, view) = open(ws, cx);
    click_row("socket", &view, handle, cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.tabs[0].preview),
        "a click previews"
    );
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.stream.as_ref().is_some_and(|s| s.live)
    });
    click_row("other", &view, handle, cx);
    let tabs: Vec<_> = view.read_with(cx, |v, _| {
        v.wb.tabs.iter().map(|t| t.path.clone()).collect()
    });
    assert_eq!(tabs, [socket, other]);
}

/// A stream's request pane keeps the size of the one before: a short one left for a
/// stream's log was as short under the next tab.
#[gpui_kit::test]
fn a_streams_short_request_is_not_the_next_tabs(cx: &mut TestAppContext) {
    let (ws, path) = workspace("own-size", "https://example.test/users");
    let (handle, view) = open_sized(ws, size(px(720.), px(480.)), cx);
    show(&view, path, handle, cx);
    let before = bounds("request-pane", handle, cx).size.height;
    for method in ["NATS", "GET"] {
        edit_draft(&view, handle, cx, |d| d.method = method.into());
    }
    assert_eq!(bounds("request-pane", handle, cx).size.height, before);
}

/// 0.163.1 feedback: the method can't change while a connection is live; another kind
/// picked under it left the old kind's session running behind the new one's tabs.
#[gpui_kit::test]
fn regression_fb20261125c_the_method_is_fixed_while_connected(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let port = apitool_core::nats::tests::server();
    let (handle, view, _) = on_request(
        "method-locked",
        &format!("nats://127.0.0.1:{port}"),
        |r| r.method = "NATS".into(),
        cx,
    );
    assert!(!disabled("method", handle, cx));
    click("send", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.stream.as_ref().is_some_and(|s| s.live)
    });
    assert!(disabled("method", handle, cx));
    click("disconnect", handle, cx);
    wait(&view, handle, cx, |v| {
        v.wb.stream.as_ref().is_some_and(|s| !s.live)
    });
    assert!(!disabled("method", handle, cx));
}

/// Subscriptions are browsed like queries: a field under their root is written as a
/// subscription, which then connects instead of posting.
#[gpui_kit::test]
fn the_explorer_writes_a_subscription_from_its_own_root(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("gql-subscription", "https://example.test/gql", |_| {}, cx);
    pick_method("GRAPHQL", handle, cx);
    let scalar = |name| serde_json::json!({ "kind": "SCALAR", "name": name, "ofType": null });
    let json = serde_json::json!({ "data": { "__schema": {
        "queryType": { "name": "Query" },
        "subscriptionType": { "name": "Subscription" },
        "types": [
            { "kind": "OBJECT", "name": "Query", "fields": [
                { "name": "version", "args": [], "type": scalar("String") }
            ]},
            { "kind": "OBJECT", "name": "Subscription", "fields": [
                { "name": "ticks", "args": [], "type": scalar("Int") }
            ]}
        ]
    }}});
    view.update(cx, |v, cx| {
        v.wb.explorer.schema = Some(apitool_core::graphql::parse(&json.to_string()));
        cx.notify();
    });
    settle(handle, cx);
    click_id(id("gql-field:Subscription/ticks"), handle, cx);
    let Body::GraphQL { query, .. } = draft(&view, cx).body else {
        panic!("body changed type")
    };
    assert!(query.starts_with("subscription Ticks {"), "{query}");
}

/// However long the query, its variables stay in the window: under it, a long query
/// took scrolling to the end to reach them.
#[gpui_kit::test]
fn graphql_variables_stay_in_view_under_a_long_query(cx: &mut TestAppContext) {
    let (handle, view, _) = on_request("gql-long", "https://example.test/gql", |_| {}, cx);
    pick_method("GRAPHQL", handle, cx);
    let fields: Vec<String> = (0..300).map(|i| format!("  field{i}")).collect();
    let query = format!("query {{\n{}\n}}", fields.join("\n"));
    edit_draft(&view, handle, cx, |d| {
        d.body = Body::GraphQL {
            query,
            variables: String::new(),
        }
    });
    click("gql-vars-json", handle, cx);
    let variables = view.read_with(cx, |v, _| v.gql.variables.entity_id());
    let at = input_bounds(variables, handle, cx);
    assert!(at.top() >= px(0.) && at.bottom() <= px(800.), "{at:?}");
}

fn open_folder(
    view: &Entity<ApiWindow>,
    dir: &std::path::Path,
    handle: Handle,
    cx: &mut TestAppContext,
) {
    let dir = dir.to_path_buf();
    cx.update_window(handle.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            v.wb.open_folder_editor(dir);
            v.sync(window, cx);
        })
    })
    .unwrap();
    settle(handle, cx);
}

/// A folder's Auth, Scripts, Settings and Docs are edited on its page with the request's
/// own forms, saved to its file, and what a request below inherits.
#[gpui_kit::test]
fn a_folder_page_edits_its_auth_scripts_settings_and_docs(cx: &mut TestAppContext) {
    let (ws, _) = workspace("folder-forms", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let below = ws.create_request(&api, "below").unwrap();
    let (handle, view) = open_sized(ws, size(px(1400.), px(2600.)), cx);
    open_folder(&view, &api, handle, cx);
    let folder_tab = |ix: usize, cx: &mut TestAppContext| click_id(("folder-tab", ix), handle, cx);

    folder_tab(3, cx);
    assert!(shows(
        "Requests set to \"Inherit from parent\" use this.",
        handle,
        cx
    ));
    pick("folder-auth-kind", BEARER, handle, cx);
    let token = view.read_with(cx, |v, cx| {
        v.folder_ui.auth.read(cx).field("token").unwrap()
    });
    type_into(token, "from-api", handle, cx);

    folder_tab(4, cx);
    click_id(id("folder-scripts-pre"), handle, cx);
    click_id(id("folder-scripts-template"), handle, cx);

    folder_tab(5, cx);
    assert!(
        found(
            crate::req_settings::SettingsForm::row_id("folder-settings", "import-paths"),
            handle,
            cx
        ),
        "every kind's rows"
    );
    assert!(!found(id("folder-settings-reset"), handle, cx));
    click_id(id("folder-settings-verify-tls"), handle, cx);
    for key in [
        "heading-mqtt",
        "mqtt-version",
        "handshake-path",
        "credentials-file",
    ] {
        let row = crate::req_settings::SettingsForm::row_id("folder-settings", key);
        assert!(found(row, handle, cx), "{key}");
    }
    pick("folder-settings-mqtt-version", 1, handle, cx);
    let creds = view.read_with(cx, |v, cx| {
        v.folder_ui
            .settings
            .read(cx)
            .field_id("nats_creds")
            .unwrap()
    });
    type_into(creds, "~/team.creds", handle, cx);

    folder_tab(6, cx);
    let docs = view.read_with(cx, |v, cx| v.folder_ui.docs.read(cx).text.entity_id());
    type_into(docs, "About the API", handle, cx);

    click("folder-save", handle, cx);
    let saved = view.read_with(cx, |v, _| v.wb.ws.load_folder(&api).unwrap());
    assert!(matches!(&saved.scope.auth, Auth::Bearer { token } if token == "from-api"));
    assert!(!saved.scope.pre_request.is_empty());
    assert!(!saved.scope.settings.verify_tls);
    assert_eq!(saved.description, "About the API");
    show(&view, below, handle, cx);
    let inherited = draft(&view, cx).inherited;
    assert!(matches!(&inherited.auth, Some((_, Auth::Bearer { token })) if token == "from-api"));
    assert!(!inherited.settings.verify_tls);
    let s = draft(&view, cx).effective_settings();
    assert!(s.mqtt_v5);
    assert_eq!(s.nats_creds, "~/team.creds");
}

/// A folder's Params and Headers list what it gets from above under its own, and
/// Override copies one in to change.
#[gpui_kit::test]
fn a_folder_page_shows_the_rows_from_above(cx: &mut TestAppContext) {
    let (ws, _) = workspace("folder-above", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let folder = Folder {
        scope: Scope {
            headers: vec![KeyValue::new("X-Team", "core")],
            ..Default::default()
        },
        ..Default::default()
    };
    ws.save_folder(&api, &folder).unwrap();
    let users = ws.create_folder(&api, "users").unwrap();
    let (handle, view) = open(ws, cx);
    open_folder(&view, &users, handle, cx);
    click_id(("folder-tab", 2usize), handle, cx);
    assert!(shows("X-Team", handle, cx));
    assert!(shows("from collection \"api\"", handle, cx));
    click_id((id("folder-headers-override"), 0usize), handle, cx);
    let own = view.read_with(cx, |v, _| {
        v.wb.folder_editor().unwrap().folder.scope.headers.clone()
    });
    assert_eq!(own, [KeyValue::new("X-Team", "core")]);
    assert!(
        !found((id("folder-headers-override"), 0usize), handle, cx),
        "own wins"
    );
}

/// A folder's menu runs it (first, what a collection is mostly opened for), opens its
/// settings on Variables, and starts a mock server from its examples.
#[gpui_kit::test]
fn a_folder_menu_runs_it_opens_its_settings_and_mocks_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, _) = workspace("folder-menu", "https://example.test/users");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let path = ws.create_request(&api, "health").unwrap();
    let req = Request {
        url: "https://example.test/health".into(),
        examples: vec![apitool_core::model::Example {
            name: "ok".into(),
            status: 200,
            body: "{}".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws, cx);
    let menu = |label: &str, cx: &mut TestAppContext| {
        let ix = row(&view, "api", cx);
        cx.update_window(handle.into(), |_, window, cx| {
            window.right_click(("row", ix), cx)
        })
        .unwrap();
        settle(handle, cx);
        click_label(label, handle, cx);
    };
    menu("Run collection", cx);
    assert!(view.read_with(cx, |v, _| v.runner_in_front()));
    menu("Collection settings…", cx);
    let page = view.read_with(cx, |v, _| {
        let ed = v.wb.folder_editor().unwrap();
        (ed.dir.clone(), ed.tab)
    });
    assert!(page.0 == api && page.1 == apitool_core::workbench::tabs::FolderTab::Vars);
    menu("Start mock server", cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.mock.is_some()),
        "a mock from its examples"
    );
    view.update(cx, |v, _| v.wb.mock = None);
}
