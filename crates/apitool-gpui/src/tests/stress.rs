//! What a render costs in each view at the largest realistic load, and what a wake-up's
//! `sync` does before it. Ignored; docs/scripts/stress-ui.sh -e gpui runs them and collects
//! the `PERF {json}` lines. Text isn't shaped in tests, so real frames cost more.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use apitool_core::model::{Body, Example, Folder, KeyValue, Request};
use apitool_core::runner::RunItem;
use apitool_core::script::TestResult;
use apitool_core::store::{HistoryEntry, Node, State};
use apitool_core::stream::Event;
use apitool_core::workbench::dialogs::Dialog;
use apitool_core::workbench::log::{Log, LogFilter};
use apitool_core::workbench::response::{Shown, into_view};
use apitool_core::workbench::runner::RunState;
use apitool_core::workbench::tabs::{ReqTab, RespTab};
use apitool_core::workbench::tasks::StreamSession;
use apitool_core::{graphql, http};
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, Entity, TestAppContext, WindowHandle};
use serde_json::json;

use super::{open, settle, show, workspace};
use crate::window::ApiWindow;

const FRAMES: usize = 20;

struct Bench<'a> {
    handle: WindowHandle<Root>,
    view: Entity<ApiWindow>,
    cx: &'a mut TestAppContext,
}

impl Bench<'_> {
    fn set(&mut self, f: impl FnOnce(&mut ApiWindow)) {
        self.cx
            .update_window(self.handle.into(), |_, window, cx| {
                self.view.update(cx, |v, cx| {
                    f(v);
                    v.sync(window, cx);
                    cx.notify();
                })
            })
            .unwrap();
        settle(self.handle, self.cx);
    }

    fn time(&mut self, what: &str) {
        settle(self.handle, self.cx);
        let (mut render, mut sync) = (Vec::new(), Vec::new());
        for _ in 0..FRAMES {
            self.cx
                .update_window(self.handle.into(), |_, window, cx| {
                    let t = Instant::now();
                    self.view.update(cx, |v, cx| v.sync(window, cx));
                    sync.push(ms(t));
                    let t = Instant::now();
                    window.render_frame(cx);
                    render.push(ms(t));
                })
                .unwrap();
            self.cx.run_until_parked();
        }
        report(what, render);
        report(&format!("  sync: {what}"), sync);
    }
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn report(what: &str, mut ms: Vec<f64>) {
    ms.sort_by(f64::total_cmp);
    let pid = std::process::id().to_string();
    let ps = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output();
    let rss = String::from_utf8_lossy(&ps.unwrap().stdout)
        .trim()
        .parse::<u64>()
        .unwrap()
        >> 10;
    let line = json!({ "name": what, "n": ms.len(), "median_ms": ms[ms.len() / 2], "max_ms": ms[ms.len() - 1], "rss_mb": rss });
    println!("PERF {line}");
}

fn request(i: usize) -> Request {
    Request {
        name: format!("Get order {i}"),
        method: ["GET", "POST", "PUT", "DELETE"][i % 4].into(),
        url: format!("{{{{host}}}}/v1/orders/{i}?page=1"),
        params: vec![KeyValue::new("page", "1")],
        headers: (0..5)
            .map(|h| KeyValue::new(format!("X-{h}"), "{{var_1}}"))
            .collect(),
        body: Body::Json {
            text: format!("{{\"id\": {i}, \"note\": \"{}\"}}", "x".repeat(400)),
        },
        examples: vec![Example {
            name: "OK".into(),
            status: 200,
            content_type: "application/json".into(),
            body: format!("{{\"rows\": \"{}\"}}", "y".repeat(400)),
        }],
        ..Default::default()
    }
}

fn walk(nodes: &[Node], out: &mut Vec<PathBuf>, folders: &mut Vec<PathBuf>) {
    for n in nodes {
        match n {
            Node::Folder { path, children, .. } => {
                folders.push(path.clone());
                walk(children, out, folders);
            }
            Node::Request { path, .. } => out.push(path.clone()),
        }
    }
}

/// 5,000 requests in 20 areas of 10 folders, an environment of 1,000 variables, and the
/// first request open.
fn big<'a>(
    name: &str,
    cx: &'a mut TestAppContext,
) -> (Bench<'a>, PathBuf, Vec<PathBuf>, Vec<PathBuf>) {
    cx.executor().allow_parking();
    let (ws, _) = workspace(name, "http://127.0.0.1:1/");
    let folder = |f: usize| format!("area{}/folder{f}", f % 20);
    let mut shared = Folder::default();
    shared.scope.headers = vec![KeyValue::new("X-Shared", "{{var_2}}")];
    let mut folders = vec![(String::new(), shared)];
    folders.extend((0..20).map(|a| (format!("area{a}"), Folder::default())));
    folders.extend((0..200).map(|f| (folder(f), Folder::default())));
    let requests: Vec<_> = (0..5000)
        .map(|i| (format!("{}/order {i}", folder(i % 200)), request(i)))
        .collect();
    let dir = ws.add_tree("Shop", &folders, &requests).unwrap();
    let vars: Vec<_> = (0..1000)
        .map(|i| KeyValue::new(format!("var_{i}"), format!("value {i}")))
        .collect();
    ws.save_env(Some("dev"), &vars, &[]).unwrap();
    ws.save_state(&State {
        active_env: Some("dev".into()),
        ..Default::default()
    });
    let (mut all, mut folders) = (Vec::new(), Vec::new());
    walk(&ws.tree(), &mut all, &mut folders);
    all.retain(|p| p.starts_with(&dir));
    assert_eq!(all.len(), 5000);
    let t = Instant::now();
    let (handle, view) = open(ws, cx);
    report("start: 5,000 requests", vec![ms(t)]);
    let t = Instant::now();
    show(&view, all[0].clone(), handle, cx);
    report("a request opened", vec![ms(t)]);
    let mut b = Bench { handle, view, cx };
    expand(&mut b, &[]);
    (b, dir, all, folders)
}

fn expand(b: &mut Bench<'_>, folders: &[PathBuf]) {
    let view = b.view.clone();
    b.cx.update(|cx| {
        view.update(cx, |v, cx| {
            v.expanded = folders
                .iter()
                .map(|p| p.display().to_string().into())
                .collect();
            v.reload_tree(cx);
        })
    });
}

fn rows(n: usize) -> String {
    let rows: Vec<String> = (0..n)
        .map(|i| format!(r#"  {{"id": {i}, "name": "item {i}", "ok": true}}"#))
        .collect();
    format!("[\n{}\n]", rows.join(",\n"))
}

fn answer(body: String) -> http::Response {
    http::Response {
        status: 200,
        reason: "OK".into(),
        version: "HTTP/1.1".into(),
        elapsed: Duration::ZERO,
        headers: vec![("content-type".into(), "application/json".into())],
        body,
        truncated: false,
        sent: Default::default(),
        bytes: None,
    }
}

fn shown<I>(body: String) -> Option<Shown<I>> {
    Some(Shown {
        result: Ok(into_view(answer(body))),
        tests: Vec::new(),
        logs: Vec::new(),
        past: None,
    })
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_sidebar_and_tabs(cx: &mut TestAppContext) {
    let (mut b, _, all, folders) = big("stress-tree", cx);
    b.time("request open, tree closed");
    b.set(|v| {
        for p in &all[1..50] {
            v.wb.activate(p.clone(), true);
        }
    });
    expand(&mut b, &[]);
    b.time("50 tabs");
    b.set(|v| {
        v.wb.show_history = true;
        v.wb.history = (0..200)
            .map(|i| HistoryEntry::new(format!("a/{i}"), 200, 5, request(i)))
            .collect();
    });
    b.time("history, 200 rows");
    b.set(|v| v.wb.show_history = false);
    expand(&mut b, &folders);
    b.time("tree all open");
    b.set(|v| {
        v.wb.tree_filter = "order".into();
        v.shown_tree = u64::MAX;
    });
    b.time("tree filtered, 5,000 match");
    b.set(|v| {
        v.wb.tree_filter.clear();
        v.shown_tree = u64::MAX;
        v.wb.dialog = Some(Dialog::Switch {
            query: "order 49".into(),
            selected: 0,
        });
    });
    b.time("Ctrl+K, a query typed");
    b.set(|v| v.wb.dialog = None);
    b.set(|v| v.wb.tree_picked = all[..500].to_vec());
    b.time("tree all open, 500 picked");
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_request_editor(cx: &mut TestAppContext) {
    let (mut b, _, all, _) = big("stress-editor", cx);
    let body = |b: &mut Bench<'_>, text: String| {
        b.set(|v| v.wb.open.as_mut().unwrap().draft.body = Body::Json { text })
    };
    body(&mut b, rows(2_400));
    for (tab, what) in [
        (ReqTab::Params, "112 KB body, Params"),
        (ReqTab::Headers, "112 KB body, Headers"),
        (ReqTab::Body, "112 KB body, Body"),
        (ReqTab::Auth, "112 KB body, Auth"),
        (ReqTab::Settings, "112 KB body, Settings"),
    ] {
        b.set(|v| v.wb.req_tab = tab);
        b.time(what);
    }
    b.set(|v| v.wb.code = true);
    b.time("112 KB body, code panel");
    b.set(|v| v.wb.code = false);
    body(&mut b, rows(100_000));
    b.set(|v| v.wb.req_tab = ReqTab::Params);
    b.time("5 MB body, Params");
    b.set(|v| v.wb.req_tab = ReqTab::Headers);
    b.time("5 MB body, Headers");
    b.set(|v| v.wb.code = true);
    b.time("5 MB body, code panel");
    b.set(|v| v.wb.code = false);
    // Drafts kept once and still unsaved, as after a pause in typing.
    b.set(|v| {
        for p in &all[1..10] {
            v.wb.activate(p.clone(), true);
            v.wb.open.as_mut().unwrap().draft.body = Body::Json { text: rows(20_000) };
        }
        v.wb.req_tab = ReqTab::Params;
        v.wb.drafts_due = Some(Instant::now());
    });
    b.time("10 unsaved tabs of 1 MB");
    b.set(|v| {
        let d = &mut v.wb.open.as_mut().unwrap().draft;
        d.body = Body::None;
        d.params = (0..500)
            .map(|i| KeyValue::new(format!("p{i}"), "{{var_1}}"))
            .collect();
    });
    b.time("500 params");
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_variables(cx: &mut TestAppContext) {
    let (mut b, dir, ..) = big("stress-vars", cx);
    b.set(|v| v.wb.quick_look = true);
    b.time("1,000 variables, quick look");
    b.set(|v| v.wb.quick_look = false);
    b.set(|v| _ = v.wb.open_env_editor(Some("dev".into()), &[]));
    b.time("1,000 variables, environment editor");
    b.set(|v| v.wb.env_editor = None);
    b.set(|v| v.wb.open_folder_editor(dir));
    b.set(|v| {
        v.wb.folders[0].folder.vars = (0..1000)
            .map(|i| KeyValue::new(format!("f{i}"), "v"))
            .collect();
    });
    b.time("1,000 variables, folder page");
    b.set(|v| {
        v.wb.folder_shown = false;
        for i in 0..5000 {
            let url = reqwest::Url::parse(&format!("https://h{}.example.com/", i % 500)).unwrap();
            v.wb.cookies.set(&url, &format!("c{i}"), "v").unwrap();
        }
        v.wb.cookie_manager = true;
    });
    b.time("5,000 cookies");
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_response(cx: &mut TestAppContext) {
    let (mut b, _, all, _) = big("stress-response", cx);
    let resp = answer(rows(20_000));
    b.set(|v| {
        for _ in 0..10 {
            v.wb.ws.add_response(&all[0], &resp).unwrap();
        }
    });
    b.time("10 past responses of 1 MB");
    b.set(|v| v.wb.response = shown(rows(20_000)));
    b.time("10 past responses, one shown");
    b.set(|v| v.wb.ws.clear_responses(&all[0]).unwrap());
    b.time("1 MB response, none kept");
    b.set(|v| v.wb.response = shown(rows(300_000)));
    b.time("15 MB response, held");
    b.set(|v| {
        let shown = v.wb.response.as_mut().unwrap();
        shown.logs = (0..1000)
            .map(|i| format!("{i} {}", "log ".repeat(1000)))
            .collect();
        shown.tests = (0..1000)
            .map(|i| TestResult {
                name: format!("test {i}"),
                passed: true,
                error: None,
            })
            .collect();
        v.wb.resp_tab = RespTab::Console;
    });
    b.time("console, 1,000 lines of 4 KB");
    b.set(|v| v.wb.resp_tab = RespTab::Tests);
    b.time("1,000 tests");
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_runner_pane(cx: &mut TestAppContext) {
    let (mut b, dir, ..) = big("stress-runner", cx);
    let t = Instant::now();
    b.set(|v| v.wb.open_runner(dir));
    report("runner opened, 5,000 requests", vec![ms(t)]);
    b.time("runner, 5,000 requests in order");
    b.set(|v| {
        let mut run = RunState {
            id: 1,
            started: Instant::now(),
            finished: Some(Duration::from_secs(1)),
            total: 5000,
            items: Default::default(),
            done: 0,
            failed: 0,
            tests: (0, 0),
            setup: Default::default(),
            open: None,
            abort: v.wb.rt.spawn(async {}).abort_handle(),
        };
        for i in 0..1500 {
            run.push(RunItem {
                iteration: 0,
                name: format!("Shop/area/order {i}"),
                method: "GET".into(),
                status: Ok((200, 5)),
                tests: vec![TestResult {
                    name: "ok".into(),
                    passed: true,
                    error: None,
                }],
                response: None,
            });
        }
        let runner = v.wb.runner.as_mut().unwrap();
        runner.run = Some(run);
        runner.order.truncate(10);
    });
    b.time("runner, 1,000 results");
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_graphql_explorer(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, path) = workspace("stress-graphql", "http://h.test/graphql");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let types: Vec<_> = std::iter::once(("Query".to_owned(), 200))
        .chain((0..2000).map(|t| (format!("T{t}"), 20)))
        .map(|(name, n)| {
            let fields: Vec<_> = (0..n)
                .map(|f| {
                    let ty = match f % 3 {
                        0 => json!({ "kind": "OBJECT", "name": format!("T{f}") }),
                        _ => json!({ "kind": "SCALAR", "name": "String" }),
                    };
                    json!({ "name": format!("f{f}"), "description": "a field", "args": [], "type": ty })
                })
                .collect();
            json!({ "kind": "OBJECT", "name": name, "description": "a type", "fields": fields })
        })
        .collect();
    let text = json!({ "data": { "__schema": { "queryType": { "name": "Query" }, "mutationType": null, "types": types } } }).to_string();
    let mut b = Bench { handle, view, cx };
    b.set(|v| {
        let draft = &mut v.wb.open.as_mut().unwrap().draft;
        draft.method = "GRAPHQL".into();
        draft.body = Body::GraphQL {
            query: "query A { f1 }".into(),
            variables: "{}".into(),
        };
        v.wb.req_tab = ReqTab::Body;
        v.wb.explorer.url = "http://h.test/graphql".into();
        v.wb.explorer.schema = Some(graphql::parse(&text));
    });
    b.time("GraphQL, 2,000 types");
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_stream_log(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, path) = workspace("stress-stream", "wss://h.test/");
    let (handle, view) = open(ws, cx);
    show(&view, path, handle, cx);
    let mut b = Bench { handle, view, cx };
    b.set(|v| {
        let open = v.wb.open.as_mut().unwrap();
        open.draft.method = "WS".into();
        let mut log = Log::default();
        for i in 0..20_000 {
            log.push(
                Duration::from_millis(i),
                Event::In(format!("[a.b] {i} {}", "m".repeat(1000))),
            );
        }
        v.wb.stream = Some(StreamSession {
            path: open.path.clone(),
            started: Instant::now(),
            opened: std::time::SystemTime::now(),
            log: Arc::new(std::sync::Mutex::new(log)),
            selected: None,
            outgoing: None,
            grpc: None,
            socketio: false,
            live: true,
            filter: LogFilter::default(),
            abort: v.wb.rt.spawn(async {}).abort_handle(),
        });
    });
    b.time("stream log, 5,000 events");
}

#[gpui_kit::test]
#[ignore = "stress"]
fn stress_capture_pane(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (ws, _) = workspace("stress-capture", "http://h.test/");
    let (handle, view) = open(ws, cx);
    let body = rows(4000);
    let server = http::tests::serve(move |_| {
        (
            "200 OK\r\ncontent-type: application/json".into(),
            body.clone(),
        )
    });
    let mut b = Bench { handle, view, cx };
    b.set(|v| v.wb.capture_shown = true);
    let mut proxy = None;
    b.set(|v| {
        v.wb.start_capture(&v.repaint.clone());
        proxy = v.wb.capturing();
    });
    let proxy = proxy.expect("listening");
    for i in 0..1000 {
        use std::io::{Read as _, Write as _};
        let mut app = std::net::TcpStream::connect(proxy).unwrap();
        let url = format!("http://{server}/items/{i}");
        write!(
            app,
            "GET {url} HTTP/1.1\r\nHost: {server}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        app.read_to_string(&mut String::new()).unwrap();
    }
    std::thread::sleep(Duration::from_millis(300));
    b.time("capture, 1,000 flows");
    b.set(|v| {
        let view = v.wb.capture.as_mut().unwrap();
        view.picked = view.flows.with(|l| Some(l[950].id));
    });
    b.time("capture, a 190 KB flow picked");
}
