//! What a frame costs in each view at the largest realistic load, with the pointer moving as
//! it does over a window. Ignored; docs/scripts/stress-ui.sh runs them and collects the
//! `PERF {json}` lines.

use super::*;
use crate::model::{Example, Folder};

const FRAMES: usize = 20;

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

/// 5,000 requests in 20 areas of 10 folders, an environment of 1,000 variables.
fn big_workspace(name: &str) -> (Workspace, PathBuf) {
    let ws = workspace(name);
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
    (ws, dir)
}

fn requests(nodes: &[Node], out: &mut Vec<PathBuf>, folders: &mut Vec<PathBuf>) {
    for n in nodes {
        match n {
            Node::Folder { path, children, .. } => {
                folders.push(path.clone());
                requests(children, out, folders);
            }
            Node::Request { path, .. } => out.push(path.clone()),
        }
    }
}

fn time(h: &mut Harness<'_, App>, what: &str) {
    h.run_steps(3);
    let mut ms = Vec::new();
    for i in 0..FRAMES {
        let x = 300.0 + (i % 2) as f32 * 200.0;
        h.event(egui::Event::PointerMoved(egui::pos2(x, 400.0)));
        let start = Instant::now();
        h.step();
        ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    report(what, ms);
}

fn report(what: &str, mut ms: Vec<f64>) {
    ms.sort_by(f64::total_cmp);
    let rss = memory_stats::memory_stats().unwrap().physical_mem >> 20;
    let line = serde_json::json!({ "name": what, "n": ms.len(), "median_ms": ms[ms.len() / 2], "max_ms": ms[ms.len() - 1], "rss_mb": rss });
    println!("PERF {line}");
}

fn json(n: usize) -> String {
    let rows: Vec<String> = (0..n)
        .map(|i| format!(r#"  {{"id": {i}, "name": "item {i}", "ok": true}}"#))
        .collect();
    format!("[\n{}\n]", rows.join(",\n"))
}

/// The big workspace open on one request, the tree closed.
fn opened(name: &str) -> (Harness<'static, App>, PathBuf, Vec<PathBuf>, Vec<PathBuf>) {
    let (ws, dir) = big_workspace(name);
    let start = Instant::now();
    let mut h = harness(ws);
    h.step();
    report(
        "start: 5,000 requests",
        vec![start.elapsed().as_secs_f64() * 1000.0],
    );
    let (mut all, mut folders) = (Vec::new(), Vec::new());
    requests(&h.state().wb.tree, &mut all, &mut folders);
    assert_eq!(all.len(), 5000);
    let start = Instant::now();
    h.state_mut().wb.activate(all[0].clone(), true);
    h.step();
    report(
        "a request opened",
        vec![start.elapsed().as_secs_f64() * 1000.0],
    );
    for f in &folders {
        set_open(&h, f, false);
    }
    h.run();
    (h, dir, all, folders)
}

fn set_open(h: &Harness<'_, App>, folder: &Path, open: bool) {
    let id = egui::Id::new(("tree-folder", folder));
    let mut state =
        egui::collapsing_header::CollapsingState::load_with_default_open(&h.ctx, id, open);
    state.set_open(open);
    state.store(&h.ctx);
}

#[test]
#[ignore = "stress"]
fn stress_sidebar_and_tabs() {
    let (mut h, _, all, folders) = opened("stress-tree");
    time(&mut h, "request open, tree closed");
    for p in &all[1..50] {
        h.state_mut().wb.activate(p.clone(), true);
    }
    h.run();
    for f in &folders {
        set_open(&h, f, false);
    }
    assert_eq!(h.state().wb.tabs.len(), 50);
    time(&mut h, "50 tabs");
    h.state_mut().wb.show_history = true;
    let entries = |i: usize| HistoryEntry::new(format!("a/{i}"), 200, 5, request(i));
    h.state_mut().wb.history = (0..200).map(entries).collect();
    time(&mut h, "history, 200 rows");
    h.state_mut().wb.show_history = false;
    h.state_mut().wb.tree_filter = "order 49".into();
    time(&mut h, "tree filtered to 111");
    h.state_mut().wb.tree_filter = "order".into();
    time(&mut h, "tree filtered, 5,000 match");
    h.state_mut().wb.tree_filter.clear();
    for f in &folders {
        set_open(&h, f, true);
    }
    time(&mut h, "tree all open");
    h.state_mut().wb.tree_picked = all[..500].to_vec();
    time(&mut h, "tree all open, 500 picked");
    h.state_mut().wb.tree_picked.clear();
    for f in &folders {
        set_open(&h, f, false);
    }
    h.state_mut().wb.dialog = Some(Dialog::Switch {
        query: "order 49".into(),
        selected: 0,
    });
    time(&mut h, "Ctrl+K, a query typed");
    h.state_mut().wb.dialog = None;
}

#[test]
#[ignore = "stress"]
fn stress_request_editor() {
    let (mut h, ..) = opened("stress-editor");
    let body = json(2_400);
    h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Json { text: body };
    for (tab, what) in [
        (ReqTab::Params, "112 KB body, Params"),
        (ReqTab::Headers, "112 KB body, Headers"),
        (ReqTab::Body, "112 KB body, Body"),
        (ReqTab::Auth, "112 KB body, Auth"),
        (ReqTab::Settings, "112 KB body, Settings"),
    ] {
        h.state_mut().wb.req_tab = tab;
        time(&mut h, what);
    }
    h.state_mut().wb.code = true;
    time(&mut h, "112 KB body, code panel");
    h.state_mut().wb.code = false;
    h.state_mut().wb.open.as_mut().unwrap().draft.body = Body::Json {
        text: json(100_000),
    };
    h.state_mut().wb.req_tab = ReqTab::Params;
    time(&mut h, "5 MB body, Params");
    h.state_mut().wb.req_tab = ReqTab::Headers;
    time(&mut h, "5 MB body, Headers");
    h.state_mut().wb.code = true;
    time(&mut h, "5 MB body, code panel");
    h.state_mut().wb.code = false;
    let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
    d.body = Body::None;
    d.params = (0..500)
        .map(|i| KeyValue::new(format!("p{i}"), "{{var_1}}"))
        .collect();
    h.state_mut().wb.req_tab = ReqTab::Params;
    time(&mut h, "500 params");
    let d = &mut h.state_mut().wb.open.as_mut().unwrap().draft;
    d.params.clear();
    d.description =
        "# Title\n\nSome *text* with a [link](https://h.test/).\n\n- one\n- two\n\n".repeat(1500);
    h.state_mut().wb.req_tab = ReqTab::Docs;
    time(&mut h, "100 KB docs, written");
    h.get_by_label("Preview").click();
    time(&mut h, "100 KB docs, preview");
}

#[test]
#[ignore = "stress"]
fn stress_variables() {
    let (mut h, dir, ..) = opened("stress-vars");
    h.state_mut().wb.quick_look = true;
    time(&mut h, "1,000 variables, quick look");
    h.state_mut().wb.quick_look = false;
    h.state_mut().wb.open_env_editor(Some("dev".into()), &[]);
    time(&mut h, "1,000 variables, environment editor");
    h.state_mut().wb.env_editor = None;
    h.state_mut().wb.open_folder_editor(dir);
    let ed = &mut h.state_mut().wb.folders[0];
    ed.folder.vars = (0..1000)
        .map(|i| KeyValue::new(format!("f{i}"), "v"))
        .collect();
    time(&mut h, "1,000 variables, folder page");
    h.state_mut().wb.folder_shown = false;
    let url = reqwest::Url::parse("https://h.example.com/").unwrap();
    for i in 0..5000 {
        let host = reqwest::Url::parse(&format!("https://h{}.example.com/", i % 500)).unwrap();
        h.state()
            .wb
            .cookies
            .set(&host, &format!("c{i}"), "v")
            .unwrap();
    }
    h.state().wb.cookies.set(&url, "one", "v").unwrap();
    h.state_mut().wb.cookie_manager = true;
    time(&mut h, "5,000 cookies");
}

#[test]
#[ignore = "stress"]
fn stress_response() {
    let (mut h, _, all, _) = opened("stress-response");
    let big = json(20_000);
    let resp = http::Response {
        status: 200,
        reason: "OK".into(),
        version: "HTTP/1.1".into(),
        elapsed: Duration::ZERO,
        headers: vec![("content-type".into(), "application/json".into())],
        body: big.clone(),
        truncated: false,
        sent: Default::default(),
        bytes: None,
    };
    for _ in 0..10 {
        h.state().wb.ws.add_response(&all[0], &resp).unwrap();
    }
    time(&mut h, "10 past responses of 1 MB");
    show_response(&mut h, "application/json", big);
    time(&mut h, "10 past responses, one shown");
    h.state().wb.ws.clear_responses(&all[0]).unwrap();
    time(&mut h, "1 MB response, none kept");
    show_response(&mut h, "application/json", json(300_000));
    time(&mut h, "15 MB response, held");
    let shown = h.state_mut().wb.response.as_mut().unwrap();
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
    h.state_mut().wb.resp_tab = RespTab::Console;
    time(&mut h, "console, 1,000 lines of 4 KB");
    h.state_mut().wb.resp_tab = RespTab::Tests;
    time(&mut h, "1,000 tests");
    h.state_mut().wb.resp_tab = RespTab::Timeline;
    time(&mut h, "timeline");
}

#[test]
#[ignore = "stress"]
fn stress_runner_pane() {
    let (mut h, dir, ..) = opened("stress-runner");
    let start = Instant::now();
    h.state_mut().wb.open_runner(dir);
    h.step();
    report(
        "runner opened, 5,000 requests",
        vec![start.elapsed().as_secs_f64() * 1000.0],
    );
    time(&mut h, "runner, 5,000 requests in order");
    let abort = h.state().wb.rt.spawn(async {}).abort_handle();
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
        abort,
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
    let runner = h.state_mut().wb.runner.as_mut().unwrap();
    runner.run = Some(run);
    runner.order.truncate(10);
    time(&mut h, "runner, 1,000 results");
}

#[test]
#[ignore = "stress"]
fn stress_graphql_explorer() {
    let mut h = with_request("stress-graphql");
    let types: Vec<_> = std::iter::once(("Query".to_owned(), 200))
        .chain((0..2000).map(|t| (format!("T{t}"), 20)))
        .map(|(name, n)| {
            let fields: Vec<_> = (0..n)
                .map(|f| {
                    let ty = match f % 3 {
                        0 => serde_json::json!({ "kind": "OBJECT", "name": format!("T{f}") }),
                        _ => serde_json::json!({ "kind": "SCALAR", "name": "String" }),
                    };
                    serde_json::json!({ "name": format!("f{f}"), "description": "a field", "args": [], "type": ty })
                })
                .collect();
            serde_json::json!({ "kind": "OBJECT", "name": name, "description": "a type", "fields": fields })
        })
        .collect();
    let text = serde_json::json!({ "data": { "__schema": { "queryType": { "name": "Query" }, "mutationType": null, "types": types } } }).to_string();
    let app = h.state_mut();
    let draft = &mut app.wb.open.as_mut().unwrap().draft;
    (draft.method, draft.url) = ("GRAPHQL".into(), "http://h.test/graphql".into());
    draft.body = Body::GraphQL {
        query: "query A { f1 }".into(),
        variables: "{}".into(),
    };
    app.wb.req_tab = ReqTab::Body;
    app.wb.explorer.url = "http://h.test/graphql".into();
    app.wb.explorer.schema = Some(crate::graphql::parse(&text));
    time(&mut h, "GraphQL, 2,000 types");
    h.state_mut().wb.explorer.filter = "f1".into();
    time(&mut h, "GraphQL, 2,000 types filtered");
}

#[test]
#[ignore = "stress"]
fn stress_stream_log() {
    let mut h = with_request("stress-stream");
    stream_with_a_message_open(&mut h, "NATS");
    let session = h.state_mut().wb.stream.as_mut().unwrap();
    {
        let mut log = session.log.lock().unwrap();
        for i in 0..20_000 {
            log.push(
                Duration::from_millis(i),
                Event::In(format!("[a.b] {i} {}", "m".repeat(1000))),
            );
        }
    }
    time(&mut h, "stream log, 5,000 events");
    h.state_mut().wb.stream.as_mut().unwrap().filter.text = "99".into();
    time(&mut h, "stream log, filtered");
}

#[test]
#[ignore = "stress"]
fn stress_capture_pane() {
    let mut h = with_request("stress-capture");
    let body = json(4000);
    let server = crate::http::tests::serve(move |_| {
        (
            "200 OK\r\ncontent-type: application/json".into(),
            body.clone(),
        )
    });
    h.state_mut().wb.capture_shown = true;
    h.run();
    h.get_by_label("Start capturing").click();
    h.run();
    let proxy = h.state_mut().wb.capturing().expect("listening");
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
    wait_live(&mut h, |app| {
        let flows = &app.wb.capture.as_ref().unwrap().flows;
        flows.with(|l| l.iter().filter(|f| f.elapsed.is_some()).count() == 1000)
    });
    time(&mut h, "capture, 1,000 flows");
    h.state_mut().wb.capture.as_mut().unwrap().filter = "items/9".into();
    time(&mut h, "capture, filtered");
    let view = h.state_mut().wb.capture.as_mut().unwrap();
    view.picked = view.flows.with(|l| Some(l[950].id));
    time(&mut h, "capture, a 190 KB flow picked");
    drop(h);
    let conn = |i: usize| crate::conns::Conn {
        process: format!("process {}", i % 300),
        pid: i as u32,
        proto: "TCP".into(),
        local: format!("127.0.0.1:{i}"),
        remote: format!("10.0.0.{}:443", i % 250),
        state: "ESTABLISHED".into(),
    };
    for (filter, what) in [
        ("", "10,000 connections"),
        ("443", "10,000 connections filtered"),
    ] {
        let mut table = crate::conns::Table::default();
        table.list = Some(Ok((0..10_000).map(conn).collect()));
        let mut alone = Harness::new_ui(|ui| conns_list(ui, &table, filter));
        alone.run_steps(3);
        let ms = (0..FRAMES)
            .map(|_| {
                let start = Instant::now();
                alone.step();
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        report(what, ms);
    }
}
