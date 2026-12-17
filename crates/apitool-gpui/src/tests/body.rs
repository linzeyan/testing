use std::path::PathBuf;

use apitool_core::model::{Body, KeyValue};
use apitool_core::workbench::body::MAX_EDIT;
use apitool_core::workbench::tabs::ReqTab;
use gpui_kit::base::Root;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, ClipboardItem, Entity, EntityId, ExternalPaths, FileDropEvent, PlatformInput,
    SharedString, TestAppContext, WindowHandle,
};

use super::{click_id, draft, open, press, settle, show, type_into, workspace};
use crate::window::ApiWindow;

pub(crate) type Handle = WindowHandle<Root>;

/// A request of `method` with `body`, open on its Body tab.
pub(crate) fn on_body_tab(
    name: &str,
    method: &str,
    body: Body,
    cx: &mut TestAppContext,
) -> (Handle, Entity<ApiWindow>, PathBuf) {
    let (ws, path) = workspace(name, "https://example.test/users");
    let mut req = ws.load_request(&path).unwrap();
    (req.method, req.body) = (method.into(), body);
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path.clone(), handle, cx);
    view.update(cx, |v, cx| v.pick_req_tab(ReqTab::Body, cx));
    settle(handle, cx);
    (handle, view, path)
}

/// Whether a line of text containing `part` shows.
pub(crate) fn shows(part: &str, handle: Handle, cx: &mut TestAppContext) -> bool {
    cx.update_window(handle.into(), |_, window, _| {
        (window.elements().iter()).any(|e| e.label().is_some_and(|l| l.contains(part)))
    })
    .unwrap()
}

pub(crate) fn exists(
    id: impl Into<gpui_kit::ElementId>,
    handle: Handle,
    cx: &mut TestAppContext,
) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

/// Replaces a field's text the way a paste does.
pub(crate) fn paste_into(input: EntityId, text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", input), cx);
        window.press("secondary-a", cx);
        window.press("secondary-v", cx);
    })
    .unwrap();
    settle(handle, cx);
}

/// Clicks the `ix`th item of the open dropdown menu.
pub(crate) fn menu_item(ix: usize, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(ix, cx)
    })
    .unwrap();
    settle(handle, cx);
}

fn kind(i: usize, handle: Handle, cx: &mut TestAppContext) {
    click_id(("body-kind", i), handle, cx);
}

/// A stray click on another body type and back loses nothing, as in Postman: None
/// emptied a JSON body for good, and leaving Form dropped its rows.
#[gpui_kit::test]
fn switching_the_body_type_and_back_keeps_what_was_there(cx: &mut TestAppContext) {
    let json = Body::Json {
        text: r#"{"a": 1}"#.into(),
    };
    let (handle, view, _) = on_body_tab("body-stash", "POST", json.clone(), cx);
    kind(0, handle, cx);
    assert_eq!(draft(&view, cx).body, Body::None);
    assert!(shows("This request has no body.", handle, cx));
    kind(1, handle, cx);
    assert_eq!(draft(&view, cx).body, json);
    kind(3, handle, cx);
    let key = view.read_with(cx, |v, cx| v.body.form.read(cx).field(None, 0));
    type_into(key, "q", handle, cx);
    let value = view.read_with(cx, |v, cx| v.body.form.read(cx).field(Some(0), 1));
    type_into(value, "1", handle, cx);
    let form = Body::Form {
        fields: vec![KeyValue::new("q", "1")],
    };
    assert_eq!(draft(&view, cx).body, form);
    kind(4, handle, cx);
    kind(3, handle, cx);
    assert_eq!(draft(&view, cx).body, form);
    // JSON <-> Text still carries the text across: that's a content-type fix.
    kind(1, handle, cx);
    let editor = view.read_with(cx, |v, _| v.body.text.entity_id());
    paste_into(editor, "plain", handle, cx);
    kind(2, handle, cx);
    let text = "plain".to_owned();
    assert_eq!(draft(&view, cx).body, Body::Text { text });
}

/// The raw body's language is its Content-Type header; XML gets laid out on a click.
#[gpui_kit::test]
fn a_raw_body_says_its_type_and_xml_comes_out_indented(cx: &mut TestAppContext) {
    let text = "<a><b>1</b></a>".to_owned();
    let (handle, view, _) = on_body_tab("raw-xml", "POST", Body::Text { text }, cx);
    let content_type = |cx: &mut TestAppContext| {
        let headers = draft(&view, cx).headers;
        let row = headers.iter().find(|r| r.key == "Content-Type");
        row.map(|r| r.value.clone())
    };
    let picked = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            window.find("raw-type").label().map(str::to_owned)
        })
        .unwrap()
    };
    assert_eq!(picked(cx).as_deref(), Some("Text"));
    click_id("raw-type", handle, cx);
    menu_item(1, handle, cx);
    assert_eq!(content_type(cx).as_deref(), Some("application/xml"));
    assert_eq!(picked(cx).as_deref(), Some("XML"));
    click_id("body-beautify", handle, cx);
    let Body::Text { text } = draft(&view, cx).body else {
        panic!("not text")
    };
    assert_eq!(text, "<a>\n  <b>1</b>\n</a>");
    let shown = view.read_with(cx, |v, cx| v.body.text.read(cx).value().to_string());
    assert_eq!(shown, text, "the editor shows it laid out");
    click_id("raw-type", handle, cx);
    menu_item(0, handle, cx);
    assert_eq!(content_type(cx), None, "plain text needs no header");
}

/// A JSON body is laid out and squeezed on a click, and flagged while it isn't JSON.
#[gpui_kit::test]
fn a_json_body_is_beautified_minified_and_flagged(cx: &mut TestAppContext) {
    let text = r#"{"a":1"#.to_owned();
    let (handle, view, _) = on_body_tab("json-body", "POST", Body::Json { text }, cx);
    assert!(shows("Not valid JSON", handle, cx));
    let editor = view.read_with(cx, |v, _| v.body.text.entity_id());
    paste_into(editor, r#"{"a":1}"#, handle, cx);
    assert!(!shows("Not valid JSON", handle, cx));
    click_id("body-beautify", handle, cx);
    let text = "{\n  \"a\": 1\n}".to_owned();
    assert_eq!(draft(&view, cx).body, Body::Json { text });
    click_id("body-minify", handle, cx);
    let text = r#"{"a":1}"#.to_owned();
    assert_eq!(draft(&view, cx).body, Body::Json { text });
}

/// Pasted Base64 shows how many bytes go out; Hex then spells the same bytes, and a
/// typo is flagged before Send.
#[gpui_kit::test]
fn typed_bytes_switch_between_base64_and_hex_as_the_same_bytes(cx: &mut TestAppContext) {
    let text = "SGVsbG8=".to_owned();
    let (handle, view, _) = on_body_tab("typed-bytes", "POST", Body::Base64 { text }, cx);
    assert!(shows("5 B as sent", handle, cx));
    click_id(("binary-kind", 2usize), handle, cx);
    let hex = "48 65 6c 6c 6f".to_owned();
    assert_eq!(draft(&view, cx).body, Body::Hex { text: hex.clone() });
    let shown = view.read_with(cx, |v, cx| v.body.bytes.read(cx).value().to_string());
    assert_eq!(shown, hex);
    click_id(("binary-kind", 1usize), handle, cx);
    let text = "SGVsbG8=".to_owned();
    assert_eq!(draft(&view, cx).body, Body::Base64 { text });
    click_id(("binary-kind", 2usize), handle, cx);
    let bytes = view.read_with(cx, |v, _| v.body.bytes.entity_id());
    paste_into(bytes, "4", handle, cx);
    assert_eq!(draft(&view, cx).body, Body::Hex { text: "4".into() });
    assert!(shows("odd number", handle, cx));
}

/// Each part picks its file, not only by typing `@path`; a form's fields send text only.
/// A part whose file isn't there says so before Send.
#[gpui_kit::test]
fn every_multipart_part_can_pick_a_file(cx: &mut TestAppContext) {
    let parts = vec![
        KeyValue::new("note", "hi"),
        KeyValue::new("photo", "@a.png"),
    ];
    let body = Body::Multipart {
        parts: parts.clone(),
    };
    let (handle, view, path) = on_body_tab("multipart-browse", "POST", body, cx);
    let pick = |ix: usize| (SharedString::from("multipart-file"), ix);
    assert!(exists(pick(0), handle, cx) && exists(pick(1), handle, cx));
    assert!(!exists(pick(2), handle, cx), "not the blank row");
    assert!(shows("File not found: a.png", handle, cx));
    let file = path.parent().unwrap().parent().unwrap().join("note.txt");
    std::fs::write(&file, "hi").unwrap();
    click_id(pick(0), handle, cx);
    cx.simulate_path_prompt_response(|_| Some(vec![file.clone()]));
    settle(handle, cx);
    let Body::Multipart { parts: now } = draft(&view, cx).body else {
        panic!("not multipart")
    };
    assert_eq!(now[0].value, format!("@{}", file.display()));
    // A file part of its own, named after the file.
    click_id("body-add-file", handle, cx);
    cx.simulate_path_prompt_response(|_| Some(vec![file.clone()]));
    settle(handle, cx);
    let Body::Multipart { parts: now } = draft(&view, cx).body else {
        panic!("not multipart")
    };
    assert_eq!(now.len(), 3);
    assert_eq!(now[2].key, "note");
    kind(3, handle, cx);
    let key = view.read_with(cx, |v, cx| v.body.form.read(cx).field(None, 0));
    type_into(key, "q", handle, cx);
    let form = (SharedString::from("form-file"), 0usize);
    assert!(!exists(form, handle, cx));
}

/// A file dropped on a binary body (or picked) becomes it, and what will go out shows
/// before Send.
#[gpui_kit::test]
fn a_file_dropped_on_a_binary_body_becomes_the_body(cx: &mut TestAppContext) {
    let (handle, view, path) = on_body_tab("binary-body", "POST", Body::None, cx);
    kind(5, handle, cx);
    let file = path.parent().unwrap().parent().unwrap().join("photo.png");
    std::fs::write(&file, [0u8; 2048]).unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        let path = view.read(cx).body.path.entity_id();
        let position = window.find(("input", path)).bounds().center();
        let paths = ExternalPaths(vec![file.clone()].into());
        let events = [
            FileDropEvent::Entered { position, paths },
            FileDropEvent::Submit { position },
        ];
        for event in events {
            window.dispatch_event(PlatformInput::FileDrop(event), cx);
        }
    })
    .unwrap();
    settle(handle, cx);
    let path = file.display().to_string();
    assert_eq!(draft(&view, cx).body, Body::File { path: path.clone() });
    let shown = view.read_with(cx, |v, cx| v.body.path.read(cx).value().to_string());
    assert_eq!(shown, path);
    assert!(shows("image/png", handle, cx));
    std::fs::remove_file(&file).unwrap();
    view.update(cx, |_, cx| cx.notify());
    settle(handle, cx);
    assert!(shows("File not found", handle, cx));
    // Or picked.
    let other = file.with_file_name("other.bin");
    std::fs::write(&other, [1u8; 3]).unwrap();
    click_id("body-browse", handle, cx);
    cx.simulate_path_prompt_response(|_| Some(vec![other.clone()]));
    settle(handle, cx);
    let path = other.display().to_string();
    assert_eq!(draft(&view, cx).body, Body::File { path });
    assert!(shows("3 B · application/octet-stream", handle, cx));
}

/// A 10 MB body took 3.6 GB to lay out for editing in egui. Past MAX_EDIT it gets a note
/// instead, and a paste that big still goes in at the cursor.
#[gpui_kit::test]
fn a_body_too_big_to_edit_gets_a_note_and_a_big_paste_still_lands(cx: &mut TestAppContext) {
    let text = "ab".to_owned();
    let (handle, view, _) = on_body_tab("big-body", "POST", Body::Json { text }, cx);
    let editor = view.read_with(cx, |v, _| v.body.text.entity_id());
    let big = "x".repeat(MAX_EDIT);
    cx.write_to_clipboard(ClipboardItem::new_string(big.clone()));
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", editor), cx);
        window.press("secondary-right", cx);
        window.press("left", cx);
    })
    .unwrap();
    press("secondary-v", handle, cx);
    let Body::Json { text } = draft(&view, cx).body else {
        panic!("still a JSON body");
    };
    assert!(text == format!("a{big}b"), "pasted at the cursor");
    assert!(shows("too big to edit", handle, cx));
    assert!(!exists(("input", editor), handle, cx), "no editor laid out");
    click_id("body-clear", handle, cx);
    let text = String::new();
    assert_eq!(draft(&view, cx).body, Body::Json { text });
    assert!(!shows("too big to edit", handle, cx));
}
