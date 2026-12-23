use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use apitool_core::appearance::Theme as Look;
use apitool_core::http::Response;
use apitool_core::logfile::Level;
use apitool_core::model::{Body, KeyValue};
use apitool_core::net::ProxyMode;
use apitool_core::stream::Event;
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::log::{Log, LogFilter};
use apitool_core::workbench::open::MAX_PARKED_RESPONSE;
use apitool_core::workbench::response::{Shown, external_type, into_view};
use apitool_core::workbench::tabs::{ReqTab, SettingsTab};
use apitool_core::workbench::tasks::{Outgoing, StreamSession};
use apitool_core::workbench::text::pretty_event;
use gpui_kit::base::Root;
use gpui_kit::component::{ActiveTheme as _, ThemeMode};
use gpui_kit::test::{TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{
    AppContext as _, Bounds, ElementId, Entity, Pixels, RenderImage, Role, ScrollDelta,
    TestAppContext, WindowHandle, point, px, size,
};

use super::{click, click_id, click_label, open, open_sized, press, settle, show, workspace};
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

fn put(
    view: &Entity<ApiWindow>,
    shown: Shown<Arc<RenderImage>>,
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
    // The rows of a new body are placed once it's laid out.
    settle(handle, cx);
}

fn put_head(view: &Entity<ApiWindow>, head: Response, handle: Handle, cx: &mut TestAppContext) {
    let shown = Shown {
        result: Ok(into_view(head)),
        tests: Vec::new(),
        logs: Vec::new(),
        past: None,
    };
    put(view, shown, handle, cx);
}

fn bytes_head(content_type: &str, bytes: Vec<u8>) -> Response {
    Response {
        bytes: Some(bytes),
        ..head(content_type, "")
    }
}

/// The request `users` open in a window `w` × `h`.
fn opened(
    name: &str,
    w: f32,
    h: f32,
    cx: &mut TestAppContext,
) -> (Handle, Entity<ApiWindow>, PathBuf) {
    let (ws, path) = workspace(name, "https://example.test/users");
    let (handle, view) = open_sized(ws, size(px(w), px(h)), cx);
    show(&view, path.clone(), handle, cx);
    (handle, view, path)
}

fn find(
    id: impl Into<ElementId>,
    handle: Handle,
    cx: &mut TestAppContext,
) -> Option<Bounds<Pixels>> {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| {
        window.try_find(id).map(|e| e.bounds())
    })
    .unwrap()
}

fn at(id: impl Into<ElementId>, handle: Handle, cx: &mut TestAppContext) -> Bounds<Pixels> {
    let id = id.into();
    find(id.clone(), handle, cx).unwrap_or_else(|| panic!("no {id:?}"))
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
    find(id, handle, cx).is_some()
}

fn update(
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

fn resp_tab(ix: usize, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("resp-tabs").click(ix, cx)
    })
    .unwrap();
    settle(handle, cx);
}

fn status(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> String {
    view.read_with(cx, |v, _| v.wb.status.clone())
}

fn inside(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    let e = px(0.5);
    inner.left() >= outer.left() - e
        && inner.top() >= outer.top() - e
        && inner.right() <= outer.right() + e
        && inner.bottom() <= outer.bottom() + e
}

fn window_rect(w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(0.), px(0.)), size(px(w), px(h)))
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
    panic!("timed out: {}", status(view, cx));
}

/// What's drawn on top of other text, buttons past `window`, and what a scrolled list
/// meant to cut off draws outside it: visible elements read out as something, neither
/// inside the other, overlapping by more than a sliver.
fn crowded(
    window: Bounds<Pixels>,
    modal: Option<&'static str>,
    handle: Handle,
    cx: &mut TestAppContext,
) -> Vec<String> {
    let modal = modal.map(ElementId::from);
    let clipping: [ElementId; 2] = ["settings-body".into(), "cookie-list".into()];
    cx.update_window(handle.into(), |_, w, _| {
        let all = w.elements();
        let clips: Vec<_> = (all.iter())
            .filter(|e| e.path().last().is_some_and(|id| clipping.contains(id)))
            .map(|e| (e.path().to_vec(), e.bounds()))
            .collect();
        let mut found = Vec::new();
        let shown: Vec<_> = (all.iter())
            .filter(|e| e.visible() && e.label().is_some_and(|l| !l.is_empty()))
            // What a dialog covers can't be read anyway.
            .filter(|e| modal.as_ref().is_none_or(|m| e.path().contains(m)))
            .filter(|e| e.bounds().size.width > px(1.) && e.bounds().size.height > px(1.))
            .filter_map(|e| {
                let cut = (clips.iter())
                    .filter(|(path, _)| e.path().starts_with(path))
                    .fold(e.bounds(), |b, (_, clip)| b.intersect(clip));
                if cut.size.width <= px(1.) || cut.size.height <= px(1.) {
                    found.push(format!(
                        "{:?} drawn outside its pane: {:?}",
                        e.label(),
                        e.bounds()
                    ));
                    return None;
                }
                Some((e, cut))
            })
            .collect();
        for (i, (a, ab)) in shown.iter().enumerate() {
            if a.role() == Some(Role::Button) && !inside(window, *ab) {
                found.push(format!("{:?} past the window: {ab:?}", a.label()));
            }
            for (b, bb) in &shown[i + 1..] {
                let nested = a.path().starts_with(b.path()) || b.path().starts_with(a.path());
                let both = ab.intersect(bb);
                if !nested && both.size.width > px(2.) && both.size.height > px(2.) {
                    found.push(format!(
                        "{:?} {:?} over {:?} {:?}",
                        a.label(),
                        ab,
                        b.label(),
                        bb
                    ));
                }
            }
        }
        found
    })
    .unwrap()
}

/// Lines of the body editor hidden by a fold.
fn hidden(view: &Entity<ApiWindow>, line: usize, cx: &mut TestAppContext) -> bool {
    view.read_with(cx, |v, cx| {
        v.response
            .read(cx)
            .display_map()
            .is_buffer_line_hidden(line)
    })
}

/// Points at the body's gutter, which shows its fold arrows, and clicks the `ix`th.
fn fold_arrow(ix: usize, view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) {
    let row = view
        .read_with(cx, |v, cx| v.response.read(cx).row_bounds(0))
        .unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.pointer_move(point(row.left() + px(8.), row.center().y), None, cx);
        window.render_frame(cx);
        window.click(("fold-icon", ix), cx);
    })
    .unwrap();
    settle(handle, cx);
}

/// A block folded from the gutter hides its lines, also wrapped; Find jumps to a hit
/// inside a fold and opens just the folds around it.
#[gpui_kit::test]
fn a_folded_json_block_hides_its_lines_until_find_needs_them(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("fold", 1200., 1200., cx);
    let long = "z".repeat(400);
    let body = format!(r#"{{"a":{{"x":"NEEDLE","y":2}},"w":"{long}","list":[1,2],"b":"tail"}}"#);
    put_head(&view, head("application/json", body), handle, cx);
    // {, "a": {, "x", "y", }, "w", "list": [, 1, 2, ], "b", }
    let starts = view.read_with(cx, |v, cx| {
        let r = v.response.read(cx);
        r.fold_candidates()
            .iter()
            .map(|f| f.start_line)
            .collect::<Vec<_>>()
    });
    assert_eq!(
        starts,
        [0, 1, 6],
        "the body, \"a\" and \"list\" open blocks"
    );
    fold_arrow(1, &view, handle, cx);
    assert!(
        hidden(&view, 2, cx) && hidden(&view, 3, cx),
        "x and y fold away"
    );
    assert!(!hidden(&view, 6, cx));
    fold_arrow(1, &view, handle, cx);
    assert!(!hidden(&view, 2, cx), "and come back");

    // Wrapped, a fold hides the rows of its lines, not those of "w" above it.
    click("resp-wrap", handle, cx);
    fold_arrow(2, &view, handle, cx);
    assert!(hidden(&view, 7, cx) && hidden(&view, 8, cx));
    assert!(!hidden(&view, 6, cx) && !hidden(&view, 10, cx));
    fold_arrow(0, &view, handle, cx);
    assert!(hidden(&view, 10, cx));
    press("secondary-f", handle, cx);
    cx.update_window(handle.into(), |_, window, cx| window.input("needle", cx))
        .unwrap();
    settle(handle, cx);
    assert!(!hidden(&view, 2, cx), "the hit is shown");
    let folded = view.read_with(cx, |v, cx| {
        let r = v.response.read(cx);
        r.display_map()
            .folded_ranges()
            .iter()
            .map(|f| f.start_line)
            .collect::<Vec<_>>()
    });
    assert_eq!(folded, [6], "list stays folded");
}

/// 10-30: a `+` left of a line filters to that value's path, every array index as
/// `[*]`: clicked on one market's createdAt, it lists them all.
#[gpui_kit::test]
fn the_plus_by_a_line_filters_to_its_value(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("json-pick", 1200., 800., cx);
    // A body longer than the pane: a `+` only by a line shown whole, none under the pane.
    let rows: Vec<String> = (0..80).map(|i| format!(r#"{{"id":{i}}}"#)).collect();
    put_head(
        &view,
        head("application/json", format!("[{}]", rows.join(","))),
        handle,
        cx,
    );
    let pane = at("response-pane", handle, cx);
    let picks: Vec<Bounds<Pixels>> = cx
        .update_window(handle.into(), |_, window, _| {
            (window.elements().into_iter())
                .filter(|e| format!("{:?}", e.path().last()).contains("json-pick"))
                .map(|e| e.bounds())
                .collect()
        })
        .unwrap();
    assert!(picks.len() > 4, "{}", picks.len());
    for pick in picks {
        assert!(inside(pane, pick), "{pick:?} past {pane:?}");
    }
    let body = r#"{"code":0,"message":"success","data":{"items":[
        {"market":{"id":"019f69d0-2d23-7645-bfd2-b589ef44a2f5","createdAt":1784186678563374639}},
        {"market":{"id":"b","createdAt":2}}]}}"#;
    put_head(&view, head("application/json", body), handle, cx);
    assert!(
        !exists(("json-pick", 0usize), handle, cx),
        "the root is no value"
    );
    assert!(exists(("json-pick", 1usize), handle, cx));
    click_id(("json-pick", 8usize), handle, cx);
    let (applied, text) = view.read_with(cx, |v, _| {
        let view = crate::response::view(&v.wb).unwrap();
        (view.applied.clone(), view.text.clone())
    });
    assert_eq!(applied, "$.data.items[*].market.createdAt");
    assert_eq!(text, "[\n  1784186678563374639,\n  2\n]");
    let recent = view.read_with(cx, |v, _| v.wb.recent_filters.clone());
    assert_eq!(recent[0], applied);
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.ws.load_state().recent_filters[0].clone()),
        applied
    );
    // Filtered, the lines aren't the body's: no `+` until it's whole again.
    settle(handle, cx);
    assert!(!exists(("json-pick", 1usize), handle, cx));
}

/// Copy takes what the tab shows and says so; tabs of rows (Console) have none.
#[gpui_kit::test]
fn response_copy_takes_what_the_tab_shows_and_says_so(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("copy-tab", 1200., 800., cx);
    let shown = Shown {
        result: Ok(into_view(head("application/json", r#"{"a":1}"#))),
        tests: Vec::new(),
        logs: vec!["hi".into()],
        past: None,
    };
    put(&view, shown, handle, cx);
    let copy = |cx: &mut TestAppContext| {
        click("resp-copy", handle, cx);
        cx.read_from_clipboard().and_then(|c| c.text())
    };
    resp_tab(1, handle, cx);
    assert_eq!(
        copy(cx).as_deref(),
        Some("content-type: application/json\n")
    );
    assert_eq!(status(&view, cx), "Copied the headers");
    resp_tab(0, handle, cx);
    assert!(copy(cx).is_some_and(|t| t.contains("\"a\"")));
    assert_eq!(status(&view, cx), "Copied the body");
    // Body, Headers, Tests, Console.
    resp_tab(3, handle, cx);
    assert!(!exists("resp-copy", handle, cx));
}

/// What this pane can't draw goes to the browser (or PDF viewer) with the bytes that
/// came: a PDF read as text would be mangled. Save… names a PDF for its type too.
#[gpui_kit::test]
fn html_pdf_and_svg_open_outside_with_their_own_extension(cx: &mut TestAppContext) {
    let typed = |t: &str| external_type(&head(t, ""));
    assert_eq!(typed("text/html; charset=utf-8"), Some("html"));
    assert_eq!(typed("application/pdf"), Some("pdf"));
    assert_eq!(typed("image/svg+xml"), Some("svg"));
    assert_eq!(typed("application/json"), None);
    let (handle, view, _) = opened("report", 1200., 800., cx);
    put_head(&view, head("application/json", "{}"), handle, cx);
    assert!(!exists("resp-open", handle, cx), "JSON is shown here");
    let pdf = b"%PDF-1.7\n\xe2\xe3\xcf\xd3".to_vec();
    put_head(&view, bytes_head("application/pdf", pdf), handle, cx);
    assert!(exists("resp-open", handle, cx));
    click("resp-save", handle, cx);
    let path = view.read_with(cx, |v, _| match &v.wb.dialog {
        Some(Dialog::SaveBody { path, .. }) => path.clone(),
        _ => panic!("the save dialog should be open"),
    });
    assert!(path.ends_with(".pdf"), "{path}");
}

/// The pixels of the picture the body shows, and the window's scale.
fn drawn(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
) -> (Option<[i32; 2]>, f32) {
    let scale = cx
        .update_window(handle.into(), |_, window, _| window.scale_factor())
        .unwrap();
    let size = view.read_with(cx, |v, _| {
        let image = crate::response::view(&v.wb)?
            .image
            .as_ref()?
            .as_ref()
            .ok()?;
        let s = image.0.size(0);
        Some([s.width.0, s.height.0])
    });
    (size, scale)
}

/// An SVG is drawn sharp on a HiDPI screen (the screen's scale times its size), yet no
/// bigger than the GPU takes; the size shown is the SVG's own.
#[gpui_kit::test]
fn an_svg_is_drawn_at_the_screens_scale_within_the_gpus_limit(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("svg-scale", 1200., 800., cx);
    let svg = |w: u32, h: u32| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}"><rect width="{w}" height="{h}" fill="#ff0000"/></svg>"##
        )
    };
    put_head(&view, head("image/svg+xml", svg(120, 80)), handle, cx);
    let (pixels, scale) = drawn(&view, handle, cx);
    let at = |n: u32| (n as f32 * scale).ceil() as i32;
    assert_eq!(pixels, Some([at(120), at(80)]));
    assert_eq!(
        label("picture-size", handle, cx).as_deref(),
        Some("120 × 80")
    );
    put_head(&view, head("image/svg+xml", svg(9000, 3000)), handle, cx);
    let (pixels, _) = drawn(&view, handle, cx);
    assert_eq!(pixels, Some([4096, 1366]), "within the GPU's limit");
    assert_eq!(
        label("picture-size", handle, cx).as_deref(),
        Some("9000 × 3000")
    );
    put_head(&view, head("image/svg+xml", "<svg"), handle, cx);
    let note = label("picture-error", handle, cx).unwrap_or_default();
    assert!(note.starts_with("This SVG can't be drawn"), "{note}");
}

/// A PDF page is drawn sharp at the screen's scale, sized in points; what isn't a PDF
/// hayro can read is an error, never a crash: the bytes are the server's.
#[gpui_kit::test]
fn a_pdf_page_is_drawn_and_a_broken_one_is_an_error(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("pdf-scale", 1200., 800., cx);
    let pdf = super::response::pdf_of(&["1 0 0", "0 0 1"]);
    put_head(&view, bytes_head("application/pdf", pdf), handle, cx);
    let (pixels, scale) = drawn(&view, handle, cx);
    let at = |n: u32| (n as f32 * scale).round() as i32;
    assert_eq!(pixels, Some([at(200), at(100)]));
    assert_eq!(
        label("picture-size", handle, cx).as_deref(),
        Some("200 × 100")
    );
    assert_eq!(
        label("page-label", handle, cx).as_deref(),
        Some("Page 1 of 2")
    );
    put_head(
        &view,
        bytes_head("application/pdf", b"%PDF-1.4 garbage".to_vec()),
        handle,
        cx,
    );
    let note = label("picture-error", handle, cx).unwrap_or_default();
    assert!(note.contains("not a PDF it can read"), "{note}");
    assert!(
        exists("resp-save-binary", handle, cx),
        "the bytes can still be kept"
    );
}

/// A small file can claim a huge picture: decoding one would take more RAM than a VDI
/// has. This PNG of zeros is a few KB, and 70 MB decoded.
#[gpui_kit::test]
fn an_image_too_big_to_decode_is_refused(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("huge-image", 1200., 800., cx);
    let img = image::GrayImage::new(8400, 8400);
    let mut png = Vec::new();
    (img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)).unwrap();
    put_head(&view, bytes_head("image/png", png), handle, cx);
    let note = label("picture-error", handle, cx).unwrap_or_default();
    assert!(note.contains("limit"), "{note}");
}

/// Ten background tabs of big responses would be more than the VDI has free: a big
/// one isn't kept, and coming back says why it's gone. A small one is kept.
#[gpui_kit::test]
fn background_tabs_keep_only_small_responses(cx: &mut TestAppContext) {
    let (handle, view, r) = opened("parked", 1200., 800., cx);
    let s = view.read_with(cx, |v, _| {
        v.wb.ws.create_request(&v.wb.ws.collections(), "s").unwrap()
    });
    update(&view, handle, cx, |v| {
        v.wb.reload();
        // Pinned: a preview tab would be reused for `s` rather than parked.
        v.wb.activate(r.clone(), true);
        v.wb.activate(s.clone(), true);
    });
    let tab = |ix: usize, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.within("tab-bar").click(ix, cx)
        })
        .unwrap();
        settle(handle, cx);
    };
    for (size, kept) in [(MAX_PARKED_RESPONSE + 1, false), (100, true)] {
        tab(0, cx);
        put_head(&view, head("text/plain", "x".repeat(size)), handle, cx);
        tab(1, cx);
        tab(0, cx);
        assert_eq!(
            view.read_with(cx, |v, _| v.wb.response.is_some()),
            kept,
            "{size} bytes"
        );
        assert_eq!(
            status(&view, cx).contains("wasn't kept"),
            !kept,
            "{}",
            status(&view, cx)
        );
        update(&view, handle, cx, |v| v.wb.status.clear());
    }
}

fn settings_tab(ix: usize, handle: Handle, cx: &mut TestAppContext) {
    click_id(("settings-tab", ix), handle, cx);
}

/// What's picked in Network goes out only on Apply, beside Close: closing drops the rest,
/// saying so, and reopened it shows what's in use.
#[gpui_kit::test]
fn network_is_a_settings_tab_applied_only_on_apply(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view, _) = opened("network-tab", 1200., 800., cx);
    press("secondary-,", handle, cx);
    settings_tab(1, handle, cx);
    let proxy = |cx: &mut TestAppContext| view.read_with(cx, |v, _| v.wb.network.proxy);
    click_label("None", handle, cx);
    assert_eq!(proxy(cx), ProxyMode::System, "not before Apply");
    let (apply, close) = (
        at("settings-apply", handle, cx),
        at("settings-close", handle, cx),
    );
    assert_eq!(
        apply.center().y,
        close.center().y,
        "Apply sits beside Close"
    );
    click("settings-apply", handle, cx);
    assert_eq!(proxy(cx), ProxyMode::None);
    wait(&view, handle, cx, |v| v.wb.status.contains("applied"));
    click_label("Manual", handle, cx);
    click("settings-close", handle, cx);
    assert!(!view.read_with(cx, |v, _| v.wb.settings));
    assert_eq!(proxy(cx), ProxyMode::None, "Close drops it");
    assert!(
        status(&view, cx).contains("not applied"),
        "{}",
        status(&view, cx)
    );
    press("secondary-,", handle, cx);
    let shown = view.read_with(cx, |v, _| v.wb.network_editor.as_ref().map(|n| n.proxy));
    assert_eq!(
        shown,
        Some(ProxyMode::None),
        "reopened, it shows what's in use"
    );
}

/// The VDI case: WPAD found an intranet page, so requests go out directly. Network
/// settings say why, not that Windows' script "will be used".
#[gpui_kit::test]
fn network_settings_say_why_the_system_script_was_skipped(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("pac-skipped", 1200., 800., cx);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut clients = rt
        .block_on(apitool_core::net::build_client(Default::default()))
        .unwrap();
    let why = "The system's proxy script http://wpad/wpad.dat can't be used, so requests go \
               out directly (as in a browser).\nPAC script: not JavaScript";
    clients.note = Some(why.into());
    update(&view, handle, cx, |v| {
        v.wb.client = Arc::new(tokio::sync::OnceCell::new_with(Some(Ok(clients))));
        (v.wb.settings, v.wb.settings_tab) = (true, SettingsTab::Network);
    });
    assert_eq!(label("proxy-note", handle, cx).as_deref(), Some(why));
    // Another mode picked: its own hint, as the note is about System.
    click_label("None", handle, cx);
    assert_eq!(
        label("proxy-note", handle, cx).as_deref(),
        Some("Connect directly, ignoring OS settings.")
    );
}

/// A Settings combo says what it sets beside it: its choices alone ("Check every day",
/// "Claude Code") left the question to guess.
#[gpui_kit::test]
fn settings_combos_say_what_they_set(cx: &mut TestAppContext) {
    let (handle, _, _) = opened("settings-labels", 1200., 800., cx);
    press("secondary-,", handle, cx);
    for (tab, name, combo) in [
        (2, "update-check-label", "update-check"),
        (3, "mcp-client-label", "mcp-client"),
    ] {
        settings_tab(tab, handle, cx);
        let (name, combo) = (at(name, handle, cx), at(combo, handle, cx));
        let gap = combo.left() - name.right();
        assert!(
            (combo.center().y - name.center().y).abs() < px(4.),
            "{name:?} {combo:?}"
        );
        assert!(px(0.) <= gap && gap < px(24.), "{name:?} {combo:?}");
    }
}

/// Settings show a change at once, and it's still there after a restart.
#[gpui_kit::test]
fn settings_apply_at_once_and_are_kept(cx: &mut TestAppContext) {
    let (ws, path) = workspace("settings-kept", "https://example.test/users");
    let (handle, view) = open(ws.clone(), cx);
    show(&view, path, handle, cx);
    press("secondary-,", handle, cx);
    click_id(("theme", 1usize), handle, cx);
    assert_eq!(cx.update(|cx| cx.theme().mode), ThemeMode::Light);
    // The log's level too, from a menu.
    click("log-level", handle, cx);
    let debug = Level::ALL.iter().position(|l| *l == Level::Debug).unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.within("popup-menu").click(debug, cx)
    })
    .unwrap();
    settle(handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.log_level), Level::Debug);
    click("settings-close", handle, cx);
    assert!(!view.read_with(cx, |v, _| v.wb.settings));
    cx.update(|cx| {
        cx.update_window(handle.into(), |_, window, _| window.remove_window())
            .unwrap()
    });
    let (_, again) = open(ws, cx);
    let kept = again.read_with(cx, |v, _| (v.wb.appearance.theme, v.wb.log_level));
    assert_eq!(kept, (Look::Light, Level::Debug));
    assert_eq!(cx.update(|cx| cx.theme().mode), ThemeMode::Light);
    apitool_core::logfile::set_level(Level::Info);
}

/// Every dialog's footer reads the same way: its actions, then Close, from the left;
/// what deletes for good stands apart at the right.
#[gpui_kit::test]
fn dialog_footers_read_the_same_way(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("footers", 1200., 800., cx);
    update(&view, handle, cx, |v| {
        (v.wb.settings, v.wb.settings_tab) = (true, SettingsTab::Network)
    });
    let (apply, close, first) = (
        at("settings-apply", handle, cx),
        at("settings-close", handle, cx),
        at(("settings-tab", 0usize), handle, cx),
    );
    assert!(
        (apply.left() - first.left()).abs() <= px(2.),
        "{apply:?} {first:?}"
    );
    assert!(apply.right() < close.left());
    let url = reqwest::Url::parse("http://a.test/").unwrap();
    update(&view, handle, cx, |v| {
        v.wb.settings = false;
        v.wb.cookies.set(&url, "sid", "1").unwrap();
        v.wb.cookie_manager = true;
    });
    let (clear, close) = (
        at("cookies-clear", handle, cx),
        at("cookies-close", handle, cx),
    );
    assert!(
        clear.left() > close.right() + px(40.),
        "{clear:?} {close:?}"
    );
}

/// Each dialog keeps its own size: one opened after another is as tall as it needs,
/// its last row above its footer.
#[gpui_kit::test]
fn a_dialog_opens_at_its_own_size_whatever_came_before(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("dialog-size", 1200., 800., cx);
    press("secondary-o", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.dialog.is_some()));
    press("escape", handle, cx);
    press("secondary-,", handle, cx);
    let (last, close) = (
        at("keep-responses", handle, cx),
        at("settings-close", handle, cx),
    );
    assert!(
        last.bottom() <= close.top(),
        "cut off: {last:?} above {close:?}"
    );
    let body = at("settings-body", handle, cx);
    assert!(inside(body, last), "cut off: {last:?} in {body:?}");
}

/// 0.163.1 feedback: 「游標移到某些字 或是字的icon上 看起來字會移動」. Pointing at a
/// choice moves nothing: not its text, nor what comes after it.
#[gpui_kit::test]
fn regression_fb20261125a_pointing_at_a_choice_moves_nothing(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("pointing", 1200., 800., cx);
    put_head(&view, head("application/json", r#"{"a":1}"#), handle, cx);
    let layout = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            (window.elements().into_iter())
                .filter(|e| {
                    !e.path()
                        .iter()
                        .any(|id| format!("{id:?}").contains("tooltip"))
                })
                .map(|e| (format!("{:?}", e.path()), e.bounds()))
                .collect::<std::collections::HashMap<_, _>>()
        })
        .unwrap()
    };
    let choices: Vec<Bounds<Pixels>> = cx
        .update_window(handle.into(), |_, window, _| {
            (window.elements().into_iter())
                .filter(|e| matches!(e.role(), Some(Role::Tab | Role::Button | Role::RadioButton)))
                .map(|e| e.bounds())
                .collect()
        })
        .unwrap();
    assert!(choices.len() > 10, "{}", choices.len());
    let before = layout(cx);
    for choice in choices {
        cx.update_window(handle.into(), |_, window, cx| {
            window.pointer_move(choice.center(), None, cx)
        })
        .unwrap();
        settle(handle, cx);
        let now = layout(cx);
        for (path, bounds) in &now {
            if let Some(was) = before.get(path) {
                assert_eq!(bounds, was, "pointing at {choice:?} moved {path}");
            }
        }
    }
}

/// 0.163.2 feedback, the dialogs: in the smallest window Settings was taller than it,
/// its edges outside and Close with them. Each is inside the window now.
#[gpui_kit::test]
fn regression_fb20261126b_a_dialog_is_inside_the_smallest_window(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("small-dialogs", 720., 480., cx);
    let window = window_rect(720., 480.);
    press("secondary-,", handle, cx);
    for tab in 0..5usize {
        settings_tab(tab, handle, cx);
        for id in ["settings-close", "settings-body"] {
            let b = at(id, handle, cx);
            assert!(inside(window, b), "tab {tab}: {id} at {b:?}");
        }
        assert!(inside(window, at(("settings-tab", 4usize), handle, cx)));
    }
    press("escape", handle, cx);
    let url = reqwest::Url::parse("http://a.test/").unwrap();
    update(&view, handle, cx, |v| {
        for i in 0..40 {
            v.wb.cookies.set(&url, &format!("c{i:02}"), "1").unwrap();
        }
        v.wb.cookie_manager = true;
    });
    for id in ["cookies-close", "cookies-clear"] {
        assert!(inside(window, at(id, handle, cx)), "{id}");
    }
    update(&view, handle, cx, |v| v.wb.cookie_manager = false);
    press("secondary-n", handle, cx);
    assert!(inside(window, at("name-submit", handle, cx)));
}

/// A NATS request with a message of its log opened, as a click on its row leaves it.
fn a_message_open(view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) {
    update(view, handle, cx, |v| {
        let open = v.wb.open.as_mut().unwrap();
        (open.draft.method, open.draft.url) = ("NATS".into(), "nats://127.0.0.1:4222".into());
        let mut log = Log::default();
        log.push(Duration::ZERO, Event::Open("connected".into()));
        let message = |i: u64| format!(r#"[orders.new] {{"id": {i}, "sku": "A-{i}", "qty": 2}}"#);
        for i in 0..30 {
            log.push(Duration::from_millis(40 * i), Event::In(message(i)));
        }
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        v.wb.stream = Some(StreamSession {
            path: open.path.clone(),
            started: Instant::now(),
            opened: SystemTime::now(),
            log: Arc::new(std::sync::Mutex::new(log)),
            selected: Some((4, pretty_event(&message(3)))),
            outgoing: Some(Outgoing::Nats(tx)),
            grpc: None,
            socketio: false,
            live: true,
            filter: LogFilter::default(),
            abort: v.wb.rt.spawn(async {}).abort_handle(),
        });
    });
    settle(handle, cx);
}

/// 0.164.1 feedback: 「websocket 訂閱時 有Connected x s. x events icon，icon 會因為event
/// 數量已經連線秒數變動而改位置」. Whatever follows a number that changes by itself, or by a
/// button beside it, stays where it is; so do a tab's neighbours when it gets its dot.
#[gpui_kit::test]
fn regression_fb20261223a_what_follows_a_changing_number_stays_put(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("steady", 1200., 800., cx);
    a_message_open(&view, handle, cx);
    let bar = |secs: u64, events: usize, cx: &mut TestAppContext| {
        update(&view, handle, cx, |v| {
            let s = v.wb.stream.as_mut().unwrap();
            s.started = Instant::now()
                .checked_sub(Duration::from_secs(secs))
                .unwrap();
            let mut log = s.log.lock().unwrap();
            while log.events.len() < events {
                log.push(Duration::ZERO, Event::In("tick".into()));
            }
        });
        let count = at("stream-count", handle, cx).left();
        let buttons = ["stream-clear", "sent-only", "received-only"];
        (count, buttons.map(|id| at(id, handle, cx)))
    };
    let before = bar(1, 31, cx);
    for (secs, events) in [(8, 99), (10, 100), (111, 999), (1000, 1000)] {
        let now = bar(secs, events, cx);
        assert_eq!(now, before, "connected {secs} s, {events} events");
    }
    update(&view, handle, cx, |v| {
        v.wb.stream = None;
        let d = &mut v.wb.open.as_mut().unwrap().draft;
        (d.method, d.url) = ("GET".into(), "https://example.test/users".into());
    });

    let steps = |cx: &mut TestAppContext| ["find-prev", "find-next"].map(|id| at(id, handle, cx));
    put_head(&view, head("text/plain", "a\n".repeat(120)), handle, cx);
    press("secondary-f", handle, cx);
    let before = steps(cx);
    cx.update_window(handle.into(), |_, window, cx| window.input("a", cx))
        .unwrap();
    settle(handle, cx);
    assert_eq!(label("find-count", handle, cx).as_deref(), Some("1/120"));
    assert_eq!(steps(cx), before, "matches counted");
    for _ in 0..100 {
        click("find-next", handle, cx);
    }
    assert_eq!(label("find-count", handle, cx).as_deref(), Some("101/120"));
    assert_eq!(steps(cx), before, "at a longer number");

    let pdf = super::response::pdf_of(&["1 0 0"; 10]);
    put_head(&view, bytes_head("application/pdf", pdf), handle, cx);
    let before = at("page-next", handle, cx);
    for _ in 0..9 {
        click("page-next", handle, cx);
    }
    assert_eq!(at("page-next", handle, cx), before);

    let tabs = |cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, _| {
            (window.elements().into_iter())
                .filter(|e| e.role() == Some(Role::Tab))
                .map(|e| e.bounds())
                .collect::<Vec<_>>()
        })
        .unwrap()
    };
    let before = (tabs(cx), at("request-name", handle, cx));
    assert!(before.0.len() > 8, "{before:?}");
    update(&view, handle, cx, |v| {
        v.wb.open.as_mut().unwrap().draft.pre_request = "f();".into()
    });
    assert!(view.read_with(cx, |v, _| v.wb.tab_dirty(0)));
    let now = (tabs(cx), at("request-name", handle, cx));
    assert_eq!(now, before, "a tab got its dot");
    let dot = at(("req-tab-dot", 4usize), handle, cx);
    let shown = |tab: &Bounds<Pixels>| tab.intersect(&dot) == dot;
    assert!(now.0.iter().any(shown), "{dot:?} is cut off: {now:?}");
}

/// 0.164.1 feedback: 「request body如果是很大的JSON 往下捲動 body類型跟 beautify,minify
/// 會看不到」. The body's type and tools stay in view however far down it one reads. A
/// form's rows are all reached: the ones past the pane's end were cut off, with nothing
/// to scroll.
#[gpui_kit::test]
fn regression_fb20261223b_the_bodys_type_stays_in_view_down_a_long_body(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("pinned-tools", 1200., 800., cx);
    let window = window_rect(1200., 800.);
    let show = |body: Body, cx: &mut TestAppContext| {
        update(&view, handle, cx, |v| {
            v.wb.req_tab = ReqTab::Body;
            let d = &mut v.wb.open.as_mut().unwrap().draft;
            (d.method, d.body) = ("POST".into(), body);
        });
        settle(handle, cx);
    };
    let scroll = |id: ElementId, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.scroll(id, ScrollDelta::Pixels(point(px(0.), px(-100_000.))), cx)
        })
        .unwrap();
        settle(handle, cx);
    };
    let kinds = |cx: &mut TestAppContext| at(("body-kind", 0usize), handle, cx);

    let text = format!("[\n{}  0\n]", "  1,\n".repeat(3000));
    show(Body::Json { text }, cx);
    let tools =
        |cx: &mut TestAppContext| ["body-beautify", "body-minify"].map(|id| at(id, handle, cx));
    let before = (kinds(cx), tools(cx));
    let editor = view.read_with(cx, |v, _| v.body.text.entity_id());
    scroll(("input", editor).into(), cx);
    assert_eq!((kinds(cx), tools(cx)), before);

    let row = |i: usize| KeyValue::new(format!("k{i}"), "v");
    let fields: Vec<_> = (0..100).map(row).collect();
    let parts = fields.clone();
    for body in [Body::Form { fields }, Body::Multipart { parts }] {
        let form = matches!(body, Body::Form { .. });
        show(body, cx);
        let rows = ("body-rows", if form { 3usize } else { 4 });
        let before = kinds(cx);
        let last = view.read_with(cx, |v, cx| {
            let table = if form {
                &v.body.form
            } else {
                &v.body.multipart
            };
            table.read(cx).field(Some(99), 0)
        });
        let shown = find(("input", last), handle, cx);
        assert!(shown.is_none_or(|at| !inside(window, at)));
        scroll(rows.into(), cx);
        let pane = at(rows, handle, cx);
        let now = at(("input", last), handle, cx);
        assert!(inside(pane, now), "{now:?} in {pane:?}");
        assert_eq!(kinds(cx), before);
    }
}

/// 0.163.2 feedback: 「在視窗不夠大的狀況下 點開nats 訊息 會發生重疊」. The opened message
/// and the log were drawn on each other; with the height for one of them only, the
/// message has it: it is what was asked for.
#[gpui_kit::test]
fn regression_fb20261126b_an_opened_message_is_not_written_over_in_a_small_window(
    cx: &mut TestAppContext,
) {
    for (w, h) in [(720., 480.), (900., 560.), (1100., 640.)] {
        for shrunk in [false, true] {
            let name = format!("small-{w}-{shrunk}");
            let (handle, view, _) = match shrunk {
                false => opened(&name, w, h, cx),
                true => opened(&name, 1200., 800., cx),
            };
            a_message_open(&view, handle, cx);
            if shrunk {
                cx.simulate_window_resize(handle.into(), size(px(w), px(h)));
                settle(handle, cx);
            }
            let window = window_rect(w, h);
            let over = crowded(window, None, handle, cx);
            assert!(over.is_empty(), "{w}x{h}, shrunk {shrunk}: {over:#?}");
            let (pane, message) = (
                at("response-pane", handle, cx),
                at("stream-detail", handle, cx),
            );
            assert!(inside(window, pane), "{w}x{h}, shrunk {shrunk}: {pane:?}");
            let read = message.intersect(&pane).size.height;
            assert!(
                read >= px(40.),
                "{w}x{h}, shrunk {shrunk}: {read:?} of the message {message:?} in {pane:?}"
            );
            cx.update_window(handle.into(), |_, window, _| window.remove_window())
                .unwrap();
        }
    }
}

/// The same feedback's 「其他可能也會」: the screens of the smallest window the app
/// allows, no text of any of them written over another, no button past the window.
#[gpui_kit::test]
fn regression_fb20261126b_no_screen_of_the_smallest_window_writes_over_its_text(
    cx: &mut TestAppContext,
) {
    let (handle, view, _) = opened("small-tour", 720., 480., cx);
    let window = window_rect(720., 480.);
    let mut found = Vec::new();
    let mut look = |name: &str, modal: Option<&'static str>, cx: &mut TestAppContext| {
        let over = crowded(window, modal, handle, cx);
        found.extend(over.into_iter().map(|o| format!("{name}: {o}")));
    };
    for tab in [
        ReqTab::Params,
        ReqTab::Headers,
        ReqTab::Body,
        ReqTab::Auth,
        ReqTab::Vars,
        ReqTab::Scripts,
        ReqTab::Settings,
        ReqTab::Docs,
    ] {
        update(&view, handle, cx, |v| v.wb.req_tab = tab);
        look(&format!("request tab {}", tab as usize), None, cx);
    }
    let rows: Vec<String> = (0..60)
        .map(|i| format!(r#"{{"id":{i},"b":"x"}}"#))
        .collect();
    let body = format!("[{}]", rows.join(","));
    put_head(&view, head("application/json", body), handle, cx);
    look("response", None, cx);
    resp_tab(1, handle, cx);
    look("response headers", None, cx);
    press("secondary-,", handle, cx);
    for tab in 0..5usize {
        settings_tab(tab, handle, cx);
        look(&format!("settings {tab}"), Some("settings"), cx);
    }
    press("escape", handle, cx);
    update(&view, handle, cx, |v| v.wb.cookie_manager = true);
    look("cookies", Some("cookies"), cx);
    assert!(found.is_empty(), "{found:#?}");
}

/// fb20261127a: 「視窗縮小後再放大，被壓小的窗格會停在壓小後的尺寸，要手動拖回」. A pane
/// squeezed by a small window is as big as before when the window grows again.
#[gpui_kit::test]
fn regression_fb20261127a_a_squeezed_pane_grows_back_with_the_window(cx: &mut TestAppContext) {
    let (handle, _, _) = opened("grows-back", 1200., 1000., cx);
    let sizes = |cx: &mut TestAppContext| {
        (
            at("sidebar", handle, cx).size.width,
            at("request-pane", handle, cx).size.height,
        )
    };
    let before = sizes(cx);
    cx.simulate_window_resize(handle.into(), size(px(720.), px(480.)));
    settle(handle, cx);
    let squeezed = sizes(cx);
    assert!(squeezed.1 < before.1 - px(100.), "{before:?} {squeezed:?}");
    cx.simulate_window_resize(handle.into(), size(px(1200.), px(1000.)));
    settle(handle, cx);
    let after = sizes(cx);
    let near = |a: Pixels, b: Pixels| (a - b).abs() < px(1.);
    assert!(
        near(after.0, before.0) && near(after.1, before.1),
        "before {before:?}, squeezed {squeezed:?}, after {after:?}"
    );
}

/// fb20261127b: 「480 高的視窗裡 Settings 是整個捲動（分頁列會捲走）；Cookies 清單滿的時候
/// 也是整個對話框捲動」. In a short window only a dialog's body scrolls: its tabs and its
/// footer stay in view on the way to the end.
#[gpui_kit::test]
fn regression_fb20261127b_a_short_windows_dialog_scrolls_only_its_body(cx: &mut TestAppContext) {
    let (handle, view, _) = opened("dialog-body", 720., 480., cx);
    let m = crate::window::DIALOG_MARGIN;
    let window = Bounds::new(
        point(px(m), px(m)),
        size(px(720. - 2. * m), px(480. - 2. * m)),
    );
    let check = |what: &str, ids: &[ElementId], cx: &mut TestAppContext| {
        for id in ids {
            let b = at(id.clone(), handle, cx);
            assert!(inside(window, b), "{what}: {id:?} at {b:?}");
        }
    };
    update(&view, handle, cx, |v| {
        (v.wb.settings, v.wb.settings_tab) = (true, SettingsTab::Network)
    });
    let frame: [ElementId; 4] = [
        ("settings-tab", 0usize).into(),
        ("settings-tab", 4usize).into(),
        "settings-apply".into(),
        "settings-close".into(),
    ];
    check("settings", &frame, cx);
    let scroll = |id: &'static str, cx: &mut TestAppContext| {
        cx.update_window(handle.into(), |_, window, cx| {
            window.scroll(id, ScrollDelta::Pixels(point(px(0.), px(-5000.))), cx)
        })
        .unwrap();
        settle(handle, cx);
    };
    scroll("settings-body", cx);
    check("settings, scrolled", &frame, cx);
    check("settings, scrolled", &["gzip".into()], cx);
    let url = reqwest::Url::parse("http://a.test/").unwrap();
    update(&view, handle, cx, |v| {
        v.wb.settings = false;
        for i in 0..40 {
            v.wb.cookies.set(&url, &format!("c{i:02}"), "1").unwrap();
        }
        v.wb.cookie_manager = true;
    });
    let footer: [ElementId; 2] = ["cookies-close".into(), "cookies-clear".into()];
    check("cookies", &footer, cx);
    scroll("cookie-list", cx);
    check("cookies, scrolled", &footer, cx);
    check(
        "cookies, scrolled",
        &[("cookie-delete", 39usize).into()],
        cx,
    );
}

/// The code or the variables opened beside the request in a window 720 wide left the
/// request 60 px between them and the sidebar. The sidebar gives way while one is
/// open, and comes back.
#[gpui_kit::test]
fn the_sidebar_gives_way_to_a_panel_beside_the_request_in_a_narrow_window(cx: &mut TestAppContext) {
    for quick_look in [false, true] {
        let (handle, view, _) = opened(&format!("crowded-{quick_look}"), 720., 480., cx);
        assert!(exists("sidebar", handle, cx));
        let set = |on: bool, cx: &mut TestAppContext| {
            update(&view, handle, cx, |v| match quick_look {
                true => v.wb.quick_look = on,
                false => v.wb.code = on,
            })
        };
        set(true, cx);
        assert!(
            !exists("sidebar", handle, cx),
            "quick look {quick_look}: out of the way"
        );
        let send = at("send", handle, cx);
        assert!(
            send.top() < px(120.),
            "the URL bar is a row still: {send:?}"
        );
        set(false, cx);
        assert!(
            exists("sidebar", handle, cx),
            "quick look {quick_look}: and back"
        );
        cx.update_window(handle.into(), |_, window, _| window.remove_window())
            .unwrap();
    }
    // With the width for all three it stays.
    let (handle, view, _) = opened("roomy", 1600., 900., cx);
    update(&view, handle, cx, |v| v.wb.code = true);
    assert!(exists("sidebar", handle, cx));
}

/// The sidebar's buttons are never cut off, in the smallest window either.
#[gpui_kit::test]
fn the_sidebar_is_never_narrower_than_its_buttons(cx: &mut TestAppContext) {
    let (handle, _, _) = opened("sidebar-min", 720., 480., cx);
    let sidebar = at("sidebar", handle, cx);
    for id in ["new-request", "new-collection", "more"] {
        let b = at(id, handle, cx);
        assert!(inside(sidebar, b), "{id} {b:?} past {sidebar:?}");
    }
}

/// Until a send, the response pane lists the keys that matter most, as this platform
/// writes them.
#[gpui_kit::test]
fn the_empty_response_pane_lists_the_main_keys(cx: &mut TestAppContext) {
    let (handle, _, _) = opened("empty-keys", 1200., 800., cx);
    let keys: Vec<String> = (0..5usize)
        .filter_map(|i| label(("shortcut-key", i), handle, cx))
        .collect();
    let want = cx.update(|cx| {
        [
            ("cmd-enter", "ctrl-enter"),
            ("cmd-s", "ctrl-s"),
            ("cmd-n", "ctrl-n"),
            ("cmd-d", "ctrl-d"),
            ("cmd-f", "ctrl-f"),
        ]
        .map(|(mac, other)| crate::response::key_text(cx, mac, other))
    });
    assert_eq!(keys, want);
}
