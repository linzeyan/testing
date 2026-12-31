//! Headless collection runner for CI and scheduled checks, like Postman's newman.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::runner::{self, RunPlan, Vars};
use crate::{net, store};

const USAGE: &str = "usage: apitool-cli <folder|request> [options]
       apitool-cli mcp [--workspace <dir>] [--files <dir>] [--window]
       apitool-cli docs [folder] [--workspace <dir>] [-o <file.md|.yaml|.json>]
       apitool-cli mock [folder] [--workspace <dir>] [--port <n>]

Runs every request under the folder or request, named as in the tree (`users`,
`users/get user`; `.` is the whole collection), and exits with 1 if any request or
test fails.

`mcp` serves the workspace to an LLM client (Model Context Protocol over stdio); with
`--window`, it relays to the open apitool window instead (Settings > MCP), which can then
be operated too.
`docs` writes Markdown API docs (default: the whole collection, to stdout), or OpenAPI
3.1 to a .yaml or .json file.
`mock` answers HTTP calls with the saved examples (default port 3000, localhost only).

options:
  --workspace <dir>      workspace (default: $APITOOL_WORKSPACE, else $XDG_DATA_HOME/apitool
                         on macOS and Linux, workspace/ next to the exe on Windows)
  -e, --env <name>       environment to use
  -d, --data <file>      CSV or JSON data file; one iteration per row
  --files <dir>          requests may upload what is in this folder (repeatable). Without it
                         they upload only from the workspace's files/ folder, and what was
                         let go to the same host in the window; the rest is refused
  -n, --iterations <n>   iterations without a data file (default 1)
  --delay <ms>           pause between requests
  --bail                 stop at the first request that fails
  --junit <file>         also write a JUnit XML report (for CI test dashboards)
";

/// Exit code: 0 all passed, 1 something failed, 2 could not run.
pub fn main() -> i32 {
    crate::logfile::init(None);
    match run(std::env::args().skip(1).collect()) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            eprintln!("error: {e}");
            2
        }
    }
}

fn run(args: Vec<String>) -> Result<bool, String> {
    if args.first().map(String::as_str) == Some("mcp") {
        let usage = "usage: apitool-cli mcp [--workspace <dir>] [--files <dir>] [--window]";
        let (mut workspace, mut window, mut files) = (None, false, Vec::new());
        let mut args = args[1..].iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or(usage);
            match arg.as_str() {
                "--window" => window = true,
                "--workspace" => workspace = Some(PathBuf::from(value()?)),
                "--files" => files.push(value()?),
                _ => return Err(usage.into()),
            }
        }
        if window && !files.is_empty() {
            return Err("--files is for sending from here; with --window, the window sends".into());
        }
        for dir in files {
            crate::uploads::allow_dir(dir.as_ref())?;
        }
        // stdout carries only JSON-RPC; diagnostics go to stderr via `main`.
        let ws = store::open_workspace(workspace)?;
        let (input, output) = (std::io::stdin().lock(), std::io::stdout().lock());
        match window {
            true => crate::mcp::relay(&ws, input, output)?,
            false => crate::mcp::serve(ws, input, output)?,
        }
        return Ok(true);
    }
    match args.first().map(String::as_str) {
        Some("docs") => return docs(&args[1..]),
        Some("mock") => return mock(&args[1..]),
        _ => {}
    }
    let (mut target, mut workspace, mut env, mut data) = (None, None, None, None);
    let (mut iterations, mut delay, mut junit, mut bail) = (1usize, 0u64, None, false);
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(true);
            }
            "--workspace" => workspace = Some(PathBuf::from(value()?)),
            "-e" | "--env" => env = Some(value()?),
            "-d" | "--data" => data = Some(PathBuf::from(value()?)),
            "--junit" => junit = Some(PathBuf::from(value()?)),
            "--files" => crate::uploads::allow_dir(value()?.as_ref())?,
            "--bail" => bail = true,
            "-n" | "--iterations" => {
                iterations = value()?
                    .parse()
                    .map_err(|_| format!("{arg} needs a number"))?
            }
            "--delay" => {
                delay = value()?
                    .parse()
                    .map_err(|_| format!("{arg} needs a number"))?
            }
            s if s.starts_with('-') => return Err(format!("unknown option {s}\n\n{USAGE}")),
            _ if target.is_none() => target = Some(PathBuf::from(&arg)),
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    let target = target.ok_or_else(|| USAGE.to_owned())?;
    let data = data.as_deref().map(absolute).transpose()?;
    let junit = junit.as_deref().map(absolute).transpose()?;

    let ws = store::open_workspace(workspace)?;
    if let Err(e) = crate::auth::load(&ws) {
        log::warn!("OAuth tokens not loaded: {e}");
    }
    crate::uploads::import(&ws.load_uploads());
    let grants = crate::auth::grants();
    if let Some(name) = env.as_ref().filter(|n| !ws.env_names().contains(n)) {
        return Err(format!("unknown environment \"{name}\""));
    }
    let requests = ws.load_requests_in(&scope(&ws, &target), env.as_deref())?;
    let env = match env {
        Some(name) => ws.env_vars(Some(&name))?,
        None => HashMap::new(),
    };
    let globals = ws.env_vars(None)?;
    let data = match data {
        Some(p) => runner::load_data(&p)?,
        None => Vec::new(),
    };

    // Multi-thread: scripts run under block_in_place, which a current-thread runtime forbids.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let client = rt.block_on(net::build_client(ws.load_state().network))?;
    let plan = RunPlan {
        requests,
        data,
        iterations,
        delay: Duration::from_millis(delay),
        bail,
        // Moot here, like newman: the jar is new to this process and never stored, and the
        // variables the run sets aren't either.
        options: Default::default(),
    };
    let vars = Vars {
        env,
        globals,
        data: HashMap::new(),
    };
    let (mut total, mut failed, mut tests, mut tests_failed) = (0, 0, 0, 0);
    let mut suites = String::new();
    rt.block_on(runner::run_collection(client, plan, vars, |item| {
        suites.push_str(&runner::junit_suite(&item));
        total += 1;
        failed += item.failed() as usize;
        let mark = if item.failed() { "FAIL" } else { "ok  " };
        let status = match &item.status {
            Ok((code, ms)) => format!("{code} {ms} ms"),
            Err(e) => e.lines().next().unwrap_or_default().to_owned(),
        };
        println!(
            "{mark} #{} {} {} — {status}",
            item.iteration + 1,
            item.method,
            item.name
        );
        for t in &item.tests {
            tests += 1;
            if t.passed {
                println!("       ✓ {}", t.name);
            } else {
                tests_failed += 1;
                let why = t.error.as_deref().unwrap_or_default();
                println!("       ✗ {} — {why}", t.name);
            }
        }
    }))?;
    println!("\n{total} requests, {failed} failed; {tests} tests, {tests_failed} failed");
    if crate::auth::grants() != grants
        && let Err(e) = crate::auth::save(&ws)
    {
        log::warn!("OAuth tokens not kept: {e}");
    }
    if let Some(path) = junit {
        std::fs::write(&path, runner::junit(&suites))
            .map_err(|e| format!("write {}: {e}", path.display()))?;
    }
    Ok(failed == 0)
}

/// A request ("users/get user", ".toml" or not) or else a folder of the collection.
fn scope(ws: &store::Workspace, given: &Path) -> PathBuf {
    let request = ws.request_path(&given.to_string_lossy()).ok();
    let request = request.filter(|p| ws.exists(p));
    request.unwrap_or_else(|| ws.collections().join(given))
}

/// `[collection|folder]` plus `--option value` pairs, for `docs` and `mock`.
fn folder_args(
    args: &[String],
    options: &[&str],
) -> Result<(Option<PathBuf>, HashMap<String, String>), String> {
    let (mut target, mut values) = (None, HashMap::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if options.contains(&arg.as_str()) {
            let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
            values.insert(arg.clone(), value.clone());
        } else if arg.starts_with('-') {
            return Err(format!("unknown option {arg}\n\n{USAGE}"));
        } else if target.is_none() {
            target = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected argument {arg}"));
        }
    }
    Ok((target, values))
}

/// The workspace and the folder named on the command line (default: the whole
/// collection). Make other relative paths absolute first: this changes directory.
fn open_folder(
    target: Option<PathBuf>,
    values: &HashMap<String, String>,
) -> Result<(store::Workspace, PathBuf), String> {
    let ws = store::open_workspace(values.get("--workspace").map(PathBuf::from))?;
    let dir = match target {
        Some(given) => scope(&ws, &given),
        None => ws.collections(),
    };
    Ok((ws, dir))
}

/// User paths are relative to where the command ran; resolve them before
/// `open_workspace` changes the working directory.
fn absolute(p: &Path) -> Result<PathBuf, String> {
    std::path::absolute(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn docs(args: &[String]) -> Result<bool, String> {
    let (target, values) = folder_args(args, &["--workspace", "-o"])?;
    let output = values.get("-o").map(|p| absolute(p.as_ref())).transpose()?;
    let (ws, dir) = open_folder(target, &values)?;
    match output {
        Some(path) => {
            let (text, left) = crate::docs::for_file(&ws, &dir, &path)?;
            std::fs::write(&path, text).map_err(|e| format!("write {}: {e}", path.display()))?;
            if left > 0 {
                eprintln!(
                    "left out {left} that OpenAPI can't describe: streams, gRPC, or a second request to the same method and path"
                );
            }
        }
        None => print!("{}", crate::docs::markdown(&ws, &dir)?),
    }
    Ok(true)
}

fn mock(args: &[String]) -> Result<bool, String> {
    let (target, values) = folder_args(args, &["--workspace", "--port"])?;
    let port: u16 = match values.get("--port") {
        Some(p) => p.parse().map_err(|_| "--port needs a number".to_owned())?,
        None => 3000,
    };
    let (ws, dir) = open_folder(target, &values)?;
    let requests = ws.load_requests_in(&dir, None)?;
    let mocked = requests
        .iter()
        .filter(|(_, r)| !r.examples.is_empty())
        .count();
    if mocked == 0 {
        return Err("no saved examples to serve: send a request, then \"Save as example\"".into());
    }
    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    rt.block_on(async {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|e| format!("port {port}: {e}"))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        println!("Mocking {mocked} requests at http://{addr} (Ctrl+C stops)");
        crate::mock::serve(ws, dir, listener, |line| println!("{line}")).await;
        Ok(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_status_reflects_test_results() {
        let ws = std::env::temp_dir().join(format!("apitool-cli-{}", std::process::id()));
        // A leftover from an earlier run with the same process id would add its requests.
        let _ = std::fs::remove_dir_all(&ws);
        let dir = ws.join("collections/smoke");
        std::fs::create_dir_all(&dir).unwrap();
        let url = crate::http::tests::echo_server();
        let request = |status: u16| crate::model::Request {
            url: url.clone(),
            tests: format!(
                "pm.test('status', function () {{ pm.response.to.have.status({status}); }});"
            ),
            ..Default::default()
        };
        // A CI checkout has the exported files and no database yet.
        let text = toml::to_string(&request(200)).unwrap();
        std::fs::write(dir.join("a.toml"), text).unwrap();
        let args = |target: &str| {
            vec![
                target.to_owned(),
                "--workspace".into(),
                ws.display().to_string(),
            ]
        };
        // A CI job relies on this: green only when every test passed.
        assert_eq!(run(args("smoke")), Ok(true));
        let workspace = store::Workspace::open(ws.clone()).unwrap();
        let b = workspace.request_path("smoke/b").unwrap();
        workspace.save_request(&b, &request(404)).unwrap();
        assert_eq!(
            run(args("smoke/b")),
            Ok(false),
            "a single request by its tree name"
        );
        let report = ws.join("report.xml");
        let mut with_junit = args("smoke");
        with_junit.extend(["--junit".into(), report.display().to_string()]);
        assert_eq!(run(with_junit), Ok(false));
        // CI dashboards count these attributes and show the failure message.
        let xml = std::fs::read_to_string(&report).unwrap();
        assert_eq!(xml.matches("<testcase ").count(), 2, "{xml}");
        assert_eq!(xml.matches("<failure message=").count(), 1, "{xml}");
        assert!(xml.contains("name=\"smoke/b #1\""), "{xml}");
        assert!(run(args("missing")).unwrap_err().contains("no requests"));
    }

    /// A pipeline has nobody to ask: a file from outside the workspace's `files` is
    /// refused, unless `--files` named its folder.
    #[test]
    fn regression_fb20261231a_uploads_come_from_the_folders_named() {
        use crate::model::{Body, KeyValue, Request};
        let dir = std::env::temp_dir().join(format!("apitool-cli-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join("data/a.txt"), "CANARY").unwrap();
        let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = got.clone();
        let addr = crate::http::tests::serve(move |raw| {
            seen.lock().unwrap().push(raw.contains("CANARY"));
            ("200 OK".into(), String::new())
        });
        let ws = store::Workspace::open(dir.join("ws")).unwrap();
        let file = format!("@{}", dir.join("data/a.txt").display());
        let request = Request {
            method: "POST".into(),
            url: format!("http://{addr}/"),
            body: Body::Multipart {
                parts: vec![KeyValue::new("f", file)],
            },
            ..Default::default()
        };
        ws.save_request(&ws.request_path("up").unwrap(), &request)
            .unwrap();
        let root = ws.root.display().to_string();
        let mut args = vec!["up".into(), "--workspace".into(), root];
        assert_eq!(run(args.clone()), Ok(false));
        assert!(got.lock().unwrap().is_empty(), "refused, so nothing went");
        args.extend(["--files".into(), dir.join("data").display().to_string()]);
        assert_eq!(run(args), Ok(true));
        assert_eq!(*got.lock().unwrap(), [true]);
        let mcp = |rest: &[&str]| run(["mcp"].iter().chain(rest).map(|s| s.to_string()).collect());
        let both = ["--window", "--files", "data"];
        assert!(mcp(&both).is_err_and(|e| e.contains("--files")));
        assert!(mcp(&["--files"]).is_err_and(|e| e.starts_with("usage")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A CI job signing in with client credentials keeps the token in the workspace, so
    /// the next run, a new process, uses it rather than asking the provider again.
    #[test]
    fn an_oauth_token_is_kept_in_the_workspace() {
        use crate::model::{Auth, Grant, OAuth2};
        let ws = std::env::temp_dir().join(format!("apitool-cli-oauth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ws);
        let provider = crate::http::tests::serve(|_| {
            let json = "200 OK\r\ncontent-type: application/json";
            (
                json.into(),
                r#"{"access_token":"kept-1","expires_in":3600}"#.into(),
            )
        });
        let workspace = store::Workspace::open(ws.clone()).unwrap();
        let request = crate::model::Request {
            url: crate::http::tests::echo_server(),
            auth: Auth::OAuth2(OAuth2 {
                grant: Grant::ClientCredentials,
                token_url: format!("http://{provider}/token"),
                client_id: "ci".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let path = workspace.request_path("r").unwrap();
        workspace.save_request(&path, &request).unwrap();
        let args = vec!["r".into(), "--workspace".into(), ws.display().to_string()];
        assert_eq!(run(args), Ok(true));
        let kept = workspace.load_tokens().unwrap();
        assert!(kept.contains("kept-1"), "{kept}");
        let _ = std::fs::remove_dir_all(&ws);
    }
}
