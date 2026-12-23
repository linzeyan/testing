use apitool_core::i18n::t;
use apitool_core::model::{Example, Topic};
use apitool_core::workbench::forms;
use apitool_core::workbench::tabs::{ReqTab, ScriptTab};
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, EntityId, TestAppContext, WindowHandle};

use crate::req_settings::SettingsForm;

use super::auth::{edit_draft, found, pick, send, tab};
use super::{click, click_id, draft, open, settle, show, type_into, workspace};

/// Whether text containing `needle` was painted in the last frame.
fn shows_text(needle: &str, handle: WindowHandle<Root>, cx: &mut TestAppContext) -> bool {
    cx.update_window(handle.into(), |_, window, _| {
        (gpui_kit::base::test_support::texts(window).iter()).any(|t| t.text().contains(needle))
    })
    .unwrap()
}

/// Scrolls the request's tab to its end, from over the Settings row `key`: what's below
/// the fold of a long tab can't be clicked.
/// Scrolls the request pane to its end, where `_below` (a row out of sight) is.
fn scroll_down(_below: &str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    scroll_by(-3000., handle, cx);
}

fn scroll_up(handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    scroll_by(3000., handle, cx);
}

fn scroll_by(dy: f32, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    let down = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(dy)));
    cx.update_window(handle.into(), |_, window, cx| {
        window.scroll("request-pane", down, cx)
    })
    .unwrap();
    settle(handle, cx);
}

/// Selects everything in `input` and types `text` over it.
fn retype(input: EntityId, text: &str, handle: WindowHandle<Root>, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", input), cx);
        window.press("secondary-a", cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(handle, cx);
}

/// Every kind of request has a Settings tab with what its client uses: a self-signed
/// server or a slow call has to be dealt with on each, and rows a kind ignores would
/// only mislead. gRPC's import paths are typed a folder a line.
#[gpui_kit::test]
fn every_kind_of_request_has_the_settings_its_client_uses(cx: &mut TestAppContext) {
    let (ws, path) = workspace("kinds", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    tab(&view, ReqTab::Settings, handle, cx);
    const ROWS: [&str; 16] = [
        "http-version",
        "follow-method",
        "verify-tls",
        "cookies",
        "timeout",
        "ping-interval",
        "pong-timeout",
        "reconnect-attempts",
        "tls-versions",
        "max-message",
        "include-defaults",
        "tls-server-name",
        "import-paths",
        "client-id",
        "handshake-path",
        "credentials-file",
    ];
    let kinds: [(&str, &[&str]); 7] = [
        (
            "GET",
            &[
                "http-version",
                "follow-method",
                "verify-tls",
                "cookies",
                "timeout",
                "tls-versions",
            ],
        ),
        (
            "SSE",
            &[
                "http-version",
                "verify-tls",
                "cookies",
                "timeout",
                "reconnect-attempts",
                "tls-versions",
            ],
        ),
        (
            "WS",
            &[
                "verify-tls",
                "cookies",
                "timeout",
                "ping-interval",
                "pong-timeout",
                "reconnect-attempts",
                "tls-versions",
                "max-message",
            ],
        ),
        (
            "SOCKETIO",
            &[
                "verify-tls",
                "cookies",
                "timeout",
                "reconnect-attempts",
                "tls-versions",
                "max-message",
                "handshake-path",
            ],
        ),
        (
            "GRPC",
            &[
                "verify-tls",
                "timeout",
                "tls-versions",
                "max-message",
                "include-defaults",
                "tls-server-name",
                "import-paths",
            ],
        ),
        (
            "MQTT",
            &[
                "verify-tls",
                "timeout",
                "reconnect-attempts",
                "max-message",
                "client-id",
            ],
        ),
        // MQTT's connection rows less the message size, which a NATS server sets.
        (
            "NATS",
            &[
                "verify-tls",
                "timeout",
                "reconnect-attempts",
                "credentials-file",
            ],
        ),
    ];
    for (method, want) in kinds {
        edit_draft(&view, handle, cx, |d| d.method = method.into());
        let shown: Vec<_> = (ROWS.into_iter())
            .filter(|key| found(SettingsForm::row_id("settings", key), handle, cx))
            .collect();
        assert_eq!(shown, want, "{method}");
    }
    edit_draft(&view, handle, cx, |d| d.method = "GRPC".into());
    scroll_down("tls-server-name", handle, cx);
    let paths = view.read_with(cx, |v, cx| {
        v.settings.read(cx).field_id("import_paths").unwrap()
    });
    type_into(paths, "../shared\nprotos", handle, cx);
    assert_eq!(
        draft(&view, cx).settings.import_paths,
        ["../shared", "protos"]
    );
}

/// Reconnecting is never, a set number of times or always, picked from a menu: a count
/// field had no way to say always. A number a field doesn't take is said to be wrong
/// next to it, with what it takes, and the request keeps its last good value: the field
/// used to drop it or clamp it without a word.
#[gpui_kit::test]
fn reconnecting_is_picked_and_a_wrong_number_is_called_out(cx: &mut TestAppContext) {
    use apitool_core::model::RECONNECT_ALWAYS;
    let (ws, path) = workspace("reconnect", "ws://127.0.0.1:1/");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    edit_draft(&view, handle, cx, |d| d.method = "WS".into());
    tab(&view, ReqTab::Settings, handle, cx);
    let field = |key: &str, cx: &mut TestAppContext| {
        view.read_with(cx, |v, cx| v.settings.read(cx).field_id(key))
    };
    assert!(field("reconnect_attempts", cx).is_none());
    // Nothing to back off from until it reconnects.
    let back_off = |cx: &mut TestAppContext| {
        scroll_down("reconnect-backoff", handle, cx);
        click("settings-reconnect-backoff", handle, cx);
        scroll_up(handle, cx);
        draft(&view, cx).settings.reconnect_backoff
    };
    assert!(!back_off(cx));
    pick("settings-reconnect", 2, handle, cx);
    assert_eq!(
        draft(&view, cx).settings.reconnect_attempts,
        RECONNECT_ALWAYS
    );
    assert!(back_off(cx));

    pick("settings-reconnect", 1, handle, cx);
    assert_eq!(draft(&view, cx).settings.reconnect_attempts, 3);
    let error = |key: &str, cx: &mut TestAppContext| {
        view.read_with(cx, |v, cx| v.settings.read(cx).error(key))
    };
    let count = field("reconnect_attempts", cx).unwrap();
    retype(count, "500", handle, cx);
    assert_eq!(draft(&view, cx).settings.reconnect_attempts, 3);
    let wrong = apitool_core::i18n::tf("Enter a whole number from {} to {}", &[&1, &100]);
    assert_eq!(error("reconnect_attempts", cx), Some(wrong));
    retype(count, "7", handle, cx);
    assert_eq!(draft(&view, cx).settings.reconnect_attempts, 7);
    assert_eq!(error("reconnect_attempts", cx), None);

    let ping = field("ping_interval_ms", cx).unwrap();
    retype(ping, "abc", handle, cx);
    assert_eq!(draft(&view, cx).settings.ping_interval_ms, 0);
    assert!(error("ping_interval_ms", cx).is_some());
    retype(ping, "30000", handle, cx);
    assert_eq!(draft(&view, cx).settings.ping_interval_ms, 30_000);
    assert_eq!(error("ping_interval_ms", cx), None);
}

/// A setting changed on the request is marked as its own, and the mark puts it back to
/// what it would otherwise be.
#[gpui_kit::test]
fn a_setting_set_here_can_be_unset(cx: &mut TestAppContext) {
    let (ws, path) = workspace("unset", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    tab(&view, ReqTab::Settings, handle, cx);
    assert!(!found("settings-unset-verify_tls", handle, cx));
    click_id("settings-verify-tls", handle, cx);
    assert!(!draft(&view, cx).settings.verify_tls);
    click_id("settings-unset-verify_tls", handle, cx);
    let settings = draft(&view, cx).settings;
    assert!(settings.verify_tls && settings.is_default());
}

/// Reset on MQTT puts the connection back to a new request's (3.1.1) and keeps the
/// topics, which aren't a setting; then there is nothing left to reset.
#[gpui_kit::test]
fn mqtt_reset_keeps_the_topics(cx: &mut TestAppContext) {
    let (ws, path) = workspace("mqtt-reset", "mqtt://127.0.0.1:1");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    edit_draft(&view, handle, cx, |d| {
        d.method = "MQTT".into();
        d.mqtt.topics = vec![Topic {
            filter: "a/#".into(),
            ..Default::default()
        }];
    });
    tab(&view, ReqTab::Settings, handle, cx);
    pick("settings-mqtt-version", 1, handle, cx);
    assert!(draft(&view, cx).settings.mqtt_v5);
    assert!(!draft(&view, cx).settings_unchanged());
    scroll_down("client-id", handle, cx);
    click_id("settings-reset", handle, cx);
    let d = draft(&view, cx);
    assert!(
        !d.settings.mqtt_v5 && d.mqtt.topics.len() == 1,
        "{:?}",
        d.mqtt
    );
    assert!(d.settings_unchanged());
}

/// Socket.IO has settings of its own: the path a server mounts it at and the v2 its
/// older servers speak, which the connection then uses.
#[gpui_kit::test]
fn socketio_settings_take_the_path_and_v2(cx: &mut TestAppContext) {
    let (ws, path) = workspace("sio-settings", "http://127.0.0.1:1/chat");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    edit_draft(&view, handle, cx, |d| d.method = "SOCKETIO".into());
    tab(&view, ReqTab::Settings, handle, cx);
    let field = view.read_with(cx, |v, cx| {
        v.settings.read(cx).field_id("sio_path").unwrap()
    });
    type_into(field, "/rt", handle, cx);
    pick("settings-sio-version", 1, handle, cx);
    let s = draft(&view, cx).settings;
    assert_eq!((s.sio_path.as_str(), s.sio_v2), ("/rt", true));
}

/// The schema snippet adds to what the user wrote, and what it adds passes on the
/// response it came from. The template starts an empty pre-request script.
#[gpui_kit::test]
fn a_schema_test_is_added_from_the_response(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server =
        apitool_core::http::tests::json_server(r#"{"items":[{"id":1}],"next":null}"#.into());
    let (ws, path) = workspace("schema-test", &server);
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    tab(&view, ReqTab::Scripts, handle, cx);
    click_id("scripts-pre", handle, cx);
    click_id("scripts-template", handle, cx);
    assert_eq!(
        draft(&view, cx).pre_request,
        format!("{}\n", t(forms::PRE_TEMPLATE))
    );

    assert_eq!(send(&view, handle, cx), Some(200));
    edit_draft(&view, handle, cx, |d| d.tests = "// mine".into());
    click_id("scripts-post", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.script_tab == ScriptTab::Post));
    // Below the snippets and their separator.
    pick(
        "scripts-snippets",
        forms::POST_SNIPPETS.len() + 1,
        handle,
        cx,
    );
    let tests = draft(&view, cx).tests;
    assert!(tests.starts_with("// mine\n\npm.test("), "{tests}");

    send(&view, handle, cx);
    let ran = view.read_with(cx, |v, _| v.wb.response.as_ref().unwrap().tests.clone());
    assert!(ran.len() == 1 && ran[0].passed, "{ran:?}");
}

/// Docs are Markdown written in the box and read in Preview; the template starts an
/// empty one.
#[gpui_kit::test]
fn docs_are_written_and_previewed(cx: &mut TestAppContext) {
    let (ws, path) = workspace("docs", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    tab(&view, ReqTab::Docs, handle, cx);
    click_id("docs-template", handle, cx);
    assert_eq!(draft(&view, cx).description, t(forms::DOCS_TEMPLATE));
    assert!(
        !found("docs-template", handle, cx),
        "offered on empty docs only"
    );
    let text = view.read_with(cx, |v, cx| v.docs.read(cx).text.entity_id());
    retype(text, "# Users", handle, cx);
    assert_eq!(draft(&view, cx).description, "# Users");
    click_id("docs-preview", handle, cx);
    assert!(shows_text("Users", handle, cx), "the heading, rendered");
    assert!(!found(("input", text), handle, cx));
    click_id("docs-write", handle, cx);
    assert!(found(("input", text), handle, cx));
}

/// A saved example opens under its title to rename, restatus or delete it.
#[gpui_kit::test]
fn an_example_is_edited_and_deleted(cx: &mut TestAppContext) {
    let (ws, path) = workspace("examples", "https://example.test/users");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    edit_draft(&view, handle, cx, |d| {
        d.examples = vec![Example {
            name: "ok".into(),
            status: 200,
            body: "{}".into(),
            ..Default::default()
        }];
    });
    tab(&view, ReqTab::Examples, handle, cx);
    click_id(("example", 0usize), handle, cx);
    let (name, status) = view.read_with(cx, |v, cx| v.examples.read(cx).fields(0));
    retype(name, "missing", handle, cx);
    retype(status, "404", handle, cx);
    let ex = &draft(&view, cx).examples[0];
    assert_eq!((ex.name.as_str(), ex.status), ("missing", 404));
    click_id(("example-delete", 0usize), handle, cx);
    assert!(draft(&view, cx).examples.is_empty());
}
