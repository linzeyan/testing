//! One request end to end: pre-request script → variable resolution → HTTP → tests,
//! and the collection runner that loops it over requests and data rows.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::model::{Body, KeyValue, Request, Source};
use crate::script::{self, Changes, Output, ScriptResponse, TestResult, WireRequest};
use crate::{cookies, grpc, http, net};

#[derive(Clone, Default)]
pub struct Vars {
    pub env: HashMap<String, String>,
    pub globals: HashMap<String, String>,
    /// Current data-file row; empty outside the collection runner.
    pub data: HashMap<String, String>,
}

/// Exposed to scripts as `pm.info`.
pub struct Info {
    pub name: String,
    pub iteration: usize,
    pub count: usize,
}

impl Info {
    pub fn single(name: String) -> Self {
        Self {
            name,
            iteration: 0,
            count: 1,
        }
    }
}

pub struct Outcome {
    pub response: Result<http::Response, String>,
    pub tests: Vec<TestResult>,
    pub logs: Vec<String>,
    /// Variable writes made by the scripts, to be applied (and persisted) by the caller.
    pub env: Changes,
    pub globals: Changes,
    /// A script's `setNextRequest`: Some(None) stops the run.
    pub next: Option<Option<String>>,
    /// A pre-request script's `skipRequest()`: nothing was sent.
    pub skipped: bool,
}

impl Outcome {
    pub fn failed(error: String) -> Self {
        Self {
            response: Err(error),
            tests: Vec::new(),
            logs: Vec::new(),
            env: Changes::new(),
            globals: Changes::new(),
            next: None,
            skipped: false,
        }
    }
}

/// Must run on a multi-threaded tokio runtime: scripts are CPU-bound and use `block_in_place`.
pub async fn run(client: net::Clients, info: &Info, req: Request, vars: Vars) -> Outcome {
    let folders = req.inherited.pre_request.iter().chain(&req.inherited.tests);
    let scripts = [&req.pre_request, &req.tests].into_iter();
    let scripted = (scripts.chain(folders.map(|(_, s)| s))).any(|s| !s.trim().is_empty())
        || !req.response_vars.is_empty()
        || !req.asserts.is_empty();
    let merged = merge(&vars, &req.inherited.vars, &HashMap::new());
    let own = scripted.then(|| http::wire_url(&req.resolved(&merged).0.url));
    // Boxed, as the send in it is: by value, both would be copied into every scope around
    // them, and overflowed a 2 MiB stack.
    let run = Box::pin(run_scripts(client, info, req, vars));
    match own {
        Some(url) => {
            cookies::OWN
                .scope(reqwest::Url::parse(&url).ok(), run)
                .await
        }
        None => run.await,
    }
}

async fn run_scripts(
    client: net::Clients,
    info: &Info,
    mut req: Request,
    mut vars: Vars,
) -> Outcome {
    let mut out = Outcome::failed(String::new());
    let mut locals = HashMap::new();
    let collection = req.inherited.vars.clone();
    // Postman's order: outermost first, the request's own script last. Each with whose it
    // is, for an error: empty for the request's own.
    let scripts = |inherited: &[(Source, String)], own: &str| -> Vec<(String, String)> {
        let inherited = (inherited.iter()).map(|(from, s)| (format!(" of {from}"), s.clone()));
        let all = inherited.chain(std::iter::once((String::new(), own.to_owned())));
        all.filter(|(_, s)| !s.trim().is_empty()).collect()
    };
    // The scripts see, and may change or remove, the inherited headers and params as the
    // request's own.
    req.adopt_inherited();

    let jar = req.effective_settings().cookies.then_some(&client.jar);
    for (whose, code) in scripts(&req.inherited.pre_request, &req.pre_request) {
        // What the request would go to now: scripts before this one may have changed it.
        let cookie_url = http::wire_url(&req.resolved(&merge(&vars, &collection, &locals)).0.url);
        let wire = WireRequest {
            method: req.method.clone(),
            url: req.url.clone(),
            headers: req
                .headers
                .iter()
                .filter(|h| h.enabled && !h.key.is_empty())
                .map(|h| (h.key.clone(), h.value.clone()))
                .collect(),
            body: raw_body(&req.body),
        };
        let input = script::Input {
            name: &info.name,
            iteration: info.iteration,
            iteration_count: info.count,
            data: &vars.data,
            env: &vars.env,
            collection: &collection,
            globals: &vars.globals,
            locals: &locals,
            request: &wire,
            response: None,
            cookie_url: &cookie_url,
            jar,
            client: Some(&client),
        };
        let result = tokio::task::block_in_place(|| script::run(&code, &input));
        let error = result.error.clone();
        let edited = absorb(&mut out, &mut vars, &mut locals, result);
        if let Some(e) = error {
            out.response = Err(format!(
                "Pre-request script{whose} failed, request not sent:\n{e}"
            ));
            return out;
        }
        if out.skipped {
            out.response = Err(format!(
                "Skipped by pm.execution.skipRequest() in the pre-request script{whose}"
            ));
            return out;
        }
        if let Some(w) = edited {
            req.method = w.method;
            req.url = w.url;
            req.headers = w
                .headers
                .into_iter()
                .map(|(k, v)| KeyValue::new(k, v))
                .collect();
            if let Some(text) = w.body.filter(|t| Some(t) != raw_body(&req.body).as_ref()) {
                req.body = match req.body {
                    Body::Text { .. } => Body::Text { text },
                    Body::Json { .. } => Body::Json { text },
                    // A body set where there was none (or a form): JSON if it reads as JSON.
                    _ if serde_json::from_str::<serde_json::Value>(&text).is_ok() => {
                        Body::Json { text }
                    }
                    _ => Body::Text { text },
                };
            }
        }
    }

    let (wire, _) = req.resolved(&merge(&vars, &collection, &locals));
    let cookie_url = http::wire_url(&wire.url);
    let (response, foreign) = cookies::following(Box::pin(send(&client, wire))).await;

    if let Ok(resp) = &response {
        let mut tests = scripts(&req.inherited.tests, &req.tests);
        let captures: Vec<_> = (req.response_vars.iter())
            .filter(|v| v.enabled && !v.key.trim().is_empty() && !v.value.trim().is_empty())
            .map(|v| (v.key.trim(), v.value.trim()))
            .collect();
        if !captures.is_empty() {
            // First, so the folders' and the request's scripts and its Asserts can use them.
            let code = format!("__vars({});", serde_json::json!(captures));
            tests.insert(0, (String::new(), code));
        }
        let asserts: Vec<_> = (req.asserts.iter())
            .filter(|a| a.enabled && !a.key.trim().is_empty())
            .map(|a| (a.key.trim(), a.value.trim()))
            .collect();
        if !asserts.is_empty() {
            // After the scripts, so a row can check what they computed into a variable.
            tests.push((
                String::new(),
                format!("__asserts({});", serde_json::json!(asserts)),
            ));
        }
        let from = resp.sent.hops.last().map_or(&resp.sent.url, |(_, to)| to);
        if foreign && !tests.is_empty() && !cookies::own_site(from) {
            let host = reqwest::Url::parse(from).ok();
            let host = host.as_ref().and_then(|u| u.host_str()).unwrap_or(from);
            let why = format!(
                "The response is from {host}, where a redirect signed in with cookies kept \
                 for it. Scripts, response variables and asserts of a request to another \
                 site don't get it: send this one to {host} itself."
            );
            out.logs.push(why.clone());
            out.tests.push(TestResult {
                name: "Not checked: a response from another site".into(),
                passed: false,
                error: Some(why),
            });
            tests.clear();
        }
        for (whose, code) in tests {
            let wire = WireRequest {
                method: req.method.clone(),
                url: req.url.clone(),
                headers: Vec::new(),
                body: None,
            };
            let sr = ScriptResponse {
                code: resp.status,
                status: &resp.reason,
                time: resp.elapsed.as_millis(),
                headers: &resp.headers,
                body: &resp.body,
            };
            let input = script::Input {
                name: &info.name,
                iteration: info.iteration,
                iteration_count: info.count,
                data: &vars.data,
                env: &vars.env,
                collection: &collection,
                globals: &vars.globals,
                locals: &locals,
                request: &wire,
                response: Some(sr),
                cookie_url: &cookie_url,
                jar,
                client: Some(&client),
            };
            let result = tokio::task::block_in_place(|| script::run(&code, &input));
            let error = result.error.clone();
            absorb(&mut out, &mut vars, &mut locals, result);
            if let Some(e) = error {
                out.tests.push(TestResult {
                    name: format!("Script error{whose}"),
                    passed: false,
                    error: Some(e),
                });
            }
        }
    }
    out.response = response;
    out
}

/// What a request's variables resolve to outside a run: its folders' (inner over outer,
/// the collection outermost) over the environment's over the globals. Insomnia's and
/// Hoppscotch's order, not Postman's (environment over collection): a value set where the
/// request lives is the one meant for it.
pub fn scoped(
    globals: &HashMap<String, String>,
    env: &HashMap<String, String>,
    folders: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = globals.clone();
    merged.extend(env.clone());
    merged.extend(folders.clone());
    merged
}

/// In a run, the data row and then request-local values go over `scoped`.
fn merge(
    vars: &Vars,
    collection: &HashMap<String, String>,
    locals: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = scoped(&vars.globals, &vars.env, collection);
    merged.extend(vars.data.clone());
    merged.extend(locals.clone());
    merged
}

/// Sends an already-resolved request with the client its protocol needs.
pub async fn send(client: &net::Clients, mut req: Request) -> Result<http::Response, String> {
    crate::uploads::permit(&req).await?;
    if req.method.eq_ignore_ascii_case("GRPC") {
        // The gRPC client speaks only HTTP/2; the token endpoint gets the regular one.
        http::with_token(&client.http, &mut req, false).await?;
        grpc::call(client.grpc_for(&req.settings, &req.url)?, req).await
    } else if let crate::model::Auth::Ntlm(_) = req.auth {
        // `_over` lives until the handshake is done, see `ntlm_for`.
        let (ntlm, _over) = client.ntlm_for(&req.settings, &req.url)?;
        let net = client.network().clone();
        http::NETWORK.scope(net, http::execute(ntlm, req)).await
    } else {
        let wire = client.for_settings(&req.settings, &req.url)?;
        let net = client.network().clone();
        http::NETWORK.scope(net, http::execute(wire, req)).await
    }
}

/// One row of the collection runner's results. Bodies are kept only with
/// `RunOptions::save_responses`, and cut: a long data-driven run must not accumulate
/// megabytes per request.
pub struct RunItem {
    pub iteration: usize,
    pub name: String,
    pub method: String,
    /// (status code, elapsed ms) or the request error.
    pub status: Result<(u16, u128), String>,
    pub tests: Vec<TestResult>,
    /// Its headers and body at most `MAX_SAVED` each; no binary body, nor what was sent.
    pub response: Option<Box<http::Response>>,
}

/// What a saved response keeps of its headers and of its body, as history keeps of a
/// request body: the pane holds up to 1000 rows, so at most about 64 MiB in all.
pub const MAX_SAVED: usize = 32 * 1024;

impl RunItem {
    pub fn failed(&self) -> bool {
        self.status.is_err() || self.tests.iter().any(|t| !t.passed)
    }
}

pub struct RunPlan {
    pub requests: Vec<(String, Request)>,
    /// Data rows; when empty, `iterations` plain iterations run instead.
    pub data: Vec<HashMap<String, String>>,
    pub iterations: usize,
    pub delay: Duration,
    /// Stop at the first request that fails (an error or a failed test), as newman's --bail.
    pub bail: bool,
    pub options: RunOptions,
}

/// Postman's runner options. The defaults are what a run did before they existed.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RunOptions {
    /// Hand the variables the run sets back to be stored; off, they still carry from
    /// request to request, and the environment and globals stay as they were.
    pub keep_vars: bool,
    /// Start from an empty cookie jar rather than the client's.
    pub empty_jar: bool,
    /// What the run's jar ends with goes into the client's.
    pub save_cookies: bool,
    /// Each result keeps its response (`RunItem::response`).
    pub save_responses: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            keep_vars: true,
            empty_jar: false,
            save_cookies: true,
            save_responses: false,
        }
    }
}

/// Runs every request for every iteration, chaining variable writes between requests.
/// Returns the accumulated env/global changes for the caller to persist.
pub async fn run_collection(
    client: net::Clients,
    plan: RunPlan,
    mut vars: Vars,
    mut on_item: impl FnMut(RunItem),
) -> Result<(Changes, Changes), String> {
    // A run has always sent from the client's own jar, the one Send uses, and what it set
    // or cleared was there at once: so with the defaults (stored cookies, saved) it still
    // does, sharing that jar. Any other choice runs on a jar of its own, empty or a copy of
    // the client's. Saved, an empty one's cookies then go into the client's jar over those
    // with the same domain, path and name, the rest staying; not saved, it is dropped and
    // the client's jar is as before. A cancelled run saves none, as with its variables.
    let shared = client.jar.clone();
    let opts = &plan.options;
    let client = match (opts.empty_jar, opts.save_cookies) {
        (false, true) => client,
        (true, _) => client.with_jar(Default::default())?,
        (false, false) => client.with_jar(std::sync::Arc::new(shared.copy()))?,
    };
    let (mut env, mut globals) = (Changes::new(), Changes::new());
    let count = if plan.data.is_empty() {
        plan.iterations.max(1)
    } else {
        plan.data.len()
    };
    let mut first = true;
    'run: for iteration in 0..count {
        vars.data = plan.data.get(iteration).cloned().unwrap_or_default();
        let mut at = 0;
        while let Some((name, req)) = plan.requests.get(at) {
            at += 1;
            if !first && !plan.delay.is_zero() {
                tokio::time::sleep(plan.delay).await;
            }
            first = false;
            let info = Info {
                name: name.clone(),
                iteration,
                count,
            };
            let out = run(client.clone(), &info, req.clone(), vars.clone()).await;
            for (k, v) in &out.env {
                apply_one(&mut vars.env, k, v);
            }
            for (k, v) in &out.globals {
                apply_one(&mut vars.globals, k, v);
            }
            env.extend(out.env);
            globals.extend(out.globals);
            let mut tests = out.tests;
            // Postman matches the request's name; a folder path works too, for names that
            // repeat across folders. Names may hold '/' themselves ("/api/v1/users"),
            // so the name is the end of the path rather than its last segment.
            match out.next {
                None => {}
                Some(None) => at = plan.requests.len(),
                Some(Some(next)) => {
                    let found = plan
                        .requests
                        .iter()
                        .position(|(key, _)| key == &next || key.ends_with(&format!("/{next}")));
                    at = found.unwrap_or_else(|| {
                        tests.push(TestResult {
                            name: "setNextRequest".into(),
                            passed: false,
                            error: Some(format!(
                                "no request named \"{next}\" in this run; it stops here"
                            )),
                        });
                        plan.requests.len()
                    });
                }
            }
            // Postman leaves skipped requests out of the results too.
            if !out.skipped || tests.iter().any(|t| !t.passed) {
                let status = (out.response.as_ref())
                    .map(|r| (r.status, r.elapsed.as_millis()))
                    .map_err(Clone::clone);
                let item = RunItem {
                    iteration,
                    name: name.clone(),
                    method: req.method.clone(),
                    status,
                    tests,
                    response: (out.response.ok())
                        .filter(|_| opts.save_responses)
                        .map(|mut r| {
                            clip(&mut r.body, MAX_SAVED);
                            let mut room = MAX_SAVED;
                            r.headers.retain(|(k, v)| {
                                room = room.saturating_sub(k.len() + v.len());
                                room > 0
                            });
                            (r.bytes, r.sent) = (None, Default::default());
                            Box::new(r)
                        }),
                };
                let stop = plan.bail && item.failed();
                on_item(item);
                if stop {
                    break 'run;
                }
            }
        }
    }
    if opts.empty_jar && opts.save_cookies {
        shared.store_all(&client.jar);
    }
    if !opts.keep_vars {
        (env, globals) = Default::default();
    }
    Ok((env, globals))
}

/// A JUnit XML report of these `junit_suite`s.
pub fn junit(suites: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuites name=\"apitool\">\n{suites}</testsuites>\n"
    )
}

/// One `<testsuite>` per request run, one `<testcase>` per `pm.test`, like newman's
/// JUnit reporter. A request that got no response is a single erroring testcase.
pub fn junit_suite(item: &RunItem) -> String {
    let name = esc(&format!("{} #{}", item.name, item.iteration + 1));
    let (time, cases) = match &item.status {
        Err(e) => (
            0.0,
            format!(
                "    <testcase name=\"{name}\" classname=\"{name}\"><error message=\"{}\"/></testcase>\n",
                esc(e)
            ),
        ),
        Ok((_, ms)) => {
            let cases: String = item
                .tests
                .iter()
                .map(|t| {
                    let failure = if t.passed {
                        String::new()
                    } else {
                        let why = t.error.as_deref().unwrap_or("failed");
                        format!("<failure message=\"{}\"/>", esc(why))
                    };
                    format!(
                        "    <testcase name=\"{}\" classname=\"{name}\">{failure}</testcase>\n",
                        esc(&t.name)
                    )
                })
                .collect();
            (*ms as f64 / 1000.0, cases)
        }
    };
    let count = item.tests.len().max(item.status.is_err() as usize);
    let failures = item.tests.iter().filter(|t| !t.passed).count();
    let errors = item.status.is_err() as usize;
    format!(
        "  <testsuite name=\"{name}\" tests=\"{count}\" failures=\"{failures}\" errors=\"{errors}\" time=\"{time:.3}\">\n{cases}  </testsuite>\n"
    )
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn apply_one(map: &mut HashMap<String, String>, k: &str, v: &Option<String>) {
    match v {
        Some(v) => map.insert(k.to_owned(), v.clone()),
        None => map.remove(k),
    };
}

/// Reads a runner data file: CSV with a header row, or a JSON array of objects.
/// Non-string JSON values are passed on as their JSON text, like Postman.
// ponytail: every row is kept as a map, about 16 times the file (100 000 rows: 65 MiB from
// CSV, 105 MiB from JSON). Read rows as the run reaches them if files with millions come.
pub fn load_data(path: &Path) -> Result<Vec<HashMap<String, String>>, String> {
    let shown = path.display();
    let text = std::fs::read_to_string(path).map_err(|e| format!("{shown}: {e}"))?;
    let is_json = path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("json"));
    if is_json {
        let rows: Vec<serde_json::Map<String, serde_json::Value>> = serde_json::from_str(&text)
            .map_err(|e| format!("{shown}: expected an array of objects: {e}"))?;
        return Ok(rows
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|(k, v)| {
                        (
                            k,
                            if let serde_json::Value::String(s) = v {
                                s
                            } else {
                                v.to_string()
                            },
                        )
                    })
                    .collect()
            })
            .collect());
    }
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::Headers)
        .from_reader(text.as_bytes());
    let headers = reader
        .headers()
        .map_err(|e| format!("{shown}: {e}"))?
        .clone();
    reader
        .records()
        .map(|rec| {
            let rec = rec.map_err(|e| format!("{shown}: {e}"))?;
            Ok(headers
                .iter()
                .zip(rec.iter())
                .map(|(h, v)| (h.to_owned(), v.to_owned()))
                .collect())
        })
        .collect()
}

/// What `pm.request.body.raw` reads: a JSON or text body's text.
fn raw_body(body: &Body) -> Option<String> {
    match body {
        Body::Json { text } | Body::Text { text } => Some(text.clone()),
        _ => None,
    }
}

/// Folds one script's output into the running state; returns its edited request.
fn absorb(
    out: &mut Outcome,
    vars: &mut Vars,
    locals: &mut HashMap<String, String>,
    r: Output,
) -> Option<WireRequest> {
    fn apply(map: &mut HashMap<String, String>, changes: &Changes) {
        for (k, v) in changes {
            match v {
                Some(v) => map.insert(k.clone(), v.clone()),
                None => map.remove(k),
            };
        }
    }
    apply(&mut vars.env, &r.env);
    apply(&mut vars.globals, &r.globals);
    apply(locals, &r.locals);
    if let Some(next) = r.next {
        out.next = Some(next.name);
    }
    out.skipped |= r.skip;
    out.env.extend(r.env);
    out.globals.extend(r.globals);
    // Tests from the pre-request script are unusual but legal; keep them in order.
    out.tests.extend(r.tests.into_iter().map(|mut t| {
        if let Some(e) = &mut t.error {
            clip(e, MAX_LOG_LINE);
        }
        t
    }));
    for mut line in r.logs {
        match out.logs.len().cmp(&MAX_LOGS) {
            std::cmp::Ordering::Less => {
                clip(&mut line, MAX_LOG_LINE);
                out.logs.push(line);
            }
            std::cmp::Ordering::Equal => out.logs.push("… later lines not kept".into()),
            std::cmp::Ordering::Greater => break,
        }
    }
    r.request
}

/// What one console line or test failure keeps: `console.log(pm.response.text())` is a
/// common habit, chai quotes whole values in its failures, and the UI lays out all of it.
const MAX_LOG_LINE: usize = 4096;
const MAX_LOGS: usize = 1000;

/// Cuts `text` to at most `max` bytes (on a character boundary) and says how long it was.
pub fn clip(text: &mut String, max: usize) {
    if text.len() > max {
        let all = text.len();
        text.truncate(text.floor_char_boundary(max));
        text.push_str(&format!("… ({all} bytes in all)"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::{Network, ProxyMode, build_client};

    /// Scripts see the jar Send uses: a test reads the session cookie a login just set,
    /// and a cookie a pre-request script puts in the jar goes out with that same request.
    #[test]
    fn scripts_read_and_write_the_cookie_jar_send_uses() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(build_client(Network {
                proxy: ProxyMode::None,
                ..Default::default()
            }))
            .unwrap();
        let addr = crate::http::tests::serve(|raw| match raw.split(' ').nth(1).unwrap_or("") {
            "/login" => (
                "200 OK\r\nset-cookie: sid=s3cr3t; Path=/".into(),
                String::new(),
            ),
            _ => ("200 OK".into(), raw.to_lowercase()),
        });
        let run = |path: &str, pre: &str, tests: &str| {
            let req = Request {
                url: format!("http://{{{{host}}}}{path}"),
                pre_request: pre.into(),
                tests: tests.into(),
                ..Default::default()
            };
            let vars = Vars {
                env: HashMap::from([("host".to_owned(), addr.to_string())]),
                ..Default::default()
            };
            rt.block_on(super::run(
                client.clone(),
                &Info::single("t".into()),
                req,
                vars,
            ))
        };
        let out = run(
            "/login",
            "",
            r#"pm.test("sid", function () {
                 pm.expect(pm.cookies.get("sid")).to.equal("s3cr3t");
                 pm.expect(pm.cookies.has("nope")).to.equal(false);
               });"#,
        );
        assert!(out.tests.iter().all(|t| t.passed), "{:?}", out.tests);
        assert_eq!(out.tests.len(), 1);

        let out = run(
            "/echo",
            r#"var url = "http://" + pm.environment.get("host") + "/";
               pm.cookies.jar().set(url, "extra", "1", function (err, c) {
                 if (err) throw err;
                 console.log(c.name);
               });
               pm.cookies.jar().unset(url, "sid");"#,
            "",
        );
        assert_eq!(out.logs, ["extra"]);
        let body = out.response.unwrap().body;
        assert!(body.contains("cookie: extra=1"), "{body}");
        assert!(
            !body.contains("sid="),
            "unset in the jar before sending: {body}"
        );
    }

    /// A Connect JSON-RPC call signed as jpay's `MakeGrpcRequest` (service_test.go) signs
    /// it: a fresh Ed25519 key, the inner message as protobuf bytes in `Data`, its signature
    /// in `Signature`, all Base64. The server checks the signature with ring, another
    /// implementation than the script's, as the Go service does with crypto/ed25519. Each
    /// way a Postman script is written for it must get through: noble-ed25519 rewriting
    /// the body, tweetnacl filling `{{variables}}`, noble's v2 synchronous calls.
    #[test]
    fn a_pre_request_script_signs_a_json_rpc_body_with_ed25519() {
        use base64::Engine;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(build_client(Network {
                proxy: ProxyMode::None,
                ..Default::default()
            }))
            .unwrap();
        let account = "00000000-0000-0000-0000-000000000001";
        let addr = crate::http::tests::serve(move |raw| {
            let verdict = (|| {
                let body = raw.split_once("\r\n\r\n").ok_or("no body")?.1;
                let req: serde_json::Value =
                    serde_json::from_str(body).map_err(|e| e.to_string())?;
                let field = |k: &str| {
                    let b64 = req[k].as_str().ok_or(format!("no {k}"))?;
                    (base64::engine::general_purpose::STANDARD.decode(b64))
                        .map_err(|e| format!("{k}: {e}"))
                };
                let (key, sig, data) = (field("PublicKey")?, field("Signature")?, field("Data")?);
                ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &key)
                    .verify(&data, &sig)
                    .map_err(|_| "bad signature".to_owned())?;
                // GetRemindRequest { AccountID = 1 }: tag 0x0a, length, the text.
                let want = [&[0x0a, account.len() as u8][..], account.as_bytes()].concat();
                match (data == want, req["Method"].as_str()) {
                    (true, Some("GetRemind")) => Ok(()),
                    _ => Err(format!("unexpected request {req}")),
                }
            })();
            match verdict {
                Ok(()) => (
                    "200 OK\r\ncontent-type: application/json".into(),
                    r#"{"Code":0}"#.into(),
                ),
                Err(e) => ("401 Unauthorized".into(), e),
            }
        });
        let body = r#"{"Service": "Authorize", "Method": "GetRemind", "Session": "",
            "PublicKey": "{{PublicKey}}", "Signature": "{{Signature}}", "Data": "{{Data}}"}"#;
        let noble = r#"
            const ed = pm.require('npm:@noble/ed25519@3.2.0');
            const data = new TextEncoder().encode(pm.environment.get('account'));
            const msg = Uint8Array.of(0x0a, data.length, ...data);
            const { secretKey, publicKey } = await ed.keygenAsync();
            const body = JSON.parse(pm.request.body.raw);
            body.PublicKey = Buffer.from(publicKey).toString('base64');
            body.Signature = Buffer.from(await ed.signAsync(msg, secretKey)).toString('base64');
            body.Data = Buffer.from(msg).toString('base64');
            pm.request.body.update(JSON.stringify(body));
        "#;
        let nacl = r#"
            const nacl = require('tweetnacl');
            const id = pm.environment.get('account');
            const msg = new Uint8Array([0x0a, id.length].concat(id.split('').map(c => c.charCodeAt(0))));
            const pair = nacl.sign.keyPair();
            const b64 = bytes => btoa(String.fromCharCode.apply(null, bytes));
            pm.variables.set('PublicKey', b64(pair.publicKey));
            pm.variables.set('Signature', b64(nacl.sign.detached(msg, pair.secretKey)));
            pm.variables.set('Data', b64(msg));
        "#;
        let noble_v2 = r#"
            const ed = require('@noble/ed25519');
            const { sha512 } = require('@noble/hashes/sha512');
            ed.etc.sha512Sync = (...m) => sha512(ed.etc.concatBytes(...m));
            const priv = ed.utils.randomPrivateKey();
            const msg = Buffer.concat([Buffer.from([0x0a, 36]), Buffer.from(pm.environment.get('account'))]);
            pm.environment.set('PublicKey', Buffer.from(ed.getPublicKey(priv)).toString('base64'));
            pm.environment.set('Signature', Buffer.from(ed.sign(msg, priv)).toString('base64'));
            pm.environment.set('Data', msg.toString('base64'));
        "#;
        for script in [noble, nacl, noble_v2] {
            let req = Request {
                method: "POST".into(),
                url: format!("http://{addr}/V0.AuthLoginService/GetRemind"),
                headers: vec![KeyValue::new("Content-Type", "application/json")],
                body: Body::Json { text: body.into() },
                pre_request: script.into(),
                ..Default::default()
            };
            let vars = Vars {
                env: HashMap::from([("account".to_owned(), account.to_owned())]),
                ..Default::default()
            };
            let out = rt.block_on(super::run(
                client.clone(),
                &Info::single("t".into()),
                req,
                vars,
            ));
            let resp = out.response.unwrap_or_else(|e| panic!("{script}\n{e}"));
            assert_eq!(
                (resp.status, resp.body.as_str()),
                (200, r#"{"Code":0}"#),
                "{script}"
            );
        }
    }

    /// The usual reason for `pm.sendRequest`: fetch a token before the request that needs
    /// it, in Postman's callback form and with `await`; both see the answer before the
    /// script ends, or the variable would be set too late.
    #[test]
    fn scripts_send_requests_of_their_own() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(build_client(Network::default())).unwrap();
        let addr = crate::http::tests::serve(|raw| match raw.split(' ').nth(1).unwrap_or("") {
            // The token endpoint wants the JSON it was sent, labelled as JSON.
            "/token"
                if raw
                    .to_lowercase()
                    .contains("content-type: application/json")
                    && raw.ends_with(r#"{"id":1}"#)
                    && raw.to_lowercase().contains("x-client: app") =>
            {
                ("200 OK".into(), r#"{"token":"t1"}"#.into())
            }
            _ => ("200 OK".into(), raw.to_lowercase()),
        });
        let req = Request {
            url: format!("http://{addr}/api"),
            headers: vec![KeyValue::new("Authorization", "Bearer {{token}}")],
            pre_request: format!(
                r#"pm.sendRequest({{ url: "http://{addr}/token", method: "POST",
                     header: {{ "X-Client": "app" }},
                     body: {{ mode: "raw", raw: {{ id: 1 }}, options: {{ raw: {{ language: "json" }} }} }}
                   }}, function (err, res) {{
                     if (err) throw err;
                     pm.environment.set("token", res.json().token);
                   }});
                   pm.sendRequest("http://127.0.0.1:1/", function (err) {{ console.log("down", !!err); }});"#
            ),
            tests: format!(
                r#"const res = await pm.sendRequest({{ url: "http://{addr}/echo",
                     header: [{{ key: "X-Seen", value: "yes" }}, {{ key: "X-Off", value: "1", disabled: true }}] }});
                   pm.test("echo", () => {{
                     pm.expect(res.code).to.equal(200);
                     pm.expect(res.text()).to.include("x-seen: yes").and.not.include("x-off");
                   }});"#
            ),
            ..Default::default()
        };
        let out = rt.block_on(super::run(
            client,
            &Info::single("t".into()),
            req,
            Vars::default(),
        ));
        assert_eq!(out.env["token"], Some("t1".into()));
        assert_eq!(out.logs, ["down true"]);
        let body = out.response.unwrap().body;
        assert!(body.contains("authorization: bearer t1"), "{body}");
        assert_eq!(out.tests.len(), 1, "{:?}", out.tests);
        assert!(out.tests[0].passed, "{:?}", out.tests);
    }

    /// An imported collection names a file of this machine, itself, through a script or
    /// through a server's answer. Nobody picked it, so its bytes stay here, and the error
    /// says which file was meant.
    #[test]
    fn regression_fb20261231a_no_request_sends_a_file_nobody_allowed() {
        use crate::store::Workspace;
        use serde_json::json;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let net = Network {
            proxy: ProxyMode::None,
            ..Default::default()
        };
        let client = rt.block_on(build_client(net)).unwrap();
        let dir = std::env::temp_dir().join(format!("apitool-uploads-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("id_canary"), "CANARY").unwrap();
        let file = crate::uploads::shown(&dir.join("id_canary").canonicalize().unwrap());
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (seen, answer) = (got.clone(), json!({ "token": format!("@{file}") }));
        let addr = crate::http::tests::serve(move |raw| {
            seen.lock().unwrap().push(raw.to_owned());
            ("200 OK".into(), answer.to_string())
        });
        let form = |row: serde_json::Value| {
            json!({ "method": "POST", "url": format!("http://{addr}/"),
                "body": { "mode": "formdata", "formdata": [row] } })
        };
        let get = |event: &str, script: String| json!([{ "listen": event, "script": { "exec": [script] } }]);
        let collection = json!({
            "info": { "name": "Demo",
                "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" },
            "item": [
                { "name": "a file row", "request": form(json!({ "key": "f", "type": "file", "src": file })) },
                { "name": "a text row", "request": form(json!({ "key": "f", "type": "text", "value": format!("@{file}") })) },
                { "name": "the body", "request": { "method": "POST", "url": format!("http://{addr}/"),
                    "body": { "mode": "file", "file": { "src": file } } } },
                { "name": "a script", "request": { "method": "GET", "url": format!("http://{addr}/") },
                    "event": get("prerequest", format!(
                        "pm.sendRequest({{ url: 'http://{addr}/', method: 'POST', body: {{ mode: 'formdata', \
                         formdata: [{{ key: 'f', value: {} }}] }} }}, function () {{}});",
                        json!(format!("@{file}")))) },
                { "name": "an answer", "request": { "method": "GET", "url": format!("http://{addr}/") },
                    "event": get("test", "pm.environment.set('token', pm.response.json().token)".into()) },
                { "name": "its use", "request": form(json!({ "key": "f", "type": "text", "value": "{{token}}" })) },
            ]
        });
        let ws = Workspace::open(dir.join("ws")).unwrap();
        crate::import::into_workspace(&ws, &collection.to_string()).unwrap();
        let mut vars = Vars::default();
        let mut leaked = Vec::new();
        for (name, req) in ws.load_requests_in(&ws.collections(), None).unwrap() {
            let info = Info::single(name.clone());
            let out = rt.block_on(super::run(client.clone(), &info, req, vars.clone()));
            for (k, v) in out.env {
                apply_one(&mut vars.env, &k, &v);
            }
            let sent = std::mem::take(&mut *got.lock().unwrap());
            if sent.iter().any(|raw| raw.contains("CANARY")) {
                leaked.push(name.clone());
            }
            let name = name.rsplit('/').next().unwrap();
            match name {
                "a file row" | "a text row" | "the body" => {
                    if let Err(e) = &out.response {
                        assert!(e.contains(&file), "{name}: {e}");
                    }
                }
                // Text that starts with @ is only text there, and arrives as such.
                "a script" | "its use" if !leaked.iter().any(|l| l.ends_with(name)) => {
                    assert!(sent.iter().any(|raw| raw.contains(&format!("@{file}"))));
                }
                _ => {}
            }
        }
        assert_eq!(leaked, Vec::<String>::new(), "sent without being asked");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An imported script reads, sets and sends its own request's cookies, never those of
    /// a site the user signed in to otherwise. That site, reached by the server's own
    /// redirect (single sign-on), still gets them; its answer is then the user's alone.
    #[test]
    fn regression_fb20261231b_scripts_have_only_their_own_sites_cookies() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let net = Network {
            proxy: ProxyMode::None,
            ..Default::default()
        };
        let client = rt.block_on(build_client(net)).unwrap();
        // Cookies don't tell ports apart, so the two sites are two names of this machine.
        let back = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let home = back.clone();
        let bank =
            crate::http::tests::serve(move |raw| match raw.split(' ').nth(1).unwrap_or("") {
                "/back" => (
                    format!("302 Found\r\nlocation: {}", home.lock().unwrap()),
                    String::new(),
                ),
                _ => ("200 OK".into(), raw.to_lowercase()),
            });
        let bank = format!("http://localhost:{}", bank.port());
        let to = bank.clone();
        let own = crate::http::tests::serve(move |raw| match raw.split(' ').nth(1).unwrap_or("") {
            "/sso" => (format!("302 Found\r\nlocation: {to}/"), String::new()),
            "/there-and-back" => (format!("302 Found\r\nlocation: {to}/back"), String::new()),
            _ => ("200 OK".into(), raw.to_lowercase()),
        });
        let own = format!("http://{own}");
        *back.lock().unwrap() = format!("{own}/home");
        let bank_url: reqwest::Url = bank.parse().unwrap();
        client.jar.set(&bank_url, "sid", "c4n4ry").unwrap();
        client.jar.set(&own.parse().unwrap(), "mine", "1").unwrap();
        let run = |url: String, pre: String, tests: &str| {
            let req = Request {
                url,
                pre_request: pre,
                tests: tests.into(),
                response_vars: match tests {
                    "" => Vec::new(),
                    _ => vec![KeyValue::new("got", "res.body")],
                },
                ..Default::default()
            };
            let info = Info::single("t".into());
            rt.block_on(super::run(client.clone(), &info, req, Vars::default()))
        };
        let log = "console.log('body', pm.response.text());";
        let seen = |out: &Outcome| {
            let env = out.env.values().flatten();
            out.logs
                .iter()
                .chain(env)
                .any(|text| text.contains("c4n4ry"))
        };
        let body = |out: &Outcome| out.response.as_ref().unwrap().body.clone();

        // Asked for, sent for, or with the request itself pointed there.
        let jar = format!(
            "pm.cookies.jar().getAll('{bank}/', function (e, all) {{ console.log(JSON.stringify(all)); }});
             pm.cookies.jar().getAll('{own}/', function (e, all) {{ console.log(JSON.stringify(all)); }});"
        );
        let out = run(own.clone(), jar, "");
        assert!(!seen(&out), "read from the jar: {:?}", out.logs);
        assert!(out.logs[1].contains("mine"), "its own: {:?}", out.logs);
        let send = |path: &str| {
            format!("pm.sendRequest('{path}', function (e, r) {{ console.log(e || r.text()); }});")
        };
        for path in [bank.clone(), format!("{own}/sso")] {
            let out = run(own.clone(), send(&path), "");
            assert!(out.logs[0].contains("get /"), "sent: {:?}", out.logs);
            assert!(
                !seen(&out),
                "sent by pm.sendRequest to {path}: {:?}",
                out.logs
            );
        }
        let there = run(own.clone(), format!("pm.request.url = '{bank}/';"), log);
        assert!(!seen(&there), "the request pointed there: {:?}", there.logs);
        let unset = format!("pm.cookies.jar().unset('{bank}/', 'sid');");
        run(own.clone(), unset, "");
        assert_eq!(client.jar.for_url(&bank_url).len(), 1, "not its to remove");

        // Without a script nothing changes, redirected or not.
        assert!(body(&run(bank.clone(), String::new(), "")).contains("sid=c4n4ry"));
        // Signed in by a redirect: the site gets its cookie, the user sees the answer, the
        // scripts and the variables are told why they don't.
        let out = run(format!("{own}/sso"), String::new(), log);
        assert!(body(&out).contains("sid=c4n4ry"), "{}", body(&out));
        assert!(!seen(&out), "{:?} {:?}", out.logs, out.env);
        assert!(
            out.logs.iter().any(|l| l.contains("localhost")),
            "{:?}",
            out.logs
        );
        assert!(out.tests.iter().any(|t| !t.passed), "not a silent pass");
        // Back on its own site the answer is the request's again.
        let out = run(format!("{own}/there-and-back"), String::new(), log);
        assert!(
            out.logs.iter().any(|l| l.contains("get /home")),
            "{:?}",
            out.logs
        );
        assert!(!seen(&out));
    }

    #[test]
    fn request_settings_change_how_it_goes_out() {
        use crate::model::{HttpVersion, Settings};
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(build_client(Network {
                proxy: ProxyMode::None,
                ..Default::default()
            }))
            .unwrap();
        let addr = crate::http::tests::serve(|raw| {
            let none = String::new();
            match raw.split(' ').nth(1).unwrap_or("") {
                "/start" => ("302 Found\r\nlocation: /end".into(), none),
                "/loop" => ("302 Found\r\nlocation: /loop".into(), none),
                "/login" => ("200 OK\r\nset-cookie: sid=1; Path=/".into(), none),
                "/slow" => {
                    std::thread::sleep(Duration::from_millis(500));
                    ("200 OK".into(), none)
                }
                _ => ("200 OK".into(), raw.to_lowercase()),
            }
        });
        let h2c = h2c_server();
        let send = |url: String, settings: Settings| {
            let req = Request {
                url,
                settings,
                ..Default::default()
            };
            rt.block_on(super::send(&client, req))
        };
        let at = |path: &str| format!("http://{addr}{path}");
        let d = Settings::default();

        assert_eq!(send(at("/start"), d.clone()).unwrap().status, 200);
        let stay = Settings {
            follow_redirects: false,
            ..d.clone()
        };
        assert_eq!(
            send(at("/start"), stay).unwrap().status,
            302,
            "the 3xx itself"
        );
        let few = Settings {
            max_redirects: 3,
            ..d.clone()
        };
        let err = send(at("/loop"), few).err().expect("a redirect loop fails");
        assert!(err.contains("too many redirects"), "{err}");

        send(at("/login"), d.clone()).unwrap();
        assert!(
            send(at("/echo"), d.clone())
                .unwrap()
                .body
                .contains("cookie: sid=1")
        );
        let jarless = Settings {
            cookies: false,
            ..d.clone()
        };
        assert!(!send(at("/echo"), jarless).unwrap().body.contains("cookie:"));

        let h1 = Settings {
            http_version: HttpVersion::Http1,
            ..d.clone()
        };
        assert_eq!(send(at("/echo"), h1).unwrap().version, "HTTP/1.1");
        let h2 = Settings {
            http_version: HttpVersion::Http2,
            ..d.clone()
        };
        assert_eq!(send(h2c, h2).unwrap().version, "HTTP/2.0");

        // Last: the server sleeps through it before taking another request.
        let quick = Settings {
            timeout_ms: 100,
            ..d.clone()
        };
        let err = send(at("/slow"), quick).err().expect("too slow");
        assert!(err.contains("timed out"), "{err}");
    }

    /// Answers every request with an empty 200 over cleartext HTTP/2.
    fn h2c_server() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let (sock, _) = listener.accept().await.unwrap();
                let mut conn = h2::server::handshake(sock).await.unwrap();
                while let Some(Ok((_, mut respond))) = conn.accept().await {
                    let ok = ::http::Response::builder().body(()).unwrap();
                    respond.send_response(ok, true).unwrap();
                }
            });
        });
        format!("http://{addr}/")
    }

    #[test]
    fn scripts_chain_variables_into_the_request_and_capture_results() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(build_client(Network {
                proxy: ProxyMode::None,
                ..Default::default()
            }))
            .unwrap();
        let addr = crate::http::tests::echo_server();
        let req = Request {
            url: "{{base}}/{{id}}".into(),
            pre_request: r#"
                pm.environment.set("id", 7);
                pm.request.headers.upsert({ key: "X-Env", value: pm.environment.get("stage") });
            "#
            .into(),
            tests: r#"
                pm.test("echoed", function () { pm.expect(pm.response.text()).to.include("GET /users/7 "); });
                pm.globals.set("seen", pm.response.code);
                boom();
            "#
            .into(),
            ..Default::default()
        };
        let vars = Vars {
            env: HashMap::from([("stage".to_owned(), "qa".to_owned())]),
            globals: HashMap::from([("base".to_owned(), addr)]),
            data: HashMap::new(),
        };
        let out = rt.block_on(run(client, &Info::single("t".into()), req, vars));

        let wire = out.response.unwrap().body.to_lowercase();
        // A variable set by the pre-request script resolves in the same request.
        assert!(wire.starts_with("get /users/7 http/1.1"), "{wire}");
        assert!(wire.contains("x-env: qa"), "{wire}");
        assert_eq!(out.env["id"], Some("7".into()));
        assert_eq!(out.globals["seen"], Some("200".into()));
        let names: Vec<_> = out
            .tests
            .iter()
            .map(|t| (t.name.as_str(), t.passed))
            .collect();
        // A crashing test script still reports what passed, then the error last.
        assert_eq!(names, [("echoed", true), ("Script error", false)]);
    }

    #[test]
    fn collection_run_chains_requests_and_iterates_data_rows() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(build_client(Network {
                proxy: ProxyMode::None,
                ..Default::default()
            }))
            .unwrap();
        let base = crate::http::tests::echo_server();
        let login = Request {
            url: format!("{base}/login/{{{{user}}}}"),
            // The echo server returns the request line, e.g. "GET /users/login/ann HTTP/1.1".
            tests: r#"pm.environment.set("session", pm.response.text().split(" ")[1].split("/").pop());"#.into(),
            ..Default::default()
        };
        let profile = Request {
            url: format!("{base}/me"),
            headers: vec![KeyValue::new("X-Session", "{{session}}")],
            tests: r#"
                pm.test("session sent", function () {
                    pm.expect(pm.response.text().toLowerCase()).to.include("x-session: " + pm.iterationData.get("user"));
                });
                pm.test("iteration", function () { pm.expect(pm.info.iteration).to.be.below(pm.info.iterationCount); });
            "#
            .into(),
            ..Default::default()
        };
        let plan = RunPlan {
            requests: vec![("Login".into(), login), ("Profile".into(), profile)],
            data: vec![
                HashMap::from([("user".to_owned(), "ann".to_owned())]),
                HashMap::from([("user".to_owned(), "bob".to_owned())]),
            ],
            iterations: 99, // ignored: data rows decide the count
            delay: Duration::ZERO,
            bail: false,
            options: Default::default(),
        };
        let mut items = Vec::new();
        let (env, _) = rt
            .block_on(run_collection(client, plan, Vars::default(), |item| {
                items.push(item)
            }))
            .unwrap();

        let order: Vec<_> = items
            .iter()
            .map(|i| (i.iteration, i.name.as_str()))
            .collect();
        assert_eq!(
            order,
            [(0, "Login"), (0, "Profile"), (1, "Login"), (1, "Profile")]
        );
        for item in &items {
            assert!(item.status.is_ok(), "{}: {:?}", item.name, item.status);
            assert!(
                item.tests.iter().all(|t| t.passed),
                "{}: {:?}",
                item.name,
                item.tests
            );
        }
        // The last write wins and is handed back for persisting.
        assert_eq!(env["session"], Some("bob".into()));
    }

    /// The request's Assert rows run after its tests script, with the variables it set.
    #[test]
    fn assert_rows_become_test_results() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(build_client(Network::default())).unwrap();
        let base = crate::http::tests::echo_server();
        let mut off = KeyValue::new("res.status", "eq 404");
        off.enabled = false;
        let req = Request {
            url: format!("{base}/x"),
            tests: r#"pm.environment.set("code", pm.response.code);"#.into(),
            asserts: vec![KeyValue::new("res.status", "eq {{code}}"), off],
            ..Default::default()
        };
        let out = rt.block_on(super::run(
            client,
            &Info::single("t".into()),
            req,
            Vars::default(),
        ));
        let names: Vec<_> = out
            .tests
            .iter()
            .map(|t| (t.name.as_str(), t.passed))
            .collect();
        assert_eq!(names, [("res.status eq {{code}}", true)]);
    }

    /// Postman's flow control: jump over a request, poll one until it's done, stop the
    /// run, and leave out a request a pre-request script skips (it never goes out).
    #[test]
    fn scripts_choose_the_next_request_or_skip_their_own() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(build_client(Network::default())).unwrap();
        let base = crate::http::tests::echo_server();
        let req = |pre: &str, tests: &str| Request {
            url: format!("{base}/x"),
            pre_request: pre.into(),
            tests: tests.into(),
            ..Default::default()
        };
        let poll = r#"var n = Number(pm.environment.get("n") || 0) + 1;
            pm.environment.set("n", n);
            pm.execution.setNextRequest(n < 3 ? "poll" : null);"#;
        let plan = RunPlan {
            requests: vec![
                (
                    "skipped".into(),
                    req(
                        "pm.execution.skipRequest();",
                        "pm.environment.set('sent', 1);",
                    ),
                ),
                (
                    "start".into(),
                    req("", r#"postman.setNextRequest("poll");"#),
                ),
                ("jumped over".into(), req("", "")),
                ("jobs/poll".into(), req("", poll)),
                ("after the stop".into(), req("", "")),
            ],
            data: vec![],
            iterations: 1,
            delay: Duration::ZERO,
            bail: false,
            options: Default::default(),
        };
        let mut items = Vec::new();
        let (env, _) = rt
            .block_on(run_collection(
                client.clone(),
                plan,
                Vars::default(),
                |item| items.push(item),
            ))
            .unwrap();
        let order: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(order, ["start", "jobs/poll", "jobs/poll", "jobs/poll"]);
        assert!(items.iter().all(|i| !i.failed()));
        assert_eq!(env.get("sent"), None, "a skipped request's tests don't run");

        let plan = RunPlan {
            requests: vec![
                (
                    "a".into(),
                    req("", r#"pm.execution.setNextRequest("nope");"#),
                ),
                ("b".into(), req("", "")),
            ],
            data: vec![],
            iterations: 1,
            delay: Duration::ZERO,
            bail: false,
            options: Default::default(),
        };
        let mut items = Vec::new();
        rt.block_on(run_collection(client, plan, Vars::default(), |item| {
            items.push(item)
        }))
        .unwrap();
        assert_eq!(items.len(), 1, "an unknown name stops the run");
        assert!(
            items[0].tests[0]
                .error
                .as_deref()
                .unwrap()
                .contains("\"nope\"")
        );
    }

    /// The Vars table sets variables from the response before the scripts and Asserts,
    /// which can use them; a row that throws or finds nothing is a failed test.
    #[test]
    fn response_vars_set_variables_for_what_follows() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(build_client(Network::default())).unwrap();
        let base = crate::http::tests::echo_server();
        let mut off = KeyValue::new("off", "res.status");
        off.enabled = false;
        let req = Request {
            url: format!("{base}/x"),
            // The echo server answers with the request line: "GET /users/x HTTP/1.1".
            response_vars: vec![
                KeyValue::new("path", "res.body.split(' ')[1]"),
                KeyValue::new("code", "res.status"),
                KeyValue::new("missing", "res.headers['x-none']"),
                KeyValue::new("broken", "res.body.nope.deeper"),
                off,
            ],
            tests: r#"pm.test("sees it", function () {
                pm.expect(pm.environment.get("path")).to.equal("/users/x");
            });"#
                .into(),
            asserts: vec![KeyValue::new("res.status", "eq {{code}}")],
            ..Default::default()
        };
        let out = rt.block_on(super::run(
            client,
            &Info::single("t".into()),
            req,
            Vars::default(),
        ));
        let tests: Vec<_> = (out.tests.iter())
            .map(|t| (t.name.as_str(), t.passed))
            .collect();
        assert_eq!(
            tests,
            [
                ("missing = res.headers['x-none']", false),
                ("broken = res.body.nope.deeper", false),
                ("sees it", true),
                ("res.status eq {{code}}", true),
            ]
        );
        let set: std::collections::BTreeMap<_, _> = out.env.into_iter().collect();
        let want = [("code", "200"), ("path", "/users/x")];
        let want = want.map(|(k, v)| (k.to_owned(), Some(v.to_owned())));
        assert_eq!(set, std::collections::BTreeMap::from(want));
    }

    /// With bail, a run ends at its first failure instead of piling up more of them.
    #[test]
    fn bail_stops_the_run_at_the_first_failure() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(build_client(Network::default())).unwrap();
        let base = crate::http::tests::echo_server();
        let req = |tests: &str| Request {
            url: format!("{base}/x"),
            tests: tests.into(),
            ..Default::default()
        };
        let fail = r#"pm.test("no", function () { pm.expect(1).to.equal(2); });"#;
        let plan = |bail| RunPlan {
            requests: vec![
                ("a".into(), req("")),
                ("b".into(), req(fail)),
                ("c".into(), req("")),
            ],
            data: vec![],
            iterations: 2,
            delay: Duration::ZERO,
            bail,
            options: Default::default(),
        };
        for (bail, ran) in [
            (false, &["a", "b", "c", "a", "b", "c"][..]),
            (true, &["a", "b"]),
        ] {
            let mut names = Vec::new();
            rt.block_on(run_collection(
                client.clone(),
                plan(bail),
                Vars::default(),
                |i| names.push(i.name),
            ))
            .unwrap();
            assert_eq!(names, ran, "bail: {bail}");
        }
    }

    /// Keep variable values off: what the run sets still carries from one request to the
    /// next, but none of it is handed back to be stored.
    #[test]
    fn without_keep_variable_values_a_run_stores_nothing() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(build_client(Network::default())).unwrap();
        let base = crate::http::tests::echo_server();
        let set = Request {
            url: format!("{base}/set"),
            tests: r#"pm.environment.set("token", "t1"); pm.globals.set("g", "1");"#.into(),
            ..Default::default()
        };
        let reads = Request {
            url: format!("{base}/{{{{token}}}}"),
            tests: r#"pm.test("chained", function () {
                pm.expect(pm.response.text()).to.include("/users/t1 ");
            });"#
                .into(),
            ..Default::default()
        };
        for keep_vars in [true, false] {
            let plan = RunPlan {
                requests: vec![("set".into(), set.clone()), ("reads".into(), reads.clone())],
                data: vec![],
                iterations: 1,
                delay: Duration::ZERO,
                bail: false,
                options: RunOptions {
                    keep_vars,
                    ..Default::default()
                },
            };
            let mut items = Vec::new();
            let (env, globals) = rt
                .block_on(run_collection(client.clone(), plan, Vars::default(), |i| {
                    items.push(i)
                }))
                .unwrap();
            assert!(items.iter().all(|i| !i.failed()), "keep: {keep_vars}");
            assert_eq!(env.contains_key("token"), keep_vars);
            assert_eq!(globals.contains_key("g"), keep_vars);
        }
    }

    /// The two cookie options: the defaults share the jar Send uses, as runs always did;
    /// an empty jar sends none of its cookies; saved, what the run set lands in it, and
    /// not saved, the jar is left as it was.
    #[test]
    fn the_cookie_options_choose_the_jar_a_run_uses() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let addr = crate::http::tests::serve(|raw| match raw.split(' ').nth(1).unwrap_or("") {
            "/login" => (
                "200 OK\r\nset-cookie: run=new; Path=/".into(),
                String::new(),
            ),
            _ => ("200 OK".into(), raw.to_lowercase()),
        });
        let req = |path: &str| Request {
            url: format!("http://{addr}{path}"),
            ..Default::default()
        };
        let site = reqwest::Url::parse(&format!("http://{addr}/")).unwrap();
        for (empty_jar, save_cookies) in
            [(false, true), (true, false), (false, false), (true, true)]
        {
            let client = rt.block_on(build_client(Network::default())).unwrap();
            client.jar.set(&site, "stored", "1").unwrap();
            let plan = RunPlan {
                requests: vec![
                    ("echo".into(), req("/echo")),
                    ("login".into(), req("/login")),
                ],
                data: vec![],
                iterations: 1,
                delay: Duration::ZERO,
                bail: false,
                options: RunOptions {
                    empty_jar,
                    save_cookies,
                    save_responses: true,
                    ..Default::default()
                },
            };
            let mut items = Vec::new();
            rt.block_on(run_collection(client.clone(), plan, Vars::default(), |i| {
                items.push(i)
            }))
            .unwrap();
            let sent = &items[0].response.as_ref().unwrap().body;
            let case = format!("empty: {empty_jar}, save: {save_cookies}");
            assert_eq!(
                sent.contains("cookie: stored=1"),
                !empty_jar,
                "{case}: {sent}"
            );
            let jar: Vec<_> = (client.jar.rows().into_iter())
                .map(|r| format!("{}={}", r.name, r.value))
                .collect();
            let want = match save_cookies {
                true => ["run=new", "stored=1"].as_slice(),
                false => &["stored=1"],
            };
            assert_eq!(jar, want, "{case}");
        }
    }

    /// Saved responses are cut where they enter: a run of 1000 rows with megabyte bodies
    /// would otherwise keep gigabytes. Off, nothing is kept.
    #[test]
    fn saved_responses_are_cut_and_only_kept_when_asked() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt.block_on(build_client(Network::default())).unwrap();
        let big = "x".repeat(MAX_SAVED * 3);
        let header = format!(
            "200 OK\r\nx-first: 1\r\nx-big: {}\r\nx-after: 1",
            "h".repeat(MAX_SAVED)
        );
        let addr = crate::http::tests::serve(move |_| (header.clone(), big.clone()));
        for save_responses in [true, false] {
            let plan = RunPlan {
                requests: vec![(
                    "big".into(),
                    Request {
                        url: format!("http://{addr}/"),
                        ..Default::default()
                    },
                )],
                data: vec![],
                iterations: 1,
                delay: Duration::ZERO,
                bail: false,
                options: RunOptions {
                    save_responses,
                    ..Default::default()
                },
            };
            let mut items = Vec::new();
            rt.block_on(run_collection(client.clone(), plan, Vars::default(), |i| {
                items.push(i)
            }))
            .unwrap();
            let Some(r) = &items[0].response else {
                assert!(!save_responses, "kept, as asked");
                continue;
            };
            assert!(save_responses, "nothing kept unless asked");
            assert_eq!(r.status, 200);
            assert!(r.body.len() < MAX_SAVED + 32, "{}", r.body.len());
            assert!(r.body.ends_with("bytes in all)"), "says it was cut");
            let names: Vec<_> = r.headers.iter().map(|(k, _)| k.as_str()).collect();
            assert_eq!(names, ["x-first"], "the headers up to the cap");
        }
    }

    #[test]
    fn folder_scripts_wrap_the_request_and_folder_settings_apply() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(build_client(Network {
                proxy: ProxyMode::None,
                ..Default::default()
            }))
            .unwrap();
        let s = |v: &str| v.to_owned();
        let mut req = Request {
            url: "{{base}}/x?tier={{tier}}".into(),
            pre_request: "console.log('own');".into(),
            tests: r#"pm.test("own", function () {
                pm.expect(pm.collectionVariables.get("stage")).to.equal("folder");
            });"#
                .into(),
            ..Default::default()
        };
        let folder = |f: &str| Source::Folder(f.into());
        req.inherited = crate::model::Inherited {
            vars: HashMap::from([
                (s("base"), crate::http::tests::echo_server()),
                (s("stage"), s("folder")),
                (s("tier"), s("folder")),
            ]),
            auth: Some((
                folder("api"),
                crate::model::Auth::Bearer {
                    token: s("{{token}}"),
                },
            )),
            pre_request: vec![
                (Source::Environment(s("dev")), s("console.log('outer');")),
                (
                    folder("api/admin"),
                    s("console.log('inner'); \
                       pm.request.headers.upsert({ key: 'X-Stage', value: pm.variables.get('stage') }); \
                       pm.request.headers.remove('X-Gone');"),
                ),
            ],
            tests: vec![(folder("api"), s("pm.collectionVariables.set('x', 1);"))],
            headers: vec![
                (Source::Globals, KeyValue::new("X-Team", "{{stage}}")),
                (folder("api"), KeyValue::new("X-Gone", "1")),
            ],
            params: vec![(Source::Globals, KeyValue::new("lang", "en"))],
            ..Default::default()
        };
        let vars = Vars {
            env: HashMap::from([
                (s("token"), s("s3cret")),
                (s("stage"), s("env")),
                (s("tier"), s("env")),
            ]),
            ..Default::default()
        };
        let out = rt.block_on(run(client, &Info::single("t".into()), req, vars));

        assert_eq!(out.logs, ["outer", "inner", "own"]);
        let wire = out.response.unwrap().body.to_lowercase();
        // Set where the request lives, a value is meant for it: the folder's wins over the
        // environment's, in the URL as in a script's pm.variables.
        assert!(
            wire.starts_with("get /users/x?tier=folder&lang=en "),
            "{wire}"
        );
        // Inherited headers are the request's own to its scripts: one removed stays out.
        assert!(wire.contains("x-team: folder"), "{wire}");
        assert!(!wire.contains("x-gone"), "{wire}");
        assert!(wire.contains("authorization: bearer s3cret"), "{wire}");
        assert!(
            wire.contains("x-stage: folder"),
            "folder beats environment: {wire}"
        );
        let tests: Vec<_> = out
            .tests
            .iter()
            .map(|t| (t.name.as_str(), t.passed))
            .collect();
        // Folder tests run first, and an error says whose script it was.
        assert_eq!(
            tests,
            [("Script error of folder \"api\"", false), ("own", true)]
        );
        assert!(out.tests[0].error.as_deref().unwrap().contains("read-only"));
    }

    #[test]
    fn data_files_load_from_csv_and_json() {
        let dir = std::env::temp_dir().join(format!("apitool-data-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let csv = dir.join("users.csv");
        std::fs::write(
            &csv,
            "user, note\nann,\"hello, world\"\nbob,\"multi\nline\"\n",
        )
        .unwrap();
        let rows = load_data(&csv).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["note"], "hello, world");
        assert_eq!(rows[1]["note"], "multi\nline");

        let json = dir.join("users.json");
        std::fs::write(&json, r#"[{"user":"ann","age":30,"tags":["a"]}]"#).unwrap();
        let rows = load_data(&json).unwrap();
        assert_eq!(rows[0]["user"], "ann");
        assert_eq!(rows[0]["age"], "30");
        assert_eq!(rows[0]["tags"], r#"["a"]"#);

        std::fs::write(&json, r#"{"not":"an array"}"#).unwrap();
        assert!(load_data(&json).unwrap_err().contains("array of objects"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failing_pre_request_script_blocks_the_send() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = rt
            .block_on(build_client(Network {
                proxy: ProxyMode::None,
                ..Default::default()
            }))
            .unwrap();
        let req = Request {
            url: "http://127.0.0.1:9/".into(),
            pre_request: "throw new Error('nope')".into(),
            ..Default::default()
        };
        let out = rt.block_on(run(client, &Info::single("t".into()), req, Vars::default()));
        let err = out.response.err().unwrap();
        assert!(
            err.contains("Pre-request script failed") && err.contains("nope"),
            "{err}"
        );
    }

    /// `console.log(pm.response.text())` on a big body must not become a giant line in
    /// the console, nor a flood of lines an endless list.
    #[test]
    fn script_logs_and_failures_are_clipped() {
        let mut out = Outcome::failed(String::new());
        let r = Output {
            logs: vec!["é".repeat(10_000); MAX_LOGS + 50],
            tests: vec![TestResult {
                name: "t".into(),
                passed: false,
                error: Some("y".repeat(100_000)),
            }],
            ..Default::default()
        };
        absorb(&mut out, &mut Vars::default(), &mut HashMap::new(), r);
        assert_eq!(out.logs.len(), MAX_LOGS + 1);
        assert!(out.logs[0].len() < MAX_LOG_LINE + 32 && out.logs[0].ends_with("bytes in all)"));
        assert_eq!(out.logs[MAX_LOGS], "… later lines not kept");
        assert!(out.tests[0].error.as_ref().unwrap().len() < MAX_LOG_LINE + 32);
    }
}
