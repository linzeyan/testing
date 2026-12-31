//! Feature by feature stress runs at the largest realistic load. Ignored: `make test` skips
//! them; docs/scripts/stress-core.sh runs each in its own process on a fixed spec and
//! collects the `PERF {json}` lines.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::model::{Auth, Body, Example, Folder, KeyValue, Request};
use crate::runner::{RunPlan, Vars};
use crate::store::{Node, Workspace};

const FOLDERS: usize = 200;
const REQUESTS: usize = 5000;

/// (now, peak) resident MB; zeros off Linux.
fn rss() -> (f64, f64) {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mb = |name: &str| {
        (status.lines().find_map(|l| l.strip_prefix(name)))
            .and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(0.0)
            / 1024.0
    };
    (mb("VmRSS:"), mb("VmHWM:"))
}

fn report(name: &str, load: &str, mut ms: Vec<f64>, extra: Value) {
    ms.sort_by(f64::total_cmp);
    let (now, peak) = rss();
    let line = json!({
        "name": name, "load": load, "n": ms.len(),
        "median_ms": ms.get(ms.len() / 2), "max_ms": ms.last(),
        "rss_mb": now.round(), "peak_mb": peak.round(), "extra": extra,
    });
    println!("PERF {line}");
}

fn measure<T>(name: &str, load: &str, n: usize, mut f: impl FnMut() -> T) -> T {
    let mut ms = Vec::new();
    let mut last = None;
    for _ in 0..n {
        drop(last.take());
        let t = Instant::now();
        last = Some(f());
        ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    report(name, load, ms, Value::Null);
    last.unwrap()
}

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("apitool-stress-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn request(i: usize) -> Request {
    Request {
        name: format!("Get order {i}"),
        method: ["GET", "POST", "PUT", "DELETE"][i % 4].into(),
        url: format!("{{{{host}}}}/v1/tenants/:tenant/orders/{i}?page=1&size=50&q={{{{term}}}}"),
        description: format!("Order {i}: what it returns, and when it fails."),
        params: vec![
            KeyValue::new("page", "1"),
            KeyValue::new("size", "50"),
            KeyValue::new("q", "{{term}}"),
        ],
        path_vars: vec![KeyValue::new("tenant", "acme")],
        headers: (0..5)
            .map(|h| KeyValue::new(format!("X-Header-{h}"), "{{token}}"))
            .collect(),
        body: Body::Json {
            text: format!(
                "{{\n  \"id\": {i},\n  \"note\": \"{}\"\n}}",
                "x".repeat(400)
            ),
        },
        tests: "pm.test('ok', function () { pm.response.to.have.status(200); });".into(),
        examples: vec![Example {
            name: "OK".into(),
            status: 200,
            content_type: "application/json".into(),
            body: format!("{{\"id\": {i}, \"rows\": \"{}\"}}", "y".repeat(400)),
        }],
        ..Default::default()
    }
}

/// `REQUESTS` requests in `FOLDERS` folders, two levels deep.
#[allow(clippy::type_complexity)]
fn tree() -> (Vec<(String, Folder)>, Vec<(String, Request)>) {
    let folder = |f: usize| format!("area{}/folder{f}", f % 20);
    let mut folders = vec![(String::new(), Folder::default())];
    folders.extend((0..20).map(|a| (format!("area{a}"), Folder::default())));
    folders.extend((0..FOLDERS).map(|f| (folder(f), Folder::default())));
    let requests = (0..REQUESTS)
        .map(|i| (format!("{}/order {i}", folder(i % FOLDERS)), request(i)))
        .collect();
    (folders, requests)
}

fn big_workspace(name: &str) -> (Workspace, PathBuf) {
    let ws = Workspace::open(fresh(name)).unwrap();
    let (folders, requests) = tree();
    let dir = ws.add_tree("Shop", &folders, &requests).unwrap();
    (ws, dir)
}

fn first_requests(nodes: &[Node], out: &mut Vec<PathBuf>) {
    for n in nodes {
        match n {
            Node::Folder { children, .. } => first_requests(children, out),
            Node::Request { path, .. } => out.push(path.clone()),
        }
    }
}

fn runtime() -> tokio::runtime::Runtime {
    crate::net::install_provider();
    (tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build())
    .unwrap()
}

fn clients(rt: &tokio::runtime::Runtime) -> crate::net::Clients {
    let net = crate::net::Network {
        proxy: crate::net::ProxyMode::None,
        ..Default::default()
    };
    rt.block_on(crate::net::build_client(net)).unwrap()
}

/// Keeps connections open, so the server isn't what's measured.
fn keepalive_server(body: String) -> std::net::SocketAddr {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let answer: Arc<[u8]> = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
    .into();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let answer = answer.clone();
            std::thread::spawn(move || {
                let _ = s.set_nodelay(true);
                let mut buf = vec![0; 64 * 1024];
                let mut got = Vec::new();
                loop {
                    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => got.extend_from_slice(&buf[..n]),
                        }
                    }
                    got.clear();
                    if s.write_all(&answer).is_err() {
                        return;
                    }
                }
            });
        }
    });
    addr
}

fn rows_json(bytes: usize) -> String {
    let mut out = String::from("{\"data\":[");
    let mut i = 0;
    while out.len() < bytes {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            r#"{{"id":{i},"name":"客戶 {i}","email":"user{i}@example.test","tags":["a","b"],"nested":{{"ok":true,"score":{}.5}}}}"#,
            i % 100
        );
        i += 1;
    }
    out.push_str("]}");
    out
}

#[test]
#[ignore = "stress"]
fn stress_store_tree() {
    let load = "5,000 requests, 220 folders";
    let (folders, requests) = tree();
    let ws = Workspace::open(fresh("tree")).unwrap();
    let dir = measure("store.add_tree", load, 1, || {
        ws.add_tree("Shop", &folders, &requests).unwrap()
    });
    let nodes = measure("store.tree", load, 10, || ws.tree());
    let mut paths = Vec::new();
    first_requests(&nodes, &mut paths);
    assert_eq!(paths.len(), REQUESTS);
    let one = paths[2500].clone();
    let req = measure("store.load_request", load, 50, || {
        ws.load_request(&one).unwrap()
    });
    let mut i = 0;
    measure("store.save_request", load, 50, || {
        i += 1;
        let r = Request {
            url: format!("http://h.test/{i}"),
            ..req.clone()
        };
        ws.save_request(&one, &r).unwrap();
    });
    measure("store.load_requests_in", load, 5, || {
        ws.load_requests_in(&dir, None).unwrap().len()
    });
    let sub = one.parent().unwrap().to_owned();
    measure("store.create_request", load, 20, || {
        ws.create_request(&sub, "New").unwrap()
    });
    measure("store.rename_request", load, 20, || {
        ws.rename(&one, "Renamed").unwrap()
    });
    measure("store.rename_folder_all", load, 3, || {
        let new = ws.rename(&dir, "Shop2").unwrap();
        ws.rename(&new, "Shop").unwrap()
    });
    let other = paths[1].clone();
    measure("store.place", load, 10, || {
        ws.place(&paths[0], &other, true).unwrap()
    });
    measure("store.last_statuses", load, 10, || ws.last_statuses().len());
    let copy = measure("store.duplicate_folder_all", load, 1, || {
        ws.duplicate(&dir, &Default::default()).unwrap()
    });
    measure("store.delete_folder_all", load, 1, || {
        ws.delete(&copy).unwrap()
    });
    measure("docs.markdown", load, 3, || {
        crate::docs::markdown(&ws, &dir).unwrap().len()
    });
}

#[test]
#[ignore = "stress"]
fn stress_store_sync() {
    let load = "5,000 requests, 220 folders";
    let (ws, dir) = big_workspace("sync");
    measure("sync.first_export", load, 1, || ws.sync().unwrap());
    measure("sync.nothing_changed", load, 10, || ws.sync().unwrap());
    let mut paths = Vec::new();
    first_requests(&ws.tree(), &mut paths);
    let mut i = 0;
    measure("sync.one_request_edited", load, 5, || {
        i += 1;
        let r = Request {
            url: format!("http://h.test/{i}"),
            ..Default::default()
        };
        ws.save_request(&paths[10], &r).unwrap();
        ws.sync().unwrap()
    });
    let files = ws.tree_files().unwrap();
    let one = files
        .iter()
        .find(|(p, _)| p.ends_with(".toml") && p.starts_with("collections/"))
        .unwrap();
    let file = ws.root.join(&one.0);
    measure("sync.one_file_edited", load, 3, || {
        i += 1;
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{text}\n# {i}\n")).unwrap();
        ws.sync().unwrap()
    });
    measure("sync.tree_files", load, 3, || {
        ws.tree_files().unwrap().len()
    });
    let _ = dir;
}

#[test]
#[ignore = "stress"]
fn stress_store_vars() {
    let load = "2,000 variables in the environment, 2,000 globals";
    let ws = Workspace::open(fresh("vars")).unwrap();
    let rows: Vec<KeyValue> = (0..2000)
        .map(|i| KeyValue::new(format!("var_{i}"), format!("value {i}")))
        .collect();
    let secret: Vec<KeyValue> = (0..200)
        .map(|i| KeyValue::new(format!("secret_{i}"), format!("s3cret {i}")))
        .collect();
    measure("env.add", load, 1, || {
        ws.add_env("prod", &rows, &secret).unwrap()
    });
    measure("env.save", load, 5, || {
        ws.save_env(Some("prod"), &rows, &secret).unwrap()
    });
    ws.save_env(None, &rows, &[]).unwrap();
    let env = measure("env.vars", load, 20, || ws.env_vars(Some("prod")).unwrap());
    measure("env.set_var", load, 20, || {
        ws.set_var(Some("prod"), "var_1000", "x", false).unwrap()
    });
    let changes = (0..100)
        .map(|i| (format!("var_{i}"), Some("new".to_owned())))
        .collect();
    measure("env.apply_100_changes", load, 5, || {
        ws.apply_changes(Some("prod"), &changes).unwrap()
    });

    let mut text = String::new();
    while text.len() < 1 << 20 {
        let _ = writeln!(text, "{{\"k\": \"{{{{var_{}}}}}\"}},", text.len() % 2000);
    }
    let mut missing = Vec::new();
    measure(
        "model.resolve",
        "1 MB body, 45,000 variables used",
        5,
        || {
            missing.clear();
            crate::model::resolve(&text, &env, &mut missing).len()
        },
    );
    let unknown = text.replace("var_", "nope_");
    measure(
        "model.resolve_unknown",
        "1 MB body, 45,000 undefined, 2,000 names",
        3,
        || {
            missing.clear();
            crate::model::resolve(&unknown, &env, &mut missing).len()
        },
    );
    let req = Request {
        url: "http://h.test/{{var_1}}".into(),
        params: (0..500)
            .map(|i| KeyValue::new(format!("p{i}"), format!("{{{{var_{i}}}}}")))
            .collect(),
        headers: (0..500)
            .map(|i| KeyValue::new(format!("h{i}"), format!("{{{{var_{i}}}}}")))
            .collect(),
        body: Body::Json { text },
        ..Default::default()
    };
    measure(
        "model.request_resolved",
        "1 MB body, 500 params, 500 headers",
        5,
        || req.resolved(&env).1.len(),
    );
    let mut r = req.clone();
    measure("model.url_from_params", "500 params", 20, || {
        r.url_from_params()
    });
    measure("model.params_from_url", "500 params", 20, || {
        r.params_from_url()
    });
    measure("workbench.undefined", "the same request", 5, || {
        crate::workbench::envs::undefined(&req, &env).len()
    });
    let Body::Json { text } = &req.body else {
        unreachable!()
    };
    measure("workbench.var_spans", "1 MB body", 5, || {
        crate::workbench::vars::var_spans(text, &env).len()
    });
}

#[test]
#[ignore = "stress"]
fn stress_store_history() {
    let load = "history at its cap, 50 responses of 1 MB on one request";
    let ws = Workspace::open(fresh("history")).unwrap();
    let entry = |i: usize| crate::store::HistoryEntry::new(format!("a/{i}"), 200, 5, request(i));
    measure("history.append", "200 sends", 200, || {
        ws.append_history(&entry(1)).unwrap()
    });
    let all = measure("history.load", load, 10, || ws.load_history());
    println!("history kept {}", all.len());
    measure("history.replace", load, 3, || {
        ws.replace_history(&all).unwrap()
    });
    let path = ws.request_path("one").unwrap();
    ws.save_request(&path, &request(0)).unwrap();
    let body = rows_json(1 << 20);
    let rt = runtime();
    let http = clients(&rt);
    let url = format!("http://{}/x", keepalive_server(body));
    let get = Request {
        url,
        ..Default::default()
    };
    let resp = rt.block_on(crate::runner::send(&http, get)).unwrap();
    measure("responses.add", load, 60, || {
        ws.add_response(&path, &resp).unwrap()
    });
    let metas = measure("responses.list", load, 20, || ws.responses(&path));
    println!("responses kept {}", metas.len());
    measure("responses.load", load, 10, || {
        ws.load_response(metas[0].id).unwrap().body.len()
    });
    measure("responses.last_statuses", load, 10, || {
        ws.last_statuses().len()
    });
}

#[test]
#[ignore = "stress"]
fn stress_cookies() {
    let load = "5,000 cookies on 500 hosts";
    let jar = crate::cookies::Jar::from_json("");
    let url =
        |i: usize| reqwest::Url::parse(&format!("https://h{}.example.com/a", i % 500)).unwrap();
    measure("cookies.set_5000", load, 1, || {
        (0..5000).for_each(|i| {
            jar.set(&url(i), &format!("c{i}"), &"v".repeat(100))
                .unwrap()
        });
    });
    let text = measure("cookies.to_json", load, 10, || jar.to_json().unwrap());
    measure("cookies.from_json", load, 10, || {
        crate::cookies::Jar::from_json(&text)
    });
    measure("cookies.rows", load, 10, || jar.rows().len());
    measure("cookies.for_url", load, 50, || jar.for_url(&url(7)).len());

    // As after every response.
    let load = "200 cookies on 200 hosts";
    let jar = crate::cookies::Jar::from_json("");
    (0..200).for_each(|i| {
        jar.set(&url(i), &format!("c{i}"), &"v".repeat(100))
            .unwrap()
    });
    let root = fresh("cookies");
    let ws = Workspace::open(root.clone()).unwrap();
    ws.save_cookies(&jar.to_json().unwrap()).unwrap();
    measure("cookies.save_200", load, 200, || {
        ws.save_cookies(&jar.to_json().unwrap()).unwrap()
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "stress"]
fn stress_import_export() {
    let load = "5,000 requests, 220 folders";
    let (ws, dir) = big_workspace("export");
    let (postman, ..) = measure("postman.export", load, 3, || {
        crate::postman::collection(&ws, &dir).unwrap()
    });
    let (insomnia, _) = measure("insomnia.export", load, 3, || {
        crate::insomnia::export(&ws, &dir).unwrap()
    });
    let (spec, _) = measure("openapi.export", load, 3, || {
        crate::openapi::export(&ws, &dir).unwrap()
    });
    let spec = spec.to_string();
    let entries: Vec<Value> = (0..5000)
        .map(|i| {
            json!({ "startedDateTime": "2026-01-01T00:00:00Z", "time": 5,
                "request": { "method": "POST", "url": format!("https://h.test/v1/{i}?a=1"),
                    "headers": [{ "name": "accept", "value": "*/*" }], "queryString": [],
                    "postData": { "mimeType": "application/json", "text": "x".repeat(2000) } },
                "response": { "status": 200, "headers": [], "content": { "mimeType": "application/json", "text": "y".repeat(2000) } } })
        })
        .collect();
    let har = json!({ "log": { "version": "1.2", "entries": entries } }).to_string();
    let env = json!({ "name": "prod", "_postman_variable_scope": "environment",
        "values": (0..10_000).map(|i| json!({ "key": format!("k{i}"), "value": "v", "enabled": true })).collect::<Vec<_>>() })
    .to_string();
    for (name, text) in [
        ("postman", &postman),
        ("insomnia", &insomnia),
        ("openapi", &spec),
        ("har", &har),
        ("environment", &env),
    ] {
        let load = format!("{:.1} MB", text.len() as f64 / 1e6);
        measure(&format!("{name}.parse"), &load, 3, || {
            drop(crate::import::parse(text).map_err(|e| panic!("{e}")))
        });
        let ws = Workspace::open(fresh(&format!("import-{name}"))).unwrap();
        let done = measure(&format!("{name}.into_workspace"), &load, 1, || {
            crate::import::into_workspace(&ws, text).unwrap()
        });
        println!(
            "{name}: {} requests, {} warnings",
            done.requests,
            done.warnings.len()
        );
    }
    let nested = {
        let mut schemas = serde_json::Map::new();
        for i in 0..60 {
            let props: serde_json::Map<String, Value> = (0..4)
                .map(|p| (format!("p{p}"), json!({ "$ref": format!("#/components/schemas/S{}", (i * 4 + p + 1) % 60) })))
                .collect();
            schemas.insert(
                format!("S{i}"),
                json!({ "type": "object", "properties": props }),
            );
        }
        let paths: serde_json::Map<String, Value> = (0..20)
            .map(|i| {
                let body = json!({ "content": { "application/json": { "schema": { "$ref": format!("#/components/schemas/S{i}") } } } });
                (format!("/p{i}"), json!({ "post": { "requestBody": body, "responses": { "200": { "description": "ok" } } } }))
            })
            .collect();
        json!({ "openapi": "3.0.0", "info": { "title": "N", "version": "1" }, "paths": paths, "components": { "schemas": schemas } }).to_string()
    };
    measure(
        "openapi.parse_nested",
        "20 operations, 60 schemas that refer to 4 others each",
        1,
        || {
            drop(crate::import::parse(&nested).map_err(|e| panic!("{e}")));
        },
    );
}

#[test]
#[ignore = "stress"]
fn stress_bodies() {
    let json = rows_json(16 << 20);
    let load = "16 MB JSON";
    let pretty = measure("http.pretty_json", load, 3, || {
        crate::http::pretty_json(&json).unwrap()
    });
    measure("http.minify_json", "the same, pretty", 3, || {
        crate::http::minify_json(&pretty).unwrap().len()
    });
    let v: Value = serde_json::from_str(&json).unwrap();
    for path in [
        "$.data[*].id",
        "$..id",
        "$..*",
        "$.data[?(@.id > 100)].email",
    ] {
        measure(&format!("jsonpath {path}"), load, 3, || {
            crate::jsonpath::select(&v, path).unwrap()
        });
    }
    drop(v);
    let starts = measure("response.line_starts", "the pretty text", 5, || {
        crate::workbench::response::line_starts(&pretty)
    });
    measure("response.wrap_rows", "the pretty text", 3, || {
        crate::workbench::response::wrap_rows(&pretty, &starts, 100).len()
    });
    measure("response.fold_end_top", "the pretty text", 3, || {
        crate::workbench::response::fold_end(&pretty, &starts, 0)
    });
    let last = starts.len() - 8;
    measure("response.json_path_at_end", "the pretty text", 5, || {
        crate::workbench::response::json_path_at(&pretty, &starts, last)
    });
    let re = crate::workbench::response::pattern("user", false, false, false).unwrap();
    measure("response.find", "the pretty text", 5, || {
        crate::workbench::response::hits(&re, &pretty).len()
    });
    drop(pretty);
    let mut xml = String::from("<rows>");
    let mut i = 0;
    while xml.len() < 16 << 20 {
        let _ = write!(
            xml,
            "<row id=\"{i}\"><name>客戶 {i}</name><ok>true</ok></row>"
        );
        i += 1;
    }
    xml.push_str("</rows>");
    measure("http.pretty_xml", "16 MB XML", 3, || {
        crate::http::pretty_xml(&xml).unwrap().len()
    });
    for path in ["//row/name", "/rows/row[@id='5']", "//name/text()"] {
        measure(&format!("xpath {path}"), "16 MB XML", 3, || {
            crate::xpath::select(&xml, path).unwrap().len()
        });
    }
    drop(xml);
    let bytes: Vec<u8> = (0..16usize << 20).map(|i| (i * 31 % 251) as u8).collect();
    measure("binary.hexdump", "16 MB", 3, || {
        crate::binary::hexdump(&bytes).len()
    });
    measure("binary.lossy", "16 MB", 3, || {
        crate::binary::lossy(&bytes).len()
    });
    measure("model.encode_hex", "16 MB", 3, || {
        crate::model::encode_hex(&bytes).len()
    });
}

#[test]
#[ignore = "stress"]
fn stress_editor() {
    use crate::workbench::{codeedit, syntax};
    let json = crate::http::pretty_json(&rows_json(1 << 20)).unwrap();
    let load = "1.6 MB JSON body";
    measure("syntax.tokens_json", load, 5, || {
        syntax::tokens(&json, syntax::Lang::Json).len()
    });
    measure("body.json_error", load, 5, || {
        crate::workbench::body::json_error(&json)
    });
    measure("codeedit.format_json", load, 5, || {
        codeedit::format(&json, Some(syntax::Lang::Json), "  ")
            .unwrap()
            .len()
    });
    let mut js = String::new();
    while js.len() < 200 << 10 {
        let n = js.len();
        let _ = writeln!(
            js,
            "function f{n}(a, b) {{ if (a > b) {{ return pm.expect(a).to.equal({n}); }} else {{ return [a, b, 'x{n}']; }} }}"
        );
    }
    measure("syntax.tokens_js", "200 KB script", 10, || {
        syntax::tokens(&js, syntax::Lang::JavaScript).len()
    });
    measure("script.beautify", "200 KB script", 3, || {
        crate::script::beautify(&js, "  ").unwrap().len()
    });
    let rows: Vec<KeyValue> = (0..5000)
        .map(|i| KeyValue::new(format!("k{i}"), "v"))
        .collect();
    let bulk = measure("editor.to_bulk", "5,000 rows", 10, || {
        crate::workbench::editor::to_bulk(&rows)
    });
    measure("editor.from_bulk", "5,000 rows", 5, || {
        crate::workbench::editor::from_bulk(&bulk, &rows).len()
    });
}

#[test]
#[ignore = "stress"]
fn stress_codegen() {
    let body = crate::http::pretty_json(&rows_json(1 << 20)).unwrap();
    let req = Request {
        method: "POST".into(),
        url: "https://h.test/v1/orders?a=1".into(),
        headers: (0..50)
            .map(|i| KeyValue::new(format!("X-H-{i}"), "v"))
            .collect(),
        body: Body::Json { text: body },
        ..Default::default()
    };
    let mut slow: Vec<(f64, &str)> = Vec::new();
    for target in crate::codegen::targets("POST") {
        let t = Instant::now();
        let _ = crate::codegen::generate(target, req.clone()).unwrap();
        slow.push((t.elapsed().as_secs_f64() * 1000.0, target));
    }
    slow.sort_by(|a, b| b.0.total_cmp(&a.0));
    let all = slow.iter().map(|s| s.0).collect();
    report(
        "codegen.every_target",
        "1.6 MB body, 50 headers",
        all,
        json!(slow[..5]),
    );
    let curl = crate::codegen::generate("cURL", req.clone())
        .or_else(|_| crate::codegen::generate(crate::codegen::targets("POST")[0], req))
        .unwrap();
    let _ = measure("curl.from_curl", "1.6 MB command", 5, || {
        crate::curl::from_curl(&curl).map(|r| r.headers.len())
    });
}

fn big_schema(types: usize, fields: usize) -> String {
    let list: Vec<Value> = std::iter::once(json!({ "kind": "OBJECT", "name": "Query", "fields":
        (0..fields * 10).map(|f| json!({ "name": format!("q{f}"), "description": "a root field",
            "args": [{ "name": "id", "type": { "kind": "SCALAR", "name": "ID" } }],
            "type": { "kind": "OBJECT", "name": format!("T{}", f % types) } })).collect::<Vec<_>>() }))
    .chain((0..types).map(|t| {
        json!({ "kind": "OBJECT", "name": format!("T{t}"), "description": "a type",
            "fields": (0..fields).map(|f| {
                let ty = match f % 3 {
                    0 => json!({ "kind": "OBJECT", "name": format!("T{}", (t + f + 1) % types) }),
                    _ => json!({ "kind": "SCALAR", "name": "String" }),
                };
                json!({ "name": format!("f{f}"), "description": "a field", "args": [], "type": ty })
            }).collect::<Vec<_>>() })
    }))
    .collect();
    json!({ "data": { "__schema": { "queryType": { "name": "Query" }, "mutationType": null, "types": list } } }).to_string()
}

#[test]
#[ignore = "stress"]
fn stress_graphql() {
    let body = big_schema(2000, 20);
    let load = format!(
        "2,000 types of 20 fields, {:.1} MB",
        body.len() as f64 / 1e6
    );
    let schema = measure("graphql.parse", &load, 3, || {
        crate::graphql::parse(&body).unwrap()
    });
    measure("graphql.listed", &load, 10, || schema.listed().count());
    let (query, _) = measure("graphql.operation", &load, 10, || {
        schema
            .operation(crate::graphql::Operation::Query, &["q1".into()])
            .unwrap()
    });
    println!("selection of one root field: {} bytes", query.len());
    let mut long = String::from("query Big($id: ID) {\n");
    for i in 0..5000 {
        let _ = writeln!(long, "  a{i}: q{}(id: $id) {{ f1 f2 f4 }}", i % 200);
    }
    long.push_str("}\n");
    let load = "250 KB query";
    measure("graphql.pretty", load, 5, || {
        crate::graphql::pretty(&long).unwrap().len()
    });
    measure("graphql.declared", load, 5, || {
        crate::graphql::declared(&long).len()
    });
    measure("graphql.operation_names", load, 5, || {
        crate::graphql::operation_names(&long).len()
    });
    let at = long.len() - 12;
    measure("graphql.complete", load, 5, || {
        schema.complete(&long, at).map(|c| c.1.len())
    });
    measure("graphql.add", load, 5, || {
        schema
            .add(
                crate::graphql::Operation::Query,
                &["q1".into(), "f0".into()],
                &long,
                "{}",
            )
            .unwrap()
            .0
            .len()
    });
}

fn script_input<'a>(
    map: &'a HashMap<String, String>,
    request: &'a crate::script::WireRequest,
    body: &'a str,
) -> crate::script::Input<'a> {
    crate::script::Input {
        name: "r",
        iteration: 0,
        iteration_count: 1,
        data: map,
        env: map,
        collection: map,
        globals: map,
        locals: map,
        request,
        response: (!body.is_empty()).then_some(crate::script::ScriptResponse {
            code: 200,
            status: "OK",
            time: 5,
            headers: &[],
            body,
        }),
        cookie_url: "http://h.test/",
        jar: None,
        client: None,
    }
}

#[test]
#[ignore = "stress"]
fn stress_scripts() {
    let request = crate::script::WireRequest {
        method: "GET".into(),
        url: "http://h.test/".into(),
        headers: Vec::new(),
        body: None,
    };
    let (none, many): (HashMap<_, _>, HashMap<_, _>) = (
        HashMap::new(),
        (0..2000)
            .map(|i| (format!("var_{i}"), format!("value {i}")))
            .collect(),
    );
    let small = "pm.test('ok', function () { pm.expect(1).to.equal(1); });";
    let ok = |o: crate::script::Output| assert!(o.error.is_none(), "{:?}", o.error);
    measure("script.trivial", "1 test", 500, || {
        ok(crate::script::run(
            small,
            &script_input(&none, &request, ""),
        ))
    });
    measure("script.trivial_again", "1 test", 2000, || {
        ok(crate::script::run(
            small,
            &script_input(&none, &request, ""),
        ))
    });
    measure(
        "script.many_vars",
        "2,000 variables in each scope",
        50,
        || {
            ok(crate::script::run(
                small,
                &script_input(&many, &request, ""),
            ))
        },
    );
    let body = rows_json(5 << 20);
    let parse =
        "pm.test('ok', function () { pm.expect(pm.response.json().data.length).to.be.above(1); });";
    measure("script.big_response", "5 MB body, json()", 5, || {
        ok(crate::script::run(
            parse,
            &script_input(&none, &request, &body),
        ))
    });
    measure("script.tests_10000", "10,000 pm.test calls", 3, || {
        ok(crate::script::run(
            "for (let i = 0; i < 10000; i++) pm.test('t' + i, function () { pm.expect(i).to.equal(i); });",
            &script_input(&none, &request, ""),
        ))
    });
    measure("script.schema_of", "5 MB body", 3, || {
        let v: Value = serde_json::from_str(&body).unwrap();
        crate::script::schema_of(&v).to_string().len()
    });
}

fn stress_run(name: &str, count: usize, save: bool) {
    let rt = runtime();
    let http = clients(&rt);
    let url = format!("http://{}/x", keepalive_server(rows_json(2000)));
    let req = |i: usize| {
        Request {
        url: format!("{url}?i={i}&v={{{{seen}}}}"),
        tests: "pm.test('ok', function () { pm.response.to.have.status(200); }); pm.environment.set('seen', String(pm.info.iteration));".into(),
        ..Default::default()
    }
    };
    let plan = RunPlan {
        requests: (0..10).map(|i| (format!("r{i}"), req(i))).collect(),
        data: Vec::new(),
        iterations: count / 10,
        delay: Duration::ZERO,
        bail: false,
        options: crate::runner::RunOptions {
            save_responses: save,
            ..Default::default()
        },
    };
    let vars = Vars {
        env: (0..500).map(|i| (format!("e{i}"), "v".into())).collect(),
        ..Default::default()
    };
    let (mut at, t) = (Vec::new(), Instant::now());
    let mut n = 0;
    rt.block_on(crate::runner::run_collection(http, plan, vars, |item| {
        assert!(!item.failed(), "{:?} {:?}", item.status, item.tests);
        n += 1;
        if n % (count / 5) == 0 {
            at.push(json!([n, t.elapsed().as_millis() as u64, rss().0.round()]));
        }
    }))
    .unwrap();
    assert_eq!(n, count);
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    report(
        name,
        &format!("{count} requests, a test script each, 500 variables"),
        vec![ms],
        json!({ "per_request_ms": ms / count as f64, "n_ms_rss": at }),
    );
}

#[test]
#[ignore = "stress"]
fn stress_runner() {
    stress_run("runner.10000", 10_000, false);
    stress_run("runner.10000_saving", 10_000, true);
}

#[test]
#[ignore = "stress"]
fn stress_loadtest() {
    let rt = runtime();
    let http = clients(&rt);
    let url = format!("http://{}/x", keepalive_server(rows_json(2000)));
    let req = Request {
        url,
        headers: vec![KeyValue::new("X-A", "1")],
        ..Default::default()
    };
    for (name, vus) in [("loadtest.10_vus", 10), ("loadtest.200_vus", 200)] {
        let stats = Arc::new(Mutex::new(crate::loadtest::Stats::default()));
        let before = rss().0;
        let secs = 8;
        rt.block_on(crate::loadtest::run(
            http.clone(),
            req.clone(),
            vus,
            Duration::from_secs(secs),
            stats.clone(),
        ));
        let s = stats.lock().unwrap();
        assert_eq!(s.error_count(), 0, "{:?}", s.errors);
        report(
            name,
            "8 s, 2 KB answers",
            vec![s.percentile_ms(50.0), s.percentile_ms(99.0)],
            json!({ "per_second": s.count / secs, "rss_before": before.round() }),
        );
    }
}

#[test]
#[ignore = "stress"]
fn stress_send() {
    let rt = runtime();
    let http = clients(&rt);
    for (name, bytes, n) in [
        ("send.2KB", 2 << 10, 500),
        ("send.16MB", 16 << 20, 5),
        ("send.64MB", 64 << 20, 3),
    ] {
        let url = format!("http://{}/x", keepalive_server(rows_json(bytes)));
        let req = Request {
            url,
            ..Default::default()
        };
        let r = measure(name, "one GET", n, || {
            rt.block_on(crate::runner::send(&http, req.clone()))
        });
        println!(
            "{name}: kept {} of the body",
            r.map(|r| r.body.len()).unwrap_or(0)
        );
    }
    let url = format!("http://{}/x", keepalive_server(rows_json(16 << 20)));
    let resp = rt
        .block_on(crate::runner::send(
            &http,
            Request {
                url,
                ..Default::default()
            },
        ))
        .unwrap();
    let mut resp = Some(resp);
    measure("response.into_view", "16 MB JSON", 1, || {
        crate::workbench::response::into_view::<()>(resp.take().unwrap())
            .text
            .len()
    });
}

#[test]
#[ignore = "stress"]
fn stress_mock() {
    let (ws, dir) = big_workspace("mock");
    let rt = runtime();
    let http = clients(&rt);
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    rt.spawn(crate::mock::serve(ws, dir, listener, |_| {}));
    let get = |i: usize| Request {
        url: format!("http://{addr}/v1/tenants/acme/orders/{i}"),
        ..Default::default()
    };
    measure(
        "mock.one_call",
        "5,000 requests with an example each",
        30,
        || {
            assert_eq!(
                rt.block_on(crate::runner::send(&http, get(4)))
                    .unwrap()
                    .status,
                200
            );
        },
    );
    let done = Arc::new(AtomicUsize::new(0));
    let t = Instant::now();
    rt.block_on(async {
        let mut set = tokio::task::JoinSet::new();
        for i in 0..200 {
            let (http, done, req) = (http.clone(), done.clone(), get(i / 4 * 4));
            set.spawn(async move {
                if crate::runner::send(&http, req)
                    .await
                    .is_ok_and(|r| r.status == 200)
                {
                    done.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
        while set.join_next().await.is_some() {}
    });
    report(
        "mock.200_at_once",
        "5,000 requests with an example each",
        vec![t.elapsed().as_secs_f64() * 1000.0],
        json!({ "answered": done.load(Ordering::Relaxed) }),
    );
}

#[test]
#[ignore = "stress"]
fn stress_capture() {
    let rt = runtime();
    let http = clients(&rt);
    let listener = rt
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let changes = Arc::new(AtomicUsize::new(0));
    let seen = changes.clone();
    let flows = crate::capture::Flows::new(move || _ = seen.fetch_add(1, Ordering::Relaxed));
    rt.spawn(crate::capture::serve(
        listener,
        http,
        flows.clone(),
        Default::default(),
    ));
    let proxy = reqwest::Proxy::http(format!("http://{addr}")).unwrap();
    let app = reqwest::Client::builder().proxy(proxy).build().unwrap();
    for (name, bytes, n) in [
        ("capture.http_2KB", 2 << 10, 5000),
        ("capture.http_300KB", 300 << 10, 3000),
    ] {
        let url = format!("http://{}/x", keepalive_server(rows_json(bytes)));
        let t = Instant::now();
        rt.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            for w in 0..10 {
                let (app, url) = (app.clone(), url.clone());
                set.spawn(async move {
                    for i in 0..n / 10 {
                        let r = app.get(format!("{url}?w={w}&i={i}")).send().await.unwrap();
                        assert_eq!(r.status(), 200);
                        r.bytes().await.unwrap();
                    }
                });
            }
            while let Some(r) = set.join_next().await {
                r.unwrap();
            }
        });
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        let kept = flows.with(|f| {
            (
                f.len(),
                f.iter().map(|f| f.response.body.len()).sum::<usize>() >> 20,
            )
        });
        report(
            name,
            &format!("{n} exchanges, 10 at once"),
            vec![ms],
            json!({ "per_exchange_ms": ms / n as f64, "flows": kept.0, "kept_mb": kept.1, "redraws": changes.swap(0, Ordering::Relaxed) }),
        );
    }
    measure("capture.har", "1,000 flows of 256 KB", 1, || {
        crate::capture::save_har(&flows, std::io::sink()).unwrap()
    });
}

#[test]
#[ignore = "stress"]
fn stress_streams() {
    use crate::stream::{Event, Frame};
    use std::io::{Read, Write};
    let rt = runtime();
    let http = clients(&rt);
    let events = 200_000;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.read(&mut [0; 4096]);
            let mut out = std::io::BufWriter::new(s);
            let _ = out.write_all(
                b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
            );
            for i in 0..events {
                let _ = write!(
                    out,
                    "id: {i}\nevent: tick\ndata: {{\"n\": {i}, \"text\": \"{}\"}}\n\n",
                    "z".repeat(100)
                );
            }
        }
    });
    let log = Mutex::new((crate::workbench::log::Log::default(), 0usize));
    let start = Instant::now();
    let emit = |e: Event| {
        let mut log = log.lock().unwrap();
        log.1 += matches!(e, Event::In(_)) as usize;
        log.0.push(start.elapsed(), e);
    };
    let req = Request {
        method: "SSE".into(),
        url: format!("http://{addr}/events"),
        ..Default::default()
    };
    rt.block_on(crate::stream::sse(
        http.http.clone(),
        req,
        &mut String::new(),
        emit,
    ));
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let got = log.lock().unwrap().1;
    assert_eq!(got, events);
    report(
        "stream.sse",
        "200,000 events",
        vec![ms],
        json!({ "per_second": (got as f64 / ms * 1000.0).round() }),
    );

    let mut one = String::from(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: ",
    );
    one.push_str(&"q".repeat(20 << 20));
    one.push_str("\n\n");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let _ = s.read(&mut [0; 4096]);
            let _ = s.write_all(one.as_bytes());
        }
    });
    let req = Request {
        method: "SSE".into(),
        url: format!("http://{addr}/events"),
        ..Default::default()
    };
    measure("stream.sse_one_big_event", "a 20 MB event", 1, || {
        rt.block_on(crate::stream::sse(
            http.http.clone(),
            req.clone(),
            &mut String::new(),
            |_| {},
        ))
    });

    let addr = crate::stream::tests::ws_echo();
    let n = 50_000;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    for i in 0..n {
        tx.send(Frame::Text(format!(
            "{{\"n\": {i}, \"text\": \"{}\"}}",
            "z".repeat(100)
        )))
        .ok();
    }
    let tx = Mutex::new(Some(tx));
    let got = AtomicUsize::new(0);
    let req = Request {
        method: "WS".into(),
        url: format!("ws://{addr}/"),
        ..Default::default()
    };
    let t = Instant::now();
    let ws = http.websocket_for(&req.settings, &req.url).unwrap();
    rt.block_on(crate::stream::websocket(ws, req, &mut rx, |e| {
        if let Event::In(_) = e
            && got.fetch_add(1, Ordering::Relaxed) + 1 == n
        {
            tx.lock().unwrap().take();
        }
    }));
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(got.load(Ordering::Relaxed), n);
    report(
        "stream.websocket_echo",
        "50,000 messages",
        vec![ms],
        json!({ "per_second": (n as f64 / ms * 1000.0).round() }),
    );
}

#[test]
#[ignore = "stress"]
fn stress_log_filter() {
    use crate::stream::Event;
    let mut log = crate::workbench::log::Log::default();
    let mut filter = crate::workbench::log::LogFilter {
        text: "needle".into(),
        ..Default::default()
    };
    measure("log.push", "100,000 events of 1 KB", 1, || {
        for i in 0..100_000 {
            log.push(
                Duration::from_millis(i),
                Event::In(format!("{i} {}", "a".repeat(1000))),
            );
        }
    });
    measure("log.filter_from_scratch", "a full log", 10, || {
        filter.seen = 0;
        filter.update(&log);
    });
}

#[test]
#[ignore = "stress"]
fn stress_switcher() {
    use crate::workbench::switcher;
    let (ws, dir) = big_workspace("switch");
    let nodes = ws.tree();
    let load = "5,000 requests, 220 folders";
    let targets = measure("switcher.targets", load, 10, || {
        switcher::switch_targets(&nodes, &ws.collections(), &[])
    });
    for q in ["order 4999", "zzz", "o"] {
        measure(&format!("switcher.hits {q:?}"), load, 20, || {
            switcher::hits(&targets, &[], q).len()
        });
    }
    measure("sidebar.filtered", load, 20, || {
        switcher::filtered(&nodes, "4999").len()
    });
    let tree = measure("runner.tree_requests", load, 10, || {
        crate::workbench::runner::tree_requests(&nodes, &dir)
    });
    let kept: Vec<(PathBuf, bool)> = tree.iter().rev().map(|(p, _)| (p.clone(), true)).collect();
    measure("runner.run_order", load, 5, || {
        crate::workbench::runner::run_order(&tree, &kept).len()
    });
}

#[test]
#[ignore = "stress"]
fn stress_mcp() {
    let (ws, _) = big_workspace("mcp");
    let call = |id: usize, tool: &str, args: Value| {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": tool, "arguments": args } }).to_string()
    };
    let list = measure("mcp.list_requests", "5,000 requests", 5, || {
        let mut out = Vec::new();
        crate::mcp::serve(
            ws.clone(),
            format!("{}\n", call(1, "list_requests", json!({}))).as_bytes(),
            &mut out,
        )
        .unwrap();
        String::from_utf8(out).unwrap()
    });
    println!("list_requests answers {} bytes", list.len());
    let many: String = (0..200)
        .map(|i| {
            format!(
                "{}\n",
                call(
                    i,
                    "get_request",
                    json!({ "path": "Shop/area0/folder0/Get order 0" })
                )
            )
        })
        .collect();
    let out = measure("mcp.200_get_request", "5,000 requests", 3, || {
        let mut out = Vec::new();
        crate::mcp::serve(ws.clone(), many.as_bytes(), &mut out).unwrap();
        String::from_utf8(out).unwrap()
    });
    println!("get_request: {}", &out[..out.len().min(200)]);
}

#[test]
#[ignore = "stress"]
fn stress_pictures() {
    use crate::workbench::picture;
    let img = image::RgbImage::from_fn(4000, 4000, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x * y) % 256) as u8])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let png = png.into_inner();
    drop(img);
    measure("picture.decode_png", "4000 × 4000", 3, || {
        picture::decode(&png, 2048).unwrap().1
    });
    let mut svg =
        String::from("<svg xmlns='http://www.w3.org/2000/svg' width='1000' height='1000'>");
    for i in 0..20_000 {
        let _ = write!(
            svg,
            "<circle cx='{}' cy='{}' r='5' fill='#{:06x}' opacity='0.5'/>",
            i % 1000,
            i / 20,
            i * 97 % 0xffffff
        );
    }
    svg.push_str("</svg>");
    measure("picture.svg", "20,000 circles", 3, || {
        picture::svg(&svg, 2.0, 2048).unwrap().1
    });
}

#[test]
#[ignore = "stress"]
fn stress_conns() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let open: Vec<_> = (0..2000)
        .map(|_| {
            (
                std::net::TcpStream::connect(addr).unwrap(),
                listener.accept().unwrap(),
            )
        })
        .collect();
    let rows = measure("conns.list", "4,000 sockets open here", 10, || {
        crate::conns::list().map(|c| c.len())
    });
    println!("connections {rows:?} with {} pairs", open.len());
}

#[test]
#[ignore = "stress"]
fn stress_fake_and_auth() {
    measure("fake.values", "1,000 of {{$randomFullName}}", 10, || {
        (0..1000)
            .filter_map(|_| crate::fake::value("$randomFullName"))
            .count()
    });
    let rt = runtime();
    let http = clients(&rt);
    let url = format!("http://{}/x", keepalive_server("{}".into()));
    for (name, auth) in crate::workbench::forms::auth_kinds() {
        if matches!(auth, Auth::OAuth2(_) | Auth::Ntlm(_)) {
            continue;
        }
        let req = Request {
            method: "POST".into(),
            url: url.clone(),
            auth,
            body: Body::Json {
                text: rows_json(1 << 20),
            },
            ..Default::default()
        };
        let mut failed = None;
        measure(&format!("auth {name}"), "1 MB body", 10, || {
            failed = rt.block_on(crate::runner::send(&http, req.clone())).err()
        });
        if let Some(e) = failed {
            println!("auth {name}: {e}");
        }
    }
}
