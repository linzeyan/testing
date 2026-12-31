use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use apitool_core::i18n::tf;
use apitool_core::model::{Body, Example, Request};
use apitool_core::store::Workspace;
use apitool_core::workbench::dialogs::{Dialog, Doomed};
use apitool_core::workbench::response::Shown;
use gpui_kit::base::Root;
use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};
use gpui_kit::{AppContext as _, Entity, EntityId, TestAppContext, WindowHandle};

use super::{click, click_id, click_label, draft, open, rows, settle, show, type_into, workspace};
use crate::window::ApiWindow;

type Handle = WindowHandle<Root>;

/// A workspace of its own, empty.
fn empty(name: &str) -> Workspace {
    let dir = std::env::temp_dir().join(format!("apitool-gpui-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    Workspace::open(dir).unwrap()
}

/// The window turned over (its timers too) until `done` says so.
fn wait(
    view: &Entity<ApiWindow>,
    handle: Handle,
    cx: &mut TestAppContext,
    what: &str,
    done: impl Fn(&ApiWindow, &gpui_kit::App) -> bool,
) {
    for _ in 0..1500 {
        cx.executor().advance_clock(Duration::from_millis(250));
        settle(handle, cx);
        if view.read_with(cx, |v, cx| done(v, cx)) {
            settle(handle, cx);
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = view.read_with(cx, |v, _| v.wb.status.clone());
    panic!("waited for {what}; status {status:?}");
}

/// Opens the capture page from the window's capture button.
fn open_capture(handle: Handle, cx: &mut TestAppContext) {
    click("capture", handle, cx);
}

fn listening(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Option<SocketAddr> {
    view.read_with(cx, |v, _| {
        v.wb.capture.as_ref()?.server.as_ref().map(|s| s.addr)
    })
}

fn start(view: &Entity<ApiWindow>, handle: Handle, cx: &mut TestAppContext) -> SocketAddr {
    click("capture-start", handle, cx);
    listening(view, cx).expect("listening")
}

fn shown(id: impl Into<gpui_kit::ElementId>, handle: Handle, cx: &mut TestAppContext) -> bool {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| window.try_find(id).is_some())
        .unwrap()
}

fn label_shown(label: &str, handle: Handle, cx: &mut TestAppContext) -> bool {
    cx.update_window(handle.into(), |_, window, _| {
        !window.find_all_by_label(label).is_empty()
    })
    .unwrap()
}

/// What the element `id` reads out as.
fn label_of(id: impl Into<gpui_kit::ElementId>, handle: Handle, cx: &mut TestAppContext) -> String {
    let id = id.into();
    cx.update_window(handle.into(), |_, window, _| {
        let found = window.find(id);
        found.label().unwrap_or_default().to_owned()
    })
    .unwrap()
}

/// Every label in the window holding `part`.
fn labels_with(part: &str, handle: Handle, cx: &mut TestAppContext) -> Vec<String> {
    cx.update_window(handle.into(), |_, window, _| {
        (window.elements().iter())
            .filter_map(|e| e.label().filter(|l| l.contains(part)).map(str::to_owned))
            .collect()
    })
    .unwrap()
}

/// Replaces the text of a field as typed.
fn retype(input: EntityId, text: &str, handle: Handle, cx: &mut TestAppContext) {
    cx.update_window(handle.into(), |_, window, cx| {
        window.click(("input", input), cx);
        window.press("secondary-a", cx);
        window.input(text, cx);
    })
    .unwrap();
    settle(handle, cx);
}

/// What an app set to the proxy at `proxy` gets back for a GET of `url`.
fn through(proxy: SocketAddr, server: SocketAddr, path: &str) -> String {
    let mut app = std::net::TcpStream::connect(proxy).unwrap();
    let url = format!("http://{server}{path}");
    write!(
        app,
        "GET {url} HTTP/1.1\r\nHost: {server}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    app.read_to_string(&mut answer).unwrap();
    answer
}

fn flows_done(v: &ApiWindow, _: &gpui_kit::App) -> bool {
    let flows = &v.wb.capture.as_ref().unwrap().flows;
    flows.with(|l| l.iter().any(|f| f.elapsed.is_some()))
}

/// The port set is where the next start listens, kept for the workspace, so an app's
/// proxy setting holds; taken, the capture listens on another and says so.
#[gpui_kit::test]
fn the_capture_listens_on_the_port_set_or_says_it_could_not(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let ws = empty("capture-port");
    ws.save_capture_port(port).unwrap();
    let (handle, view) = open(ws, cx);
    open_capture(handle, cx);
    let at = start(&view, handle, cx);
    assert_eq!(at.port(), port);
    // Told apart in the window: the system's traffic comes here, not only the apps set to.
    let footer = format!("Capturing on {at}");
    assert!(label_shown(&footer, handle, cx), "{footer}");
    view.update(cx, |v, _| v.wb.capture.as_mut().unwrap().system = true);
    settle(handle, cx);
    assert!(label_shown(
        &format!("{footer}, as the system proxy"),
        handle,
        cx
    ));
    view.update(cx, |v, _| v.wb.capture.as_mut().unwrap().system = false);
    click("capture-stop", handle, cx);
    assert_eq!(listening(&view, cx), None);

    // Taken by another app: an app set to it would miss everything, so it's said.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let input = view.read_with(cx, |v, _| v.capture_ui.port.entity_id());
    retype(input, &port.to_string(), handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.ws.load_capture_port()), port);
    let at = start(&view, handle, cx);
    assert_ne!(at.port(), port);
    let said = format!("Port {port} is taken: capturing on {} instead", at.port());
    assert_eq!(view.read_with(cx, |v, _| v.wb.status.clone()), said);
    drop(taken);
}

/// What an app sends through the capture proxy shows as a row; picked, it shows whole,
/// and opens as a request that resends it, the answer kept as its example. The capture
/// saves as a HAR for other tools.
#[gpui_kit::test]
fn a_captured_exchange_opens_as_a_request_and_saves_as_har(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = apitool_core::http::tests::serve(|_| ("200 OK".into(), r#"{"id":7}"#.into()));
    let (handle, view) = open(empty("capture"), cx);
    open_capture(handle, cx);
    let proxy = start(&view, handle, cx);
    let url = format!("http://{server}/items/7");
    let answer = through(proxy, server, "/items/7");
    assert!(answer.ends_with(r#"{"id":7}"#), "{answer}");
    wait(&view, handle, cx, "the flow", flows_done);
    let filter = view.read_with(cx, |v, _| v.capture_ui.filter.input.entity_id());
    type_into(filter, "POST", handle, cx);
    assert!(
        !shown(("flow-row", 0usize), handle, cx),
        "a method narrows to its own"
    );
    retype(filter, "items/7", handle, cx);
    assert_eq!(label_of(("flow-row", 0usize), handle, cx), url);
    click_id(("flow-row", 0usize), handle, cx);
    let whole = label_of("flow-text", handle, cx);
    assert!(
        whole.contains("200") && whole.ends_with("{\"id\":7}\n"),
        "{whole}"
    );
    click_id(("flow-view", 2usize), handle, cx);
    let hex = label_of("flow-text", handle, cx);
    assert!(
        hex.contains("7b 22 69 64 22 3a 37 7d") && hex.contains("|{\"id\":7}|"),
        "the bodies as a hex dump: {hex}"
    );
    click("flow-open", handle, cx);
    click("name-submit", handle, cx);
    assert!(
        !view.read_with(cx, |v, _| v.wb.capture_shown),
        "the new request shows, not the capture"
    );
    let saved = draft(&view, cx);
    assert_eq!((saved.method.as_str(), saved.url.as_str()), ("GET", &*url));
    let example = saved.examples.first().expect("the answer as an example");
    assert_eq!(
        (example.status, example.body.as_str()),
        (200, r#"{"id":7}"#)
    );

    let to = std::env::temp_dir().join(format!("apitool-gpui-capture-{}.har", std::process::id()));
    view.update(cx, |v, _| v.wb.export_capture(&to));
    let har: serde_json::Value = serde_json::from_slice(&std::fs::read(&to).unwrap()).unwrap();
    let _ = std::fs::remove_file(&to);
    assert_eq!(har["log"]["entries"][0]["request"]["url"], *url);
}

fn ca(view: &Entity<ApiWindow>, cx: &mut TestAppContext) -> Option<String> {
    view.read_with(cx, |v, _| {
        let view = v.wb.capture.as_ref()?;
        let ca = view.controls.decrypt.lock().unwrap().clone();
        ca.map(|ca| ca.pem().to_owned())
    })
}

/// Decrypt HTTPS hands the proxy a CA made once and kept in the workspace, its key
/// sealed where the OS can: ticked again after the capture was closed, it's the same CA,
/// so apps that trust it go on doing so.
#[gpui_kit::test]
fn decrypting_keeps_one_ca_in_the_workspace(cx: &mut TestAppContext) {
    let (handle, view) = open(empty("capture-ca"), cx);
    open_capture(handle, cx);
    click("capture-decrypt", handle, cx);
    let first = ca(&view, cx).expect("decrypting");
    assert!(first.starts_with("-----BEGIN CERTIFICATE-----"));
    click("capture-decrypt", handle, cx);
    assert_eq!(ca(&view, cx), None, "unticked, tunnels pass untouched");
    click("capture-chip-close", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.capture.is_none()));
    open_capture(handle, cx);
    click("capture-decrypt", handle, cx);
    assert_eq!(ca(&view, cx), Some(first));
    let kept = view.read_with(cx, |v, _| v.wb.ws.load_capture_ca());
    let sealed = cfg!(any(windows, target_os = "macos"));
    assert_eq!(kept.contains("PRIVATE KEY"), !sealed, "{kept}");
}

/// A key that may have got out is retired with two clicks, not one: the new CA is kept
/// in the workspace and decrypts from then on, and the guide stops naming the file the
/// old one was exported to.
#[gpui_kit::test]
fn making_a_new_ca_replaces_the_kept_one_once_confirmed(cx: &mut TestAppContext) {
    let (handle, view) = open(empty("capture-renew"), cx);
    open_capture(handle, cx);
    click("capture-decrypt", handle, cx);
    let old = ca(&view, cx).unwrap();
    view.update(cx, |v, _| {
        v.wb.capture.as_mut().unwrap().ca_file = Some("old.crt".into())
    });
    click("capture-trust", handle, cx);
    click("capture-renew", handle, cx);
    assert_eq!(ca(&view, cx).unwrap(), old, "a click only asks");
    assert!(view.read_with(cx, |v, _| matches!(
        v.wb.dialog,
        Some(Dialog::Confirm(Doomed::Ca))
    )));
    click("ca-replace", handle, cx);
    let new = ca(&view, cx).unwrap();
    assert_ne!(new, old);
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.capture.as_ref().unwrap().ca_file.clone()),
        None
    );
    assert!(shown("capture-renewed", handle, cx));
    let kept = view.read_with(cx, |v, _| v.wb.capture_ca().unwrap().pem().to_owned());
    assert_eq!(kept, new, "kept in the workspace");
}

/// A CA left trusted after the capture is done lets whoever has its key read that
/// machine's HTTPS: every tab of the window's guide that puts it somewhere says how to
/// take it out again.
#[gpui_kit::test]
fn every_trust_tab_says_how_to_take_it_back(cx: &mut TestAppContext) {
    let (handle, _) = open(empty("capture-trust-back"), cx);
    open_capture(handle, cx);
    click("capture-decrypt", handle, cx);
    click("capture-trust", handle, cx);
    for tab in 0..6usize {
        click_id(("trust-tab", tab), handle, cx);
        let back = labels_with("To take", handle, cx);
        assert!(back.iter().any(|l| l.starts_with("To take")), "tab {tab}");
    }
}

/// The guide shows only while decrypting, opens on this system's tab, names the file the
/// CA was exported to, and copies a command with a click.
#[gpui_kit::test]
fn the_trust_guide_shows_while_decrypting_with_the_exported_file(cx: &mut TestAppContext) {
    let (handle, view) = open(empty("capture-trust"), cx);
    open_capture(handle, cx);
    assert!(!shown("capture-trust", handle, cx));
    click("capture-decrypt", handle, cx);
    let file = (std::env::temp_dir().join("exported-ca.crt"))
        .display()
        .to_string();
    view.update(cx, |v, _| {
        v.wb.capture.as_mut().unwrap().ca_file = Some(file.clone())
    });
    click("capture-trust", handle, cx);
    let ours = match () {
        _ if cfg!(windows) => "certutil -user -addstore Root",
        _ if cfg!(target_os = "macos") => "security add-trusted-cert",
        // Not the way back, which runs update-ca-certificates too.
        _ => "sudo cp ",
    };
    assert!(
        !labels_with(ours, handle, cx).is_empty(),
        "this system's tab"
    );
    let quoted = format!("\"{file}\"");
    assert!(
        !labels_with(&quoted, handle, cx).is_empty(),
        "names the file"
    );
    click_id(("trust-tab", 3usize), handle, cx);
    // The setting's own block; the way back names it too.
    assert_eq!(
        label_of(("trust-code", 0usize), handle, cx),
        "security.enterprise_roots.enabled"
    );
    assert!(labels_with(ours, handle, cx).is_empty());
    click_id(("trust-copy", 0usize), handle, cx);
    let copied = cx.read_from_clipboard().and_then(|c| c.text());
    assert_eq!(copied.as_deref(), Some("security.enterprise_roots.enabled"));
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.status.clone()),
        "Copied the command"
    );
    click("capture-decrypt", handle, cx);
    assert!(!shown("capture-trust", handle, cx), "gone with decrypting");
}

/// The system proxy pointed at the capture goes back as it was at the next start after
/// a kill, on Stop and on closing the capture: never left at a proxy that's gone. With
/// no network service saved nothing is run, so the machine's settings stay untouched;
/// the checkbox is never clicked, which would point them here for real.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn the_system_proxy_goes_back_at_start_on_stop_and_on_close(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let ws = empty("sysproxy");
    ws.save_system_proxy("[]").unwrap();
    let (handle, view) = open(ws.clone(), cx);
    assert_eq!(
        ws.load_system_proxy(),
        "",
        "left by a kill: put back at start"
    );
    open_capture(handle, cx);
    let pointed = |cx: &mut TestAppContext| {
        start(&view, handle, cx);
        ws.save_system_proxy("[]").unwrap();
        view.update(cx, |v, _| v.wb.capture.as_mut().unwrap().system = true);
        settle(handle, cx);
    };
    pointed(cx);
    click("capture-stop", handle, cx);
    assert_eq!(ws.load_system_proxy(), "", "put back on Stop");
    assert!(!view.read_with(cx, |v, _| v.wb.capture.as_ref().unwrap().system));
    pointed(cx);
    click("capture-chip-close", handle, cx);
    assert_eq!(
        ws.load_system_proxy(),
        "",
        "put back on closing the capture"
    );
}

/// A long message scrolls inside the compose box instead of pushing the log out of
/// sight, and JSON there is laid out or put on one line with a click.
#[gpui_kit::test]
fn a_long_message_scrolls_in_its_box_and_json_is_minified(cx: &mut TestAppContext) {
    let (ws, path) = workspace("compose-long", "ws://127.0.0.1:9/");
    let mut req = ws.load_request(&path).unwrap();
    req.method = "WS".into();
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let items: Vec<_> = (0..200).map(|i| format!("{{\"n\": {i}}}")).collect();
    let pretty = apitool_core::http::pretty_json(&format!("[{}]", items.join(","))).unwrap();
    let compose = view.read_with(cx, |v, _| v.streams.compose.entity_id());
    type_into(compose, &pretty, handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.compose.text.clone()), pretty);
    // A few lines, not all the room there is: below it, once connected, is the log.
    let tall = cx
        .update_window(handle.into(), |_, window, _| {
            f32::from(window.find(("input", compose)).bounds().size.height)
        })
        .unwrap();
    assert!(tall < 100.0, "the box grew to {tall}px");
    click("compose-minify", handle, cx);
    let one = format!("[{}]", items.join(",")).replace(": ", ":");
    assert_eq!(view.read_with(cx, |v, _| v.wb.compose.text.clone()), one);
    click("compose-beautify", handle, cx);
    assert_eq!(view.read_with(cx, |v, _| v.wb.compose.text.clone()), pretty);
}

/// Other devices let in, the capture listens on every interface: it answers at this
/// machine's network address too, while apps here still set 127.0.0.1. The choice is
/// kept in the workspace. (A firewall that holds a new binary's connections makes this
/// one CI's: it's skipped on a Mac running LuLu.)
#[gpui_kit::test]
fn other_devices_reach_the_capture_once_let_in(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (handle, view) = open(empty("capture-open"), cx);
    open_capture(handle, cx);
    click("capture-open", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.ws.load_capture_open()));
    let here = start(&view, handle, cx);
    assert!(here.ip().is_loopback(), "{here}");
    assert!(label_shown(
        &format!("Listening on 0.0.0.0:{}", here.port()),
        handle,
        cx
    ));
    let lan = apitool_core::capture::lan_ip().expect("a network address");
    assert!(!lan.is_loopback() && !lan.is_unspecified(), "{lan}");
    let mut device = std::net::TcpStream::connect((lan, here.port())).unwrap();
    write!(
        device,
        "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    device.read_to_string(&mut answer).unwrap();
    assert!(answer.contains("apitool's capture proxy"), "{answer}");
    click("capture-stop", handle, cx);
    click("capture-chip-close", handle, cx);
    open_capture(handle, cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.capture.as_ref().unwrap().open),
        "kept"
    );
}

/// The Connections view lists what the OS has open, by process, this one's listener
/// among them; the filter narrows it to an address.
#[cfg(any(target_os = "macos", windows))]
#[gpui_kit::test]
fn the_connections_view_lists_this_process_sockets(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (handle, view) = open(empty("conns"), cx);
    open_capture(handle, cx);
    click("capture-conns", handle, cx);
    let filter = view.read_with(cx, |v, _| v.capture_ui.filter.input.entity_id());
    type_into(filter, &addr, handle, cx);
    wait(&view, handle, cx, "the listing", |v, _| {
        v.wb.capture.as_ref().unwrap().conns.list.is_some()
    });
    let rows = labels_with(&addr, handle, cx);
    let pid = std::process::id().to_string();
    let row = rows.first().cloned().unwrap_or_default();
    assert!(row.starts_with("apitool") && row.contains(&pid), "{rows:?}");
    assert!(row.contains("LISTEN"), "{row}");
    assert_eq!(labels_with("  TCP  ", handle, cx).len(), 1, "filtered");
    drop(listener);
}

/// An exchange held at a breakpoint shows atop the capture pane as text to edit:
/// Continue sends what the text says, Abort answers the app with a 502.
#[gpui_kit::test]
fn a_held_exchange_goes_on_as_edited_or_is_aborted_from_the_pane(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = apitool_core::http::tests::serve(|req| ("200 OK".into(), req.to_owned()));
    let ws = empty("capture-breakpoint");
    let rule =
        r#"[{"on":true,"url":"/held","act":{"Breakpoint":{"request":true,"response":false}}}]"#;
    ws.save_capture_rules(rule).unwrap();
    let (handle, view) = open(ws, cx);
    open_capture(handle, cx);
    let proxy = start(&view, handle, cx);
    let send = || std::thread::spawn(move || through(proxy, server, "/held"));
    let held = |v: &ApiWindow, cx: &gpui_kit::App| {
        let view = v.wb.capture.as_ref().unwrap();
        let shown = v.capture_ui.held.read(cx).value().to_string();
        let paused = view.controls.paused.lock().unwrap();
        paused.first().is_some_and(|p| p.text == shown)
    };

    let app = send();
    wait(&view, handle, cx, "a held exchange", held);
    assert!(shown("held-continue", handle, cx));
    let (input, text) = view.read_with(cx, |v, cx| {
        let held = &v.capture_ui.held;
        (held.entity_id(), held.read(cx).value().to_string())
    });
    assert!(text.starts_with("GET "), "{text}");
    retype(input, &text.replacen("/held", "/edited", 1), handle, cx);
    click("held-continue", handle, cx);
    assert!(!shown("held-continue", handle, cx), "let go");
    let answer = app.join().unwrap().to_lowercase();
    assert!(answer.contains("\r\n\r\nget /edited http/1.1"), "{answer}");
    // A GET goes on without a body, as the app sent it.
    assert!(!answer.contains("content-length: 0"), "{answer}");

    let app = send();
    wait(&view, handle, cx, "a held exchange", held);
    click("held-abort", handle, cx);
    assert!(!shown("held-continue", handle, cx), "dropped");
    let answer = app.join().unwrap();
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");

    // Stopped, what was held goes with the server.
    let app = send();
    wait(&view, handle, cx, "a held exchange", held);
    click("capture-stop", handle, cx);
    assert!(!shown("held-continue", handle, cx), "gone with the server");
    let _ = app.join();
}

/// A rule added in the pane applies to the next exchange and is kept in the workspace:
/// closed and opened again, the pane has it.
#[gpui_kit::test]
fn a_rule_from_the_pane_applies_and_is_kept(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let server = apitool_core::http::tests::serve(|_| ("200 OK".into(), "real".into()));
    let file = std::env::temp_dir().join(format!("apitool-gpui-rule-{}.txt", std::process::id()));
    std::fs::write(&file, "mapped").unwrap();
    let (handle, view) = open(empty("capture-rule"), cx);
    open_capture(handle, cx);
    assert_eq!(label_of("capture-rules", handle, cx), "Rules (0 on)");
    click("capture-rules", handle, cx);
    click("rule-add", handle, cx);
    let [url, path, _] = view.read_with(cx, |v, _| v.capture_ui.rule_inputs(0));
    type_into(url, "/items", handle, cx);
    type_into(path, &file.display().to_string(), handle, cx);
    let proxy = start(&view, handle, cx);
    let answer = through(proxy, server, "/items/1");
    let _ = std::fs::remove_file(&file);
    assert!(answer.ends_with("\r\n\r\nmapped"), "{answer}");
    // Picked, the flow says which rule answered it.
    wait(&view, handle, cx, "the flow", flows_done);
    click_id(("flow-row", 0usize), handle, cx);
    let note = tf("Map Local: answered from {}", &[&file.display()]);
    let whole = label_of("flow-text", handle, cx);
    assert!(whole.contains(&format!("# {note}")), "{whole}");

    click("capture-chip-close", handle, cx);
    open_capture(handle, cx);
    assert_eq!(label_of("capture-rules", handle, cx), "Rules (1 on)");
    let kept: Vec<apitool_core::capture::Rule> =
        serde_json::from_str(&view.read_with(cx, |v, _| v.wb.ws.load_capture_rules())).unwrap();
    assert_eq!(kept[0].url, "/items");
}

/// A Map Local's file on a share, chosen with its folder button, is one the capture may
/// read, now and after a restart.
#[gpui_kit::test]
fn regression_fb20261231h_a_map_local_on_a_share_is_picked(cx: &mut TestAppContext) {
    let (handle, view) = open(empty("capture-share"), cx);
    open_capture(handle, cx);
    click("capture-rules", handle, cx);
    click("rule-add", handle, cx);
    click_id(("rule-browse", 0usize), handle, cx);
    let file = r"\\gpui-map.test\share\a.json";
    cx.simulate_path_prompt_response(|_| Some(vec![file.into()]));
    settle(handle, cx);
    let (rules, kept) = view.read_with(cx, |v, _| {
        (v.wb.ws.load_capture_rules(), v.wb.ws.load_uploads())
    });
    assert!(rules.contains("gpui-map.test"), "{rules}");
    assert!(kept.contains("gpui-map.test"), "{kept}");
}

/// A failure says why in the bar, as Postman's does: the chain's last cause is the
/// one to act on. And the load test has its own way back to the response.
#[gpui_kit::test]
fn a_failure_says_why_and_the_load_test_closes_from_its_bar(cx: &mut TestAppContext) {
    let (ws, path) = workspace("fail-why", "http://127.0.0.1:1/");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let chain = "error sending request for url (http://127.0.0.1:1/)\n  caused by: \
                 client error (Connect)\n  caused by: Connection refused (os error 61)";
    view.update(cx, |v, _| {
        v.wb.response = Some(Shown {
            result: Err(chain.into()),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        })
    });
    settle(handle, cx);
    let bar = "Request failed: Connection refused (os error 61)";
    assert!(label_shown(bar, handle, cx));

    click("load-toggle", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.load.is_some()));
    assert!(shown("load-close", handle, cx));
    click("load-close", handle, cx);
    assert!(
        view.read_with(cx, |v, _| v.wb.load.is_none()),
        "back to the response"
    );
    assert!(label_shown(bar, handle, cx));
}

/// The load test sends the open request from as many virtual users as set, for as long
/// as set, and counts what came back by status.
#[gpui_kit::test]
fn a_load_test_sends_the_request_and_counts_the_answers(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = hits.clone();
    let addr = apitool_core::http::tests::serve(move |_| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ("200 OK".into(), "ok".into())
    });
    let (ws, path) = workspace("load", &format!("http://{addr}/"));
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    click("load-toggle", handle, cx);
    let (vus, secs) = view.read_with(cx, |v, _| {
        (v.load_ui.vus.entity_id(), v.load_ui.secs.entity_id())
    });
    retype(vus, "2", handle, cx);
    retype(secs, "1", handle, cx);
    assert_eq!(
        view.read_with(cx, |v, _| {
            let l = v.wb.load.as_ref().unwrap();
            (l.vus, l.secs)
        }),
        (2, 1)
    );
    let started = Instant::now();
    click("load-start", handle, cx);
    wait(&view, handle, cx, "the load test's end", |v, _| {
        let stats = v.wb.load.as_ref().and_then(|l| l.stats.clone());
        stats.is_some_and(|s| s.lock().unwrap().finished.is_some())
    });
    assert!(started.elapsed() >= Duration::from_millis(900));
    let sent = hits.load(std::sync::atomic::Ordering::SeqCst);
    assert!(sent > 0);
    assert_eq!(
        label_of(("load-stat", 0usize), handle, cx),
        sent.to_string()
    );
    let status = view.read_with(cx, |v, _| {
        let stats = v.wb.load.as_ref().unwrap().stats.clone().unwrap();
        let s = stats.lock().unwrap();
        s.statuses.clone()
    });
    assert_eq!(status.values().sum::<u64>() as usize, sent);
}

/// A folder's menu starts a mock server answering with its requests' saved examples;
/// the window shows where, and stops it.
#[gpui_kit::test]
fn the_mock_server_answers_with_the_folders_examples(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let ws = empty("mock");
    let api = ws.create_folder(&ws.collections(), "api").unwrap();
    let path = ws.create_request(&api, "user").unwrap();
    let req = Request {
        url: "{{base}}/users/1".into(),
        examples: vec![Example {
            name: "ok".into(),
            status: 200,
            body: r#"{"name":"Ada"}"#.into(),
            ..Default::default()
        }],
        body: Body::None,
        ..Default::default()
    };
    ws.save_request(&path, &req).unwrap();
    let (handle, view) = open(ws, cx);
    let row = rows(&view, cx).iter().position(|r| r == "api").unwrap();
    cx.update_window(handle.into(), |_, window, cx| {
        window.right_click(("row", row), cx)
    })
    .unwrap();
    settle(handle, cx);
    click_label("Start mock server", handle, cx);
    let url = view
        .read_with(cx, |v, _| v.wb.mock.as_ref().map(|m| m.url.clone()))
        .expect("serving");
    assert!(label_shown(&format!("Mock {url}"), handle, cx));
    let host = url.trim_start_matches("http://");
    let mut conn = std::net::TcpStream::connect(host).unwrap();
    write!(
        conn,
        "GET /users/1 HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    conn.read_to_string(&mut answer).unwrap();
    assert!(answer.ends_with(r#"{"name":"Ada"}"#), "{answer}");
    click("mock-stop", handle, cx);
    assert!(view.read_with(cx, |v, _| v.wb.mock.is_none()));
    assert!(std::net::TcpStream::connect(host).is_err(), "stopped");
}

/// An MCP client operates the window through `apitool-cli mcp --window` (`relay`): it
/// sees and edits what's open, picks the environment and presses Send, and what the
/// workspace tools change shows at once. Only this machine's programs holding the
/// token get in, and never a web page.
#[gpui_kit::test]
fn an_mcp_client_operates_the_window(cx: &mut TestAppContext) {
    use serde_json::{Value, json};
    cx.executor().allow_parking();
    let ws = empty("mcp-window");
    let (handle, view) = open(ws.clone(), cx);
    view.update(cx, |v, cx| {
        v.wb.mcp_window = true;
        cx.notify();
    });
    settle(handle, cx);
    let state = ws.load_state();
    assert!(
        state.mcp_addr.starts_with("127.0.0.1:") && state.mcp_token.len() == 48,
        "{:?}",
        state.mcp_addr
    );

    let host = apitool_core::http::tests::echo_server().replace("/users", "");
    let call = |id: u64, name: &str, args: Value| {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": args } })
    };
    let messages = [
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                            "clientInfo": { "name": "t", "version": "1" } } }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
        call(
            2,
            "save_request",
            json!({ "path": "users/list",
            "request": { "method": "GET", "url": "{{host}}/users" } }),
        ),
        call(
            3,
            "set_variables",
            json!({ "environment": "dev", "variables": { "host": host } }),
        ),
        call(4, "select_environment", json!({ "environment": "dev" })),
        call(
            5,
            "open_request",
            json!({ "path": "users/list", "request": {
            "method": "GET", "url": "{{host}}/users",
            "headers": [{ "key": "X-Edit", "value": "unsaved" }] } }),
        ),
        call(6, "send_in_window", json!({})),
        call(7, "get_window", json!({})),
        call(8, "select_environment", json!({ "environment": "nope" })),
    ];
    let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
    let relay_ws = ws.clone();
    let client = std::thread::spawn(move || {
        let mut out = Vec::new();
        apitool_core::mcp::relay(&relay_ws, input.as_bytes(), &mut out).unwrap();
        String::from_utf8(out).unwrap()
    });
    // The window answers as it turns over.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !client.is_finished() {
        assert!(Instant::now() < deadline, "the client still waits");
        cx.executor().advance_clock(Duration::from_millis(250));
        settle(handle, cx);
        std::thread::sleep(Duration::from_millis(5));
    }
    settle(handle, cx);
    let replies: Vec<Value> = (client.join().unwrap().lines())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let text = |i: usize| -> Value {
        let r = &replies[i]["result"];
        assert_ne!(r["isError"], true, "{r}");
        serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(replies.len(), 9, "the notification gets no answer");
    let instructions = replies[0]["result"]["instructions"].as_str().unwrap();
    assert!(
        instructions.contains("inside the open apitool window"),
        "{instructions}"
    );
    let tools = replies[1]["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "send_in_window"));

    // What was saved shows in the tree without the window losing focus first.
    let tree = rows(&view, cx);
    assert!(tree.contains(&"users".to_owned()), "{tree:?}");
    assert_eq!(text(4)["environment"], "dev");
    assert_eq!(text(5)["unsaved"], true);
    // The inline request left its name out: still "list", not renamed to nothing.
    assert_eq!(draft(&view, cx).name, "list");
    let url = view.read_with(cx, |v, cx| v.url.read(cx).value().to_string());
    assert_eq!(url, "{{host}}/users", "the URL bar shows what was opened");

    // Send went out as the window has it: unsaved header, environment's host.
    let sent = text(6);
    assert_eq!(sent["response"]["status"], 200, "{sent}");
    let wire = sent["response"]["body"].as_str().unwrap().to_lowercase();
    assert!(
        wire.starts_with("get /users ") && wire.contains("x-edit: unsaved"),
        "{wire}"
    );
    let window = text(7);
    assert_eq!(
        (window["open"].as_str(), window["sending"].as_bool()),
        (Some("users/list"), Some(false))
    );
    assert_eq!(replies[8]["result"]["isError"], true);
    assert_eq!(
        view.read_with(cx, |v, _| v.wb.active_env.clone())
            .as_deref(),
        Some("dev")
    );

    // Without the token, or from a web page, the door stays shut.
    let raw = |headers: &str| {
        let mut conn = std::net::TcpStream::connect(&state.mcp_addr).unwrap();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        write!(
            conn,
            "POST /mcp HTTP/1.1\r\n{headers}content-length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut answer = String::new();
        conn.read_to_string(&mut answer).unwrap();
        answer.lines().next().unwrap_or_default().to_owned()
    };
    let token = format!("authorization: Bearer {}\r\n", state.mcp_token);
    assert!(raw(&token).contains(" 200 "));
    assert!(raw("authorization: Bearer guess\r\n").contains(" 401 "));
    assert!(raw(&format!("{token}origin: https://evil.test\r\n")).contains(" 403 "));

    // Switched off, the port is closed and the relay says why.
    view.update(cx, |v, cx| {
        v.wb.mcp_window = false;
        cx.notify();
    });
    settle(handle, cx);
    assert_eq!(ws.load_state().mcp_addr, "");
    let mut out = Vec::new();
    let ask = format!("{}\n", messages[0]);
    apitool_core::mcp::relay(&ws, ask.as_bytes(), &mut out).unwrap();
    let answer = String::from_utf8(out).unwrap();
    assert!(
        answer.contains("-32000") && answer.contains("isn't open"),
        "{answer}"
    );
}
