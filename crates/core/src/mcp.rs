//! MCP server: lets an LLM client read and edit the workspace and send requests through
//! the same engine as the GUI. Over stdio (`apitool-cli mcp`), or inside the window over
//! HTTP on 127.0.0.1, where it can also operate the window (`apitool-cli mcp --window`
//! relays stdio there). Hand-rolled JSON-RPC: the protocol surface used here (initialize,
//! tools/list, tools/call) is tiny.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::model::{self, Request};
use crate::net::{Clients, Network};
use crate::runner::{self, Info, RunOptions, RunPlan, Vars};
use crate::store::{Node, Workspace};
use crate::stream::Event;

const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Large bodies would flood the model's context; it can narrow the request instead.
pub const MAX_BODY: usize = 64 * 1024;
const MASK: &str = "•••";

const INSTRUCTIONS: &str = "apitool is a Postman-style API client. Requests are kept in the \
user's workspace, addressed by path like \"users/get user\" (folders separated by '/'); \
folders hold variables, auth and scripts their requests inherit. Values may use {{variables}} \
from the active environment and globals, plus dynamic ones like {{$guid}} and {{$timestamp}}. \
Tests are Postman-compatible JavaScript (pm.test, pm.expect, pm.response.json(), \
pm.response.to.have.jsonSchema).";
const ON_DISK: &str = " Changes show up in the apitool window when it regains focus.";
const IN_WINDOW: &str = " This server runs inside the open apitool window, where the user \
watches: get_window shows what they see (the open request with its unsaved edits, its \
response, a live stream), and open_request, send_in_window and select_environment act there. \
What the other tools change shows in the window at once.";
/// The tools that change the workspace, so the window reloads after them.
const CHANGES: &[&str] = &[
    "save_request",
    "delete",
    "move",
    "save_folder",
    "import",
    "set_variables",
    "send_request",
    "run_collection",
];
/// How long send_in_window waits for a response.
const SEND_TIMEOUT: Duration = Duration::from_secs(120);
/// A stream's events beyond these are counted, not returned.
const MAX_EVENTS: usize = 200;
const MAX_EVENT_TEXT: usize = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The open window, when the server runs inside it: answers its tools by name.
pub type Window = Box<dyn FnMut(&str, &Value) -> Result<Value, String> + Send>;

pub fn serve(ws: Workspace, input: impl BufRead, mut out: impl Write) -> Result<(), String> {
    if let Err(e) = crate::auth::load(&ws) {
        log::warn!("OAuth tokens not loaded: {e}");
    }
    let mut saved = crate::auth::grants();
    let mut server = Server::new(ws, None)?;
    for line in input.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.handle(&msg),
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(reply) = reply {
            writeln!(out, "{reply}").map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
        }
        // stdout is for JSON-RPC only.
        if crate::auth::grants() != saved {
            saved = crate::auth::grants();
            if let Err(e) = crate::auth::save(&server.ws) {
                log::warn!("OAuth tokens not kept: {e}");
            }
        }
    }
    Ok(())
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

struct Server {
    ws: Workspace,
    rt: tokio::runtime::Runtime,
    /// Rebuilt when the network settings in the workspace state change (the GUI edits them).
    client: Option<(Network, Clients)>,
    window: Option<Window>,
}

impl Server {
    fn new(ws: Workspace, window: Option<Window>) -> Result<Self, String> {
        // Multi-thread: scripts run under block_in_place, which a current-thread runtime forbids.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            ws,
            rt,
            client: None,
            window,
        })
    }

    fn handle(&mut self, msg: &Value) -> Option<Value> {
        // Notifications (no id) and the client's replies (no method) get no answer.
        let id = msg.get("id")?.clone();
        let method = msg.get("method")?.as_str().unwrap_or_default();
        let result = match method {
            "initialize" => {
                let asked = msg["params"]["protocolVersion"]
                    .as_str()
                    .unwrap_or_default();
                let version = PROTOCOL_VERSIONS
                    .iter()
                    .find(|v| **v == asked)
                    .unwrap_or(&PROTOCOL_VERSIONS[0]);
                let place = if self.window.is_some() {
                    IN_WINDOW
                } else {
                    ON_DISK
                };
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": "apitool", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": format!("{INSTRUCTIONS}{place}"),
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools(self.window.is_some()) }),
            "tools/call" => self.call(&msg["params"]),
            _ => return Some(error(id, -32601, &format!("method not found: {method}"))),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn call(&mut self, params: &Value) -> Value {
        let args = &params["arguments"];
        let name = params["name"].as_str().unwrap_or_default();
        // The window may have asked its user since the last call.
        crate::uploads::import(&self.ws.load_uploads());
        let result = match name {
            "list_requests" => self.list_requests(),
            "get_request" => self.get_request(args),
            "save_request" => self.save_request(args),
            "delete" => self.delete(args),
            "move" => self.move_item(args),
            "get_folder" => self.get_folder(args),
            "save_folder" => self.save_folder(args),
            "import" => self.import(args),
            "generate_code" => self.generate_code(args),
            "list_history" => self.list_history(args),
            "stream_request" => self.stream_request(args),
            "list_environments" => self.list_environments(),
            "get_environment" => self.get_environment(args),
            "reveal_secrets" => self.reveal_secrets(args),
            "set_variables" => self.set_variables(args),
            "send_request" => self.send_request(args),
            "run_collection" => self.run_collection(args),
            "get_window" | "open_request" | "select_environment" | "send_in_window"
                if self.window.is_some() =>
            {
                self.in_window(name, args)
            }
            other => Err(format!("unknown tool \"{other}\"")),
        };
        // Shown at once, not when the window next gets focus.
        if let Some(window) = &mut self.window
            && CHANGES.contains(&name)
        {
            let _ = window("refresh", &Value::Null);
        }
        let (text, is_error) = match result {
            Ok(v) => (serde_json::to_string_pretty(&v).unwrap_or_default(), false),
            Err(e) => (e, true),
        };
        // The tool, not its arguments: those carry bodies and variable values.
        match is_error {
            true => log::debug!("MCP {name} failed: {}", crate::logfile::redact(&text)),
            false => log::debug!("MCP {name}: {} B back", text.len()),
        }
        json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
    }

    /// send_in_window presses Send, then waits for the response (or, for a stream, the
    /// `seconds` asked) and answers with the window as it is then.
    fn in_window(&mut self, name: &str, args: &Value) -> Result<Value, String> {
        let window = self.window.as_mut().expect("checked by the caller");
        if name != "send_in_window" {
            return window(name, args);
        }
        let sent = window("send", args)?;
        if sent["stream"] == true {
            let seconds = args["seconds"].as_f64().unwrap_or(2.0).clamp(0.1, 60.0);
            std::thread::sleep(Duration::from_secs_f64(seconds));
            return window("get_window", &Value::Null);
        }
        let deadline = Instant::now() + SEND_TIMEOUT;
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let state = window("get_window", &Value::Null)?;
            let ask = &state["asking_to_upload"];
            if ask.is_object() {
                return Err(format!(
                    "Send is waiting for the user to allow in the window that {} goes to {}",
                    ask["files"], ask["host"]
                ));
            }
            if state["sending"] != true || Instant::now() > deadline {
                return Ok(state);
            }
        }
    }

    fn client(&mut self) -> Result<Clients, String> {
        let net = self.ws.load_state().network;
        if let Some((cached, client)) = &self.client
            && *cached == net
        {
            return Ok(client.clone());
        }
        let client = self.rt.block_on(crate::net::build_client(net.clone()))?;
        self.client = Some((net, client.clone()));
        Ok(client)
    }

    /// `environment` names one; omitted means the one selected in the GUI.
    fn environment(&self, args: &Value) -> Result<Option<String>, String> {
        match args["environment"].as_str() {
            Some(name) if self.ws.env_names().iter().any(|n| n == name) => Ok(Some(name.into())),
            Some(name) => Err(format!(
                "unknown environment \"{name}\"; existing: {:?}",
                self.ws.env_names()
            )),
            None => Ok(self
                .ws
                .load_state()
                .active_env
                .filter(|e| self.ws.env_names().contains(e))),
        }
    }

    fn list_requests(&self) -> Result<Value, String> {
        fn walk(ws: &Workspace, nodes: &[Node], out: &mut Vec<Value>) {
            for node in nodes {
                match node {
                    Node::Folder { children, .. } => walk(ws, children, out),
                    Node::Request { path, method, .. } => {
                        let url = ws.load_request(path).map(|r| r.url).unwrap_or_default();
                        out.push(
                            json!({ "path": ws.display_name(path), "method": method, "url": url }),
                        );
                    }
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.ws, &self.ws.tree(), &mut out);
        Ok(Value::Array(out))
    }

    fn get_request(&self, args: &Value) -> Result<Value, String> {
        let path = self.ws.request_path(required(args, "path")?)?;
        let req = self.ws.load_request(&path)?;
        serde_json::to_value(req).map_err(|e| e.to_string())
    }

    fn save_request(&self, args: &Value) -> Result<Value, String> {
        let name = required(args, "path")?;
        let path = self.ws.request_path(name)?;
        let mut req: Request =
            serde_json::from_value(args["request"].clone()).map_err(|e| format!("request: {e}"))?;
        req.method = req.method.trim().to_uppercase();
        if !model::METHODS.contains(&req.method.as_str()) {
            return Err(format!("method must be one of {:?}", model::METHODS));
        }
        req.sync_params();
        let existed = self.ws.exists(&path);
        self.ws.save_request(&path, &req)?;
        Ok(json!({ "path": self.ws.display_name(&path), "created": !existed }))
    }

    /// `path` names a request, else a folder.
    fn item(&self, path: &str) -> Result<PathBuf, String> {
        let request = self.ws.request_path(path)?;
        if self.ws.exists(&request) {
            return Ok(request);
        }
        let folder = self.folder_path(path)?;
        match self.ws.exists(&folder) {
            true => Ok(folder),
            false => Err(format!("no request or folder at \"{path}\"")),
        }
    }

    /// A folder's path as typed ("users/admin"), escaped as request paths are; "" is the
    /// top level.
    fn folder_path(&self, name: &str) -> Result<PathBuf, String> {
        let name = name.trim().trim_matches('/');
        if name.is_empty() {
            return Ok(self.ws.collections());
        }
        let inside = self.ws.request_path(&format!("{name}/x"))?;
        Ok(inside.parent().map(PathBuf::from).unwrap_or_default())
    }

    fn delete(&self, args: &Value) -> Result<Value, String> {
        let path = self.item(required(args, "path")?)?;
        self.ws.delete(&path)?;
        Ok(json!({ "deleted": self.ws.display_name(&path) }))
    }

    fn move_item(&self, args: &Value) -> Result<Value, String> {
        let mut path = self.item(required(args, "path")?)?;
        if let Some(to) = args["folder"].as_str() {
            let folder = self.folder_path(to)?;
            if !self.ws.exists(&folder) {
                self.ws.save_folder(&folder, &model::Folder::default())?;
            }
            path = self.ws.move_into(&path, &folder)?;
        }
        if let Some(name) = args["name"].as_str().filter(|n| !n.trim().is_empty()) {
            path = self.ws.rename(&path, name)?;
        }
        Ok(json!({ "path": self.ws.display_name(&path) }))
    }

    fn get_folder(&self, args: &Value) -> Result<Value, String> {
        let dir = self.folder_path(required(args, "path")?)?;
        if !self.ws.exists(&dir) {
            return Err(format!("no folder at \"{}\"", self.ws.display_name(&dir)));
        }
        serde_json::to_value(self.ws.load_folder(&dir)?).map_err(|e| e.to_string())
    }

    fn save_folder(&self, args: &Value) -> Result<Value, String> {
        let dir = self.folder_path(required(args, "path")?)?;
        let mut folder: model::Folder =
            serde_json::from_value(args["folder"].clone()).map_err(|e| format!("folder: {e}"))?;
        let existed = self.ws.exists(&dir);
        // The order is the user's dragging; a model has no reason to know it.
        if existed && folder.order.is_empty() {
            folder.order = self.ws.load_folder(&dir)?.order;
        }
        self.ws.save_folder(&dir, &folder)?;
        Ok(json!({ "path": self.ws.display_name(&dir), "created": !existed }))
    }

    fn import(&self, args: &Value) -> Result<Value, String> {
        let i = match (args["text"].as_str(), args["file"].as_str()) {
            (Some(text), _) if !text.trim().is_empty() => {
                crate::import::into_workspace(&self.ws, text)?
            }
            (_, Some(file)) => {
                crate::import::path_into_workspace(&self.ws, std::path::Path::new(file))?
            }
            _ => return Err("pass `text` (the JSON or YAML) or `file` (its path)".into()),
        };
        Ok(json!({
            "folders": i.folders,
            "requests": i.requests,
            "environments": i.environments,
            "globals": i.globals,
            "scripts": i.scripts,
            "file_paths": i.files,
            "not_carried_over": i.warnings,
        }))
    }

    fn generate_code(&self, args: &Value) -> Result<Value, String> {
        let env = self.environment(args)?;
        let (_, req) = self.request_arg(args, env.as_deref())?;
        let mut all = self.all_vars(&req, &self.vars(env.as_deref())?);
        // Secrets stay out of the model's context, as in get_environment: where one is the
        // value in effect, the snippet keeps its {{name}}.
        let scopes = env.as_deref().map(Some).into_iter().chain([None]);
        for scope in scopes {
            for kv in self.ws.load_env(scope)?.1 {
                if all.get(&kv.key) == Some(&kv.value) {
                    all.insert(kv.key.clone(), format!("{{{{{}}}}}", kv.key));
                }
            }
        }
        let (mut req, missing) = req.resolved(&all);
        // The snippet would show the token Send last fetched.
        if matches!(req.auth, model::Auth::OAuth2(_)) {
            let token = "<OAuth 2.0 access token>".into();
            req.auth = model::Auth::Bearer { token };
        }
        let target = crate::codegen::pick(&req.method, args["target"].as_str().unwrap_or(""));
        let targets = crate::codegen::targets(&req.method);
        let code = crate::codegen::generate(target, req)?;
        let mut out = json!({ "target": target, "code": code, "targets": targets });
        if !missing.is_empty() {
            out["undefined_variables"] = json!(missing);
        }
        Ok(out)
    }

    fn list_history(&self, args: &Value) -> Result<Value, String> {
        let limit = args["limit"].as_u64().unwrap_or(20) as usize;
        let full = args["full"].as_bool() == Some(true);
        let entries = self.ws.load_history();
        let items: Vec<Value> = (entries.into_iter().rev().take(limit))
            .map(|e| {
                let mut item = json!({
                    "at": model::iso8601(Duration::from_secs(e.at)),
                    "path": e.path,
                    "method": e.request.method,
                    "url": e.request.url,
                    "status": (e.status != 0).then_some(e.status),
                    "time_ms": e.ms,
                });
                if full {
                    item["request"] = json!(e.request);
                }
                item
            })
            .collect();
        Ok(Value::Array(items))
    }

    /// Connects a stream (SSE, WebSocket, Socket.IO, MQTT, gRPC streaming, a GraphQL
    /// subscription), sends `messages`, and returns what happened within `seconds`.
    fn stream_request(&mut self, args: &Value) -> Result<Value, String> {
        let env = self.environment(args)?;
        let (_, req) = self.request_arg(args, env.as_deref())?;
        let (req, missing) = req.resolved(&self.all_vars(&req, &self.vars(env.as_deref())?));
        let streams = model::is_streaming(&req.method)
            || req.method == "GRPC"
            || crate::stream::subscribes(&req);
        if !streams {
            return Err("not a stream; send it with send_request".into());
        }
        let messages: Vec<String> = (args["messages"].as_array().into_iter().flatten())
            .map(|m| m.as_str().map_or_else(|| m.to_string(), str::to_owned))
            .collect();
        let listens = req.method == "SSE" || req.method == "GRAPHQL";
        if listens && !messages.is_empty() {
            return Err(format!("{} only listens; it sends no messages", req.method));
        }
        let (text_tx, text_rx) = tokio::sync::mpsc::unbounded_channel();
        let (mqtt_tx, mqtt_rx) = tokio::sync::mpsc::unbounded_channel();
        let (nats_tx, nats_rx) = tokio::sync::mpsc::unbounded_channel();
        for payload in messages {
            if req.method == "NATS" {
                let n = &req.nats;
                if n.subject.is_empty() || n.subject.contains(['*', '>', ' ']) {
                    return Err(
                        "NATS publishes to the request's nats.subject: set one subject".into(),
                    );
                }
                let headers = (req.headers.iter())
                    .filter(|h| h.enabled && !h.key.trim().is_empty())
                    .map(|h| (h.key.trim().to_owned(), h.value.clone()))
                    .collect();
                let publish = crate::nats::Publish {
                    subject: n.subject.clone(),
                    reply: n.reply.clone(),
                    headers,
                    payload,
                    send: n.send,
                };
                let _ = nats_tx.send(crate::nats::Command::Publish(publish));
                continue;
            }
            if req.method != "MQTT" {
                let _ = text_tx.send(crate::stream::Frame::Text(payload));
                continue;
            }
            let m = &req.mqtt;
            if m.topic.trim().is_empty() || m.topic.contains(['+', '#']) {
                return Err("MQTT publishes to the request's mqtt.topic: set one topic".into());
            }
            let properties = (m.user_properties.iter())
                .filter(|p| p.enabled && !p.key.trim().is_empty())
                .map(|p| (p.key.trim().to_owned(), p.value.clone()))
                .collect();
            let publish = crate::mqtt::Publish {
                topic: m.topic.trim().to_owned(),
                qos: m.qos,
                retain: m.retain,
                payload,
                properties,
                content_type: m.content_type.trim().to_owned(),
                response_topic: m.response_topic.trim().to_owned(),
                expiry_secs: m.expiry_secs,
            };
            let _ = mqtt_tx.send(crate::mqtt::Command::Publish(publish));
        }
        // gRPC answers a client stream once it's half-closed; the others stay open to listen.
        let text_tx = (req.method != "GRPC").then_some(text_tx);
        let seconds = args["seconds"].as_f64().unwrap_or(5.0).clamp(0.1, 60.0);
        let (client, net) = (self.client()?, self.ws.load_state().network);
        let log: Arc<Mutex<Vec<(Duration, Event)>>> = Arc::default();
        let opened = Arc::new(tokio::sync::Notify::new());
        let (task_log, task_opened, started) = (log.clone(), opened.clone(), Instant::now());
        let mut task = self.rt.spawn(async move {
            let emit = |e| {
                task_log.lock().unwrap().push((started.elapsed(), e));
                task_opened.notify_one();
            };
            crate::stream::connect(&client, net, req, text_rx, mqtt_rx, nats_rx, emit).await
        });
        self.rt.block_on(async {
            // Connecting (the first TLS setup alone can take a second) isn't listening time.
            let mut done = false;
            tokio::select! {
                _ = opened.notified() => {}
                _ = &mut task => done = true,
                _ = tokio::time::sleep(CONNECT_TIMEOUT) => {}
            }
            let listen = Duration::from_secs_f64(seconds);
            if !done && tokio::time::timeout(listen, &mut task).await.is_err() {
                // Dropping the senders closes WebSocket, Socket.IO and MQTT gracefully.
                drop((text_tx, mqtt_tx, nats_tx));
                if tokio::time::timeout(Duration::from_secs(1), &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                }
            }
        });
        let log = log.lock().unwrap();
        let (mut events, mut size) = (Vec::new(), 0);
        for (at, event) in log.iter().take(MAX_EVENTS) {
            let item = event_json(*at, event);
            size += item["text"].as_str().map_or(0, str::len);
            if size > MAX_BODY {
                break;
            }
            events.push(item);
        }
        let mut out = json!({ "environment": env, "events": events });
        if log.len() > events.len() {
            out["events_left_out"] = json!(log.len() - events.len());
        }
        if !missing.is_empty() {
            out["undefined_variables"] = json!(missing);
        }
        Ok(out)
    }

    fn list_environments(&self) -> Result<Value, String> {
        let globals: Vec<String> = self.ws.env_vars(None)?.into_keys().collect();
        Ok(json!({
            "active": self.environment(&Value::Null)?,
            "environments": self.ws.env_names(),
            "global_variables": globals,
        }))
    }

    fn get_environment(&self, args: &Value) -> Result<Value, String> {
        let mut env = self.variables(args)?;
        for (_, value) in env["secret"].as_object_mut().into_iter().flatten() {
            *value = MASK.into();
        }
        Ok(env)
    }

    /// A tool of its own, not marked read-only: a client may run those without asking.
    fn reveal_secrets(&self, args: &Value) -> Result<Value, String> {
        let env = self.variables(args)?;
        Ok(json!({ "name": env["name"], "secret": env["secret"] }))
    }

    /// The variables of the environment `args` names, or the globals'; secrets as they are.
    fn variables(&self, args: &Value) -> Result<Value, String> {
        let env = if args["globals"].as_bool() == Some(true) {
            None
        } else {
            Some(
                self.environment(args)?
                    .ok_or("no environment is active; pass `environment`, or `globals: true`")?,
            )
        };
        let (shared, secret) = self.ws.load_env(env.as_deref())?;
        let map = |kvs: Vec<model::KeyValue>| -> serde_json::Map<String, Value> {
            (kvs.into_iter().filter(|kv| kv.enabled))
                .map(|kv| (kv.key, Value::String(kv.value)))
                .collect()
        };
        Ok(json!({
            "name": env.unwrap_or_else(|| "globals".into()),
            "shared": map(shared),
            "secret": map(secret),
        }))
    }

    fn set_variables(&self, args: &Value) -> Result<Value, String> {
        let env =
            if args["globals"].as_bool() == Some(true) {
                None
            } else {
                match args["environment"].as_str() {
                    // Naming a new environment creates it.
                    Some(name) => Some(name.to_owned()),
                    None => Some(self.environment(args)?.ok_or(
                        "no environment is active; pass `environment`, or `globals: true`",
                    )?),
                }
            };
        let vars = args["variables"]
            .as_object()
            .ok_or("`variables` must be an object of name → value (null removes)")?;
        let secret = args["secret"].as_bool() == Some(true);
        let (mut shared, mut secrets) = self.ws.load_env(env.as_deref())?;
        let target = if secret { &mut secrets } else { &mut shared };
        for (key, value) in vars {
            target.retain(|kv| &kv.key != key);
            match value {
                Value::Null => {}
                Value::String(s) => target.push(model::KeyValue::new(key.clone(), s.clone())),
                other => target.push(model::KeyValue::new(key.clone(), other.to_string())),
            }
        }
        self.ws.save_env(env.as_deref(), &shared, &secrets)?;
        Ok(json!({
            "environment": env.unwrap_or_else(|| "globals".into()),
            "updated": vars.keys().collect::<Vec<_>>(),
            "kept": if secret { "secret: this machine only" } else { "shared: exported for git" },
        }))
    }

    fn vars(&self, env: Option<&str>) -> Result<Vars, String> {
        Ok(Vars {
            env: match env {
                Some(name) => self.ws.env_vars(Some(name))?,
                None => HashMap::new(),
            },
            globals: self.ws.env_vars(None)?,
            data: HashMap::new(),
        })
    }

    /// The request a tool is about: a saved one by `path`, or an inline `request`, under
    /// the environment `env`. An inline one is in no folder: it gets the globals' and the
    /// environment's headers, auth, scripts and settings only.
    fn request_arg(&self, args: &Value, env: Option<&str>) -> Result<(String, Request), String> {
        let (name, mut req) = match (args["path"].as_str(), args.get("request")) {
            (_, Some(inline)) if !inline.is_null() => {
                let mut req: Request =
                    serde_json::from_value(inline.clone()).map_err(|e| format!("request: {e}"))?;
                req.inherited = self.ws.inherited(&self.ws.collections(), env)?;
                ("inline request".to_owned(), req)
            }
            (Some(path), _) => {
                let file = self.ws.request_path(path)?;
                (
                    self.ws.display_name(&file),
                    self.ws.load_request_in(&file, env)?,
                )
            }
            _ => return Err("pass `path` of a saved request, or an inline `request`".into()),
        };
        req.method = req.method.trim().to_uppercase();
        req.sync_params();
        Ok((name, req))
    }

    /// What `req`'s {{variables}} can name: the globals, the environment's, its folders'.
    fn all_vars(&self, req: &Request, vars: &Vars) -> HashMap<String, String> {
        crate::runner::scoped(&vars.globals, &vars.env, &req.inherited.vars)
    }

    fn send_request(&mut self, args: &Value) -> Result<Value, String> {
        let env = self.environment(args)?;
        let (name, req) = self.request_arg(args, env.as_deref())?;
        if model::is_streaming(&req.method) || crate::stream::subscribes(&req) {
            return Err("a stream: connect it with stream_request".into());
        }
        let vars = self.vars(env.as_deref())?;
        let (_, missing) = req.resolved(&self.all_vars(&req, &vars));
        let client = self.client()?;
        let out = self
            .rt
            .block_on(runner::run(client, &Info::single(name), req, vars));
        // Same as the GUI: script writes persist, to globals when no environment is active.
        let mut globals = out.globals;
        match &env {
            Some(name) => self.ws.apply_changes(Some(name), &out.env)?,
            None => globals.extend(out.env),
        }
        self.ws.apply_changes(None, &globals)?;

        let mut result = json!({
            "environment": env,
            "tests": out.tests,
            "logs": out.logs,
        });
        if !missing.is_empty() {
            result["undefined_variables"] = json!(missing);
        }
        match out.response {
            Ok(r) => {
                let body = cut(&r.body, MAX_BODY);
                result["status"] = json!(r.status);
                result["reason"] = json!(r.reason);
                result["time_ms"] = json!(r.elapsed.as_millis() as u64);
                result["headers"] = json!(r.headers);
                result["body"] = json!(body);
                if body.len() < r.body.len() {
                    result["body_truncated_at_bytes"] = json!(MAX_BODY);
                }
            }
            Err(e) => result["error"] = json!(e),
        }
        Ok(result)
    }

    fn run_collection(&mut self, args: &Value) -> Result<Value, String> {
        let scope = match args["path"]
            .as_str()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            None => self.ws.collections(),
            Some(p) => {
                let folder = self.ws.collections().join(p.trim_matches('/'));
                if self.ws.exists(&folder) {
                    folder
                } else {
                    self.ws.request_path(p)?
                }
            }
        };
        let env = self.environment(args)?;
        let requests = self.ws.load_requests_in(&scope, env.as_deref())?;
        let data = match args["data_file"].as_str() {
            Some(p) => runner::load_data(std::path::Path::new(p))?,
            None => Vec::new(),
        };
        let plan = RunPlan {
            requests,
            data,
            iterations: args["iterations"].as_u64().unwrap_or(1).max(1) as usize,
            delay: std::time::Duration::ZERO,
            bail: args["bail"].as_bool().unwrap_or(false),
            options: RunOptions {
                keep_vars: args["keep_variable_values"].as_bool().unwrap_or(true),
                empty_jar: args["empty_cookie_jar"].as_bool().unwrap_or(false),
                save_cookies: args["save_cookies"].as_bool().unwrap_or(true),
                save_responses: false,
            },
        };
        let vars = self.vars(env.as_deref())?;
        let client = self.client()?;
        let mut items = Vec::new();
        let (env_changes, globals) =
            self.rt
                .block_on(runner::run_collection(client, plan, vars, |item| {
                    items.push(item)
                }))?;
        let mut globals = globals;
        match &env {
            Some(name) => self.ws.apply_changes(Some(name), &env_changes)?,
            None => globals.extend(env_changes),
        }
        self.ws.apply_changes(None, &globals)?;

        let failed = items.iter().filter(|i| i.failed()).count();
        let tests: usize = items.iter().map(|i| i.tests.len()).sum();
        let tests_failed = items
            .iter()
            .flat_map(|i| &i.tests)
            .filter(|t| !t.passed)
            .count();
        let items: Vec<Value> = items
            .into_iter()
            .map(|i| {
                let (status, time_ms, error) = match i.status {
                    Ok((code, ms)) => (json!(code), json!(ms as u64), Value::Null),
                    Err(e) => (Value::Null, Value::Null, json!(e)),
                };
                json!({
                    "iteration": i.iteration + 1,
                    "name": i.name,
                    "method": i.method,
                    "status": status,
                    "time_ms": time_ms,
                    "error": error,
                    "tests": i.tests,
                })
            })
            .collect();
        Ok(json!({
            "environment": env,
            "summary": {
                "requests": items.len(),
                "failed": failed,
                "tests": tests,
                "tests_failed": tests_failed,
            },
            "items": items,
        }))
    }
}

/// A stream event as tools report it, its text cut to `MAX_EVENT_TEXT`.
pub fn event_json(at: Duration, event: &Event) -> Value {
    let (kind, text) = match event {
        Event::Open(t) => ("open", Cow::from(t)),
        Event::Info(t) => ("info", t.into()),
        Event::In(t) => ("in", t.into()),
        Event::Out(t) => ("out", t.into()),
        Event::Closed(t) => ("closed", t.into()),
        // It may name the URL, secrets in its query filled in.
        Event::Error(t) => ("error", crate::logfile::redact(t)),
    };
    json!({ "ms": at.as_millis() as u64, "kind": kind, "text": cut(&text, MAX_EVENT_TEXT) })
}

/// Puts `MASK` for each of `secrets` wherever `shown` has it.
pub fn mask(shown: &mut Value, secrets: &[String]) {
    match shown {
        Value::String(text) => {
            for secret in secrets
                .iter()
                .filter(|s| text.contains(*s))
                .collect::<Vec<_>>()
            {
                *text = text.replace(secret, MASK);
            }
        }
        Value::Array(all) => all.iter_mut().for_each(|v| mask(v, secrets)),
        Value::Object(all) => all.values_mut().for_each(|v| mask(v, secrets)),
        _ => {}
    }
}

/// At most `max` bytes of `text`, cut at a character boundary.
pub fn cut(text: &str, max: usize) -> &str {
    let end = (0..=max.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0);
    &text[..end]
}

/// Serves MCP's Streamable HTTP transport at `/mcp` (answering in JSON) for the window,
/// until `stop` is set: over HTTP/1.1, one exchange per connection, or over HTTP/2
/// without TLS (h2c, prior knowledge), as many as the client sends on it. Any program on
/// this machine can reach 127.0.0.1, so a caller must send `token`; a web page's Origin
/// is refused outright.
pub fn serve_http(
    listener: TcpListener,
    ws: Workspace,
    token: String,
    window: Window,
    stop: Arc<AtomicBool>,
) {
    let server = match Server::new(ws, Some(window)) {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(e) => return log::warn!("MCP: {e}"),
    };
    for conn in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(conn) = conn else { continue };
        let (server, token, stop) = (server.clone(), token.clone(), stop.clone());
        // A thread each: an HTTP/2 client keeps its connection open between messages, and
        // would shut out every other one. Messages are still handled one at a time.
        std::thread::spawn(move || {
            if let Err(e) = connection(&server, &token, &stop, conn) {
                log::warn!("MCP: {e}");
            }
        });
    }
}

fn connection(
    server: &Arc<Mutex<Server>>,
    token: &str,
    stop: &AtomicBool,
    mut conn: TcpStream,
) -> std::io::Result<()> {
    conn.set_read_timeout(Some(Duration::from_secs(10)))?;
    // Peeked, so an HTTP/1.1 request is still there to read. No request line starts like
    // the preface; h2 checks the rest of it.
    let mut head = [0u8; H2_PREFACE.len()];
    let n = conn.peek(&mut head)?;
    if n >= 3 && H2_PREFACE.starts_with(&head[..n]) {
        return h2c(server, token, stop, conn);
    }
    let (method, target, headers, body) = read_request(&mut conn)?;
    let (status, body) = answer(server, token, &method, &target, &headers, &body);
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Method Not Allowed",
    };
    write!(
        conn,
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nallow: POST\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )?;
    conn.flush()
}

const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// One HTTP/2 connection: each request on a stream of its own, until the client hangs up
/// or the window stops serving.
fn h2c(
    server: &Arc<Mutex<Server>>,
    token: &str,
    stop: &AtomicBool,
    conn: TcpStream,
) -> std::io::Result<()> {
    conn.set_nonblocking(true)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let mut h2 = (h2::server::handshake(tokio::net::TcpStream::from_std(conn)?).await)
            .map_err(std::io::Error::other)?;
        while let Some(next) = h2.accept().await {
            let (request, respond) = next.map_err(std::io::Error::other)?;
            // Switched off (or moved): this connection's token is no longer the one.
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let (server, token) = (server.clone(), token.to_owned());
            // A task of its own: a body arrives only while `accept` keeps being polled.
            tokio::spawn(async move {
                if let Err(e) = h2_exchange(server, token, request, respond).await {
                    log::warn!("MCP: {e}");
                }
            });
        }
        Ok(())
    })
}

async fn h2_exchange(
    server: Arc<Mutex<Server>>,
    token: String,
    request: http::Request<h2::RecvStream>,
    mut respond: h2::server::SendResponse<bytes::Bytes>,
) -> Result<(), String> {
    let (head, mut body) = request.into_parts();
    let mut bytes = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|e| e.to_string())?;
        let _ = body.flow_control().release_capacity(chunk.len());
        bytes.extend_from_slice(&chunk);
        if bytes.len() > 16 << 20 {
            respond.send_reset(h2::Reason::REFUSED_STREAM);
            return Err("body too large".into());
        }
    }
    let headers = (head.headers.iter())
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_owned()))
        .collect();
    let target = head
        .uri
        .path_and_query()
        .map_or("/", |p| p.as_str())
        .to_owned();
    // Off the connection's thread: a window call waits for the next frame, and the server
    // blocks on a runtime of its own, which can't be done from inside this one.
    let method = head.method.to_string();
    let answered = move || answer(&server, &token, &method, &target, &headers, &bytes);
    let (status, reply) =
        (tokio::task::spawn_blocking(answered).await).map_err(|e| e.to_string())?;
    let response = http::Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("allow", "POST")
        .body(())
        .map_err(|e| e.to_string())?;
    let mut send =
        (respond.send_response(response, reply.is_empty())).map_err(|e| e.to_string())?;
    if !reply.is_empty() {
        send.send_data(reply.into(), true)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The status and JSON body for a request, whichever HTTP brought it.
fn answer(
    server: &Mutex<Server>,
    token: &str,
    method: &str,
    target: &str,
    headers: &HashMap<String, String>,
    body: &[u8],
) -> (u16, String) {
    let header = |name: &str| headers.get(name).map(String::as_str);
    let local = |origin: &str| {
        reqwest::Url::parse(origin)
            .is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    };
    let (status, reply) = if header("origin").is_some_and(|o| !local(o)) {
        (403, None)
    } else if header("authorization") != Some(&format!("Bearer {token}")) {
        (401, None)
    } else if target.split('?').next() != Some("/mcp") {
        (404, None)
    } else if method != "POST" {
        // No server-initiated stream (GET) and no sessions to end (DELETE).
        (405, None)
    } else {
        match serde_json::from_slice::<Value>(body) {
            // A panic in one call leaves the server usable for the next.
            Ok(msg) => match server
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .handle(&msg)
            {
                Some(reply) => (200, Some(reply)),
                None => (202, None),
            },
            Err(e) => (
                400,
                Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
            ),
        }
    };
    (status, reply.map(|r| r.to_string()).unwrap_or_default())
}

type HttpRequest = (String, String, HashMap<String, String>, Vec<u8>);

/// The request line, lowercase headers and the body (by content-length).
fn read_request(conn: &mut TcpStream) -> std::io::Result<HttpRequest> {
    let bad = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_owned());
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 8192]);
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = conn.read(&mut chunk)?;
        if n == 0 || buf.len() > 64 * 1024 {
            return Err(bad("no request head"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next().unwrap_or_default().to_owned();
    let target = first.next().unwrap_or_default().to_owned();
    let headers: HashMap<String, String> = (lines.filter_map(|l| l.split_once(':')))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if length > 16 << 20 {
        return Err(bad("body too large"));
    }
    let mut body = buf[end + 4..].to_vec();
    while body.len() < length {
        let n = conn.read(&mut chunk)?;
        if n == 0 {
            return Err(bad("body cut short"));
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    Ok((method, target, headers, body))
}

/// `apitool-cli mcp --window`: relays stdio to the window's endpoint, so a client that
/// only starts programs (Claude Desktop) can operate it too. The endpoint is looked up for
/// each message: the window takes a new port and token every time it starts.
pub fn relay(ws: &Workspace, input: impl BufRead, mut out: impl Write) -> Result<(), String> {
    for line in input.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let id = serde_json::from_str::<Value>(&line)
            .ok()
            .and_then(|m| m.get("id").cloned());
        let reply = match post(ws, &line) {
            Ok(reply) => reply,
            // A notification gets no answer, not even an error.
            Err(e) => id.map(|id| error(id, -32000, &e).to_string()),
        };
        if let Some(reply) = reply {
            writeln!(out, "{reply}").map_err(|e| e.to_string())?;
            out.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn post(ws: &Workspace, message: &str) -> Result<Option<String>, String> {
    let off = "The apitool window isn't open, or Settings > MCP > \"Let MCP clients operate \
               this window\" is off";
    let state = ws.load_state();
    if state.mcp_addr.is_empty() {
        return Err(off.into());
    }
    let io = |e: std::io::Error| e.to_string();
    let mut conn = TcpStream::connect(&state.mcp_addr).map_err(|_| off.to_owned())?;
    // send_in_window waits for a response that long.
    let wait = SEND_TIMEOUT + Duration::from_secs(30);
    conn.set_read_timeout(Some(wait)).map_err(io)?;
    write!(
        conn,
        "POST /mcp HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer {}\r\n\
         content-type: application/json\r\naccept: application/json, text/event-stream\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{message}",
        state.mcp_addr,
        state.mcp_token,
        message.len()
    )
    .map_err(io)?;
    let mut response = String::new();
    conn.read_to_string(&mut response).map_err(io)?;
    let (head, body) = response.split_once("\r\n\r\n").ok_or(off)?;
    match head.split(' ').nth(1) {
        Some("200") => Ok(Some(body.to_owned())),
        Some("202") => Ok(None),
        _ => Err(format!(
            "the apitool window answered {}",
            head.lines().next().unwrap_or_default()
        )),
    }
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("missing `{key}`"))
}

fn tools(window: bool) -> Value {
    let path = json!({
        "type": "string",
        "description": "Request path inside the workspace, folders separated by '/', e.g. \"users/get user\"",
    });
    let item = json!({
        "type": "string",
        "description": "Path of a request or a folder, e.g. \"users/get user\" or \"users\"",
    });
    let folder_path = json!({
        "type": "string",
        "description": "Folder path, folders separated by '/', e.g. \"users/admin\"",
    });
    let environment = json!({
        "type": "string",
        "description": "Environment name; omit to use the one selected in the apitool window",
    });
    let kv = json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "key": { "type": "string" },
                "value": { "type": "string" },
                "enabled": { "type": "boolean", "default": true },
                "description": { "type": "string", "description": "Documentation only; not sent" },
            },
            "required": ["key", "value"],
        },
    });
    let request = json!({
        "type": "object",
        "description": "A request. Only method and url are required.",
        "properties": {
            "method": {
                "type": "string",
                "enum": model::METHODS,
                "description": "GRAPHQL is a POST with a graphql body; GRPC needs proto + rpc; streams (WS, SSE, SOCKETIO, MQTT, gRPC streaming methods, GraphQL subscriptions) run with stream_request",
            },
            "url": { "type": "string", "description": "Full URL including any query string; {{variables}} allowed" },
            "params": { "description": "Query parameters (alternative to writing them into url)", "allOf": [kv] },
            "headers": kv,
            "body": {
                "type": "object",
                "description": "One of {\"type\":\"none\"}, {\"type\":\"json\",\"text\":\"...\"}, {\"type\":\"text\",\"text\":\"...\"}, {\"type\":\"form\",\"fields\":[{\"key\",\"value\"}]}, {\"type\":\"multipart\",\"parts\":[{\"key\",\"value\"}]}, (a value \"@path\" uploads that file), {\"type\":\"file\",\"path\":\"...\"} (the file's bytes as the body; either way only a file in the workspace's files folder or under apitool-cli mcp's --files is sent, or one the user has let go to that host in the window), {\"type\":\"base64\",\"text\":\"...\"} or {\"type\":\"hex\",\"text\":\"...\"} (the bytes they spell), {\"type\":\"graphql\",\"query\":\"...\",\"variables\":\"<JSON text>\"} (a GRAPHQL request's body)",
            },
            "auth": {
                "type": "object",
                "description": "One of {\"type\":\"inherit\"} (the default: the auth set in the nearest folder's settings, else none), {\"type\":\"none\"}, {\"type\":\"bearer\",\"token\":\"...\"}, {\"type\":\"basic\",\"username\":\"...\",\"password\":\"...\"}, {\"type\":\"digest\",\"username\":\"...\",\"password\":\"...\"}, {\"type\":\"oauth2\",\"grant\":\"client_credentials\"|\"password\"|\"authorization_code\"|\"implicit\" (both open a browser to sign in; set auth_url, optionally redirect_uri; implicit needs no token_url),\"token_url\":\"...\",\"client_id\":\"...\",\"client_secret\":\"...\",\"scope\":\"...\",\"username\":\"...\",\"password\":\"...\",\"basic_auth\":false} (the token is fetched and cached automatically; basic_auth true sends the client ID and secret as a Basic header instead of in the form), {\"type\":\"apikey\",\"key\":\"X-API-Key\",\"value\":\"...\",\"in_query\":false} (a header, or a query parameter when in_query is true), {\"type\":\"awsv4\",\"access_key\":\"...\",\"secret_key\":\"...\",\"region\":\"us-east-1\",\"service\":\"execute-api\",\"session_token\":\"\"} (AWS Signature v4, signed on every send), {\"type\":\"hawk\",\"id\":\"...\",\"key\":\"...\",\"algorithm\":\"sha256\"|\"sha1\",\"ext\":\"\",\"app\":\"\",\"dlg\":\"\",\"payload_hash\":false} (Hawk, signed on every send; nonce and timestamp are fresh unless set), {\"type\":\"edgegrid\",\"access_token\":\"...\",\"client_token\":\"...\",\"client_secret\":\"...\",\"base_url\":\"\",\"headers_to_sign\":\"\",\"max_body\":\"\"} (Akamai EdgeGrid, signed on every send), {\"type\":\"ntlm\",\"username\":\"...\",\"password\":\"...\",\"domain\":\"\",\"workstation\":\"\"} (an NTLMv2 handshake on every send, plain HTTP requests only; with domain empty, a username of user@domain is split)",
            },
            "pre_request": { "type": "string", "description": "JavaScript run before sending (Postman pm API)" },
            "tests": { "type": "string", "description": "JavaScript run on the response, e.g. pm.test(\"ok\", () => pm.response.to.have.status(200));" },
            "proto": { "type": "string", "description": "gRPC: .proto file path relative to the workspace" },
            "rpc": { "type": "string", "description": "gRPC: package.Service/Method" },
            "settings": {
                "type": "object",
                "description": "How the request connects; each kind uses what applies to it (gRPC and WebSocket fix their own HTTP version). Omit for the defaults",
                "properties": {
                    "http_version": { "type": "string", "enum": ["auto", "http1", "http2"], "default": "auto" },
                    "follow_redirects": { "type": "boolean", "default": true },
                    "max_redirects": { "type": "integer", "default": 10 },
                    "verify_tls": { "type": "boolean", "default": true },
                    "cookies": { "type": "boolean", "default": true, "description": "Send and store cookies" },
                    "timeout_ms": { "type": "integer", "default": 0, "description": "0 = the network settings' timeout. WebSocket/Socket.IO: the handshake's; MQTT: connecting's; gRPC: the call's deadline (also sent as grpc-timeout)" },
                    "follow_original_method": { "type": "boolean", "default": false, "description": "A 301/302/303 keeps the method and body instead of switching to GET" },
                    "follow_auth_header": { "type": "boolean", "default": false, "description": "Keep Authorization when a redirect goes to another host" },
                    "remove_referer": { "type": "boolean", "default": false, "description": "No Referer header on redirects" },
                    "disable_tls12": { "type": "boolean", "default": false, "description": "Don't offer TLS 1.2 (only 1.2 and 1.3 exist here)" },
                    "disable_tls13": { "type": "boolean", "default": false, "description": "Don't offer TLS 1.3" },
                    "ciphers": { "type": "array", "items": { "type": "string" }, "description": "Cipher suites offered, in order, by OpenSSL name (e.g. ECDHE-RSA-AES128-GCM-SHA256, TLS_AES_128_GCM_SHA256); empty = all" },
                    "insecure_parser": { "type": "boolean", "default": false, "description": "Accept responses with malformed headers" },
                    "max_message_mb": { "type": "integer", "default": 0, "description": "WebSocket, Socket.IO, gRPC, MQTT: the largest message taken in, in MB; 0 = 64 for WebSocket and Socket.IO, 16 for gRPC, 1 for MQTT" },
                    "include_defaults": { "type": "boolean", "default": false, "description": "gRPC: replies include the fields proto3 leaves out at 0, \"\" or false" },
                    "tls_server_name": { "type": "string", "description": "gRPC over https: the name TLS (SNI, certificate check) and :authority use, as grpcurl's -authority; it still connects to the URL's host" },
                    "import_paths": { "type": "array", "items": { "type": "string" }, "description": "gRPC: folders the .proto's imports are looked for in, after its own folder and the workspace; relative to the workspace" },
                    "reconnect_attempts": { "type": "integer", "default": 0, "description": "WebSocket, Socket.IO, SSE, MQTT: times in a row a connection that ends unasked is opened again (SSE sends Last-Event-ID); 0 = never, 4294967295 = always" },
                    "reconnect_interval_ms": { "type": "integer", "default": 0, "description": "The wait before each reconnection; 0 = 5000" },
                    "reconnect_backoff": { "type": "boolean", "default": false, "description": "Double that wait each time in a row, up to 60000 ms (or the interval, if longer), less a random cut of up to half (jitter)" },
                    "ping_interval_ms": { "type": "integer", "default": 0, "description": "WebSocket: send a Ping this often; 0 = no pings" },
                    "pong_timeout_ms": { "type": "integer", "default": 0, "description": "WebSocket: a Pong that hasn't come back this long after its Ping means the connection dropped; 0 = the ping interval" },
                    "mqtt_v5": { "type": "boolean", "default": false, "description": "MQTT 5 instead of 3.1.1" },
                    "mqtt_keep_alive_secs": { "type": "integer", "default": 60, "description": "MQTT keep alive; 0 = no pings" },
                    "mqtt_clean_session": { "type": "boolean", "default": true, "description": "MQTT: off keeps this client ID's subscriptions and queued messages on the broker" },
                    "sio_path": { "type": "string", "description": "Socket.IO: where the server mounts it; empty = /socket.io/" },
                    "sio_v2": { "type": "boolean", "default": false, "description": "Socket.IO: a 2.x server instead of 3.x/4.x" },
                    "nats_name": { "type": "string", "description": "NATS: the connection's name in the server's monitoring; empty = apitool" },
                    "nats_creds": { "type": "string", "description": "NATS: a .creds file (JWT and NKey seed), used under the same rule as a body's file" },
                },
            },
            "socketio": {
                "type": "object",
                "description": "SOCKETIO only; omit for the defaults. The URL's path is the namespace; a json body is the CONNECT auth payload (v3/v4)",
                "properties": {
                    "path": { "type": "string", "description": "Where the server mounts Socket.IO; empty = /socket.io/" },
                    "v2": { "type": "boolean", "default": false, "description": "A Socket.IO 2.x server (Engine.IO 3) instead of 3.x/4.x. v2 has no auth payload: the body isn't sent; use query parameters" },
                },
            },
        },
        "required": ["method", "url"],
    });
    let read_only = json!({ "readOnlyHint": true });
    let mut list = json!([
        {
            "name": "list_requests",
            "description": "List every saved request with its path, method and URL.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        },
        {
            "name": "get_request",
            "description": "Read a saved request in full (headers, body, auth, scripts).",
            "inputSchema": { "type": "object", "properties": { "path": path }, "required": ["path"] },
            "annotations": read_only,
        },
        {
            "name": "save_request",
            "description": "Create or overwrite a saved request; missing folders are created.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": path, "request": request },
                "required": ["path", "request"],
            },
        },
        {
            "name": "delete",
            "description": "Delete a saved request, or a folder with everything in it.",
            "inputSchema": { "type": "object", "properties": { "path": item }, "required": ["path"] },
            "annotations": { "destructiveHint": true },
        },
        {
            "name": "move",
            "description": "Move a request or folder into another folder (created if missing; \"\" is the top level), rename it, or both.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": item,
                    "folder": { "type": "string", "description": "Destination folder" },
                    "name": { "type": "string", "description": "New name" },
                },
                "required": ["path"],
            },
        },
        {
            "name": "get_folder",
            "description": "Read a folder's settings: description, variables, auth and scripts its requests inherit.",
            "inputSchema": { "type": "object", "properties": { "path": folder_path }, "required": ["path"] },
            "annotations": read_only,
        },
        {
            "name": "save_folder",
            "description": "Create a folder, or replace its settings. Requests whose auth is inherit use the folder's; its scripts run before each request's own.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": folder_path,
                    "folder": {
                        "type": "object",
                        "properties": {
                            "description": { "type": "string", "description": "Markdown, for the generated API docs" },
                            "vars": kv,
                            "auth": { "type": "object", "description": "As a request's auth" },
                            "pre_request": { "type": "string" },
                            "tests": { "type": "string" },
                        },
                    },
                },
                "required": ["path", "folder"],
            },
        },
        {
            "name": "import",
            "description": "Import a Postman collection (v2.1 JSON, or v3: a collection folder, a Native Git workspace folder with its environments and globals, or one v3 document), environment or globals, an Insomnia export, an OpenAPI 3 / Swagger 2 spec or a HAR file, as new top-level folders (environments as new environments, globals added). Nothing existing is replaced.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "description": "The JSON or YAML" },
                    "file": { "type": "string", "description": "Or the path of its file, or of a Postman v3 folder" },
                },
            },
        },
        {
            "name": "generate_code",
            "description": "A code snippet that makes the request (variables filled in; secrets left as {{name}}, an OAuth 2.0 token out). HTTP has cURL, wget, HTTPie, PowerShell, HTTP, Python, JavaScript, Node.js, Go, Java, C#, PHP, Ruby, Rust, Swift and Kotlin; streams have their own clients. The reply lists the request's targets.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path,
                    "request": request,
                    "target": { "type": "string", "description": "e.g. \"cURL\", \"Python (requests)\"; a language alone (\"Go\") picks its client. Default: the first" },
                    "environment": environment,
                },
            },
            "annotations": read_only,
        },
        {
            "name": "list_history",
            "description": "The requests sent from the apitool window, newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "default": 20 },
                    "full": { "type": "boolean", "description": "Include each request in full" },
                },
            },
            "annotations": read_only,
        },
        {
            "name": "stream_request",
            "description": "Connect a stream (SSE, WebSocket, Socket.IO, MQTT, a gRPC streaming method, a GraphQL subscription), send messages, and return the events (open, in, out, info, closed, error) within `seconds`. Scripts don't run on streams.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path,
                    "request": request,
                    "environment": environment,
                    "messages": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Sent once connected: WebSocket text, Socket.IO `event {json}`, gRPC JSON messages (then the stream is half-closed), MQTT payloads published to the request's topic",
                    },
                    "seconds": { "type": "number", "minimum": 0.1, "maximum": 60, "default": 5 },
                },
            },
            "annotations": { "openWorldHint": true },
        },
        {
            "name": "list_environments",
            "description": "List environments, the active one, and global variable names.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        },
        {
            "name": "get_environment",
            "description": "Read an environment's variables (or the globals). Secret values are masked; reveal_secrets has them.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "environment": environment,
                    "globals": { "type": "boolean", "description": "Read the globals instead" },
                },
            },
            "annotations": read_only,
        },
        {
            "name": "reveal_secrets",
            "description": "The values of an environment's secret variables (or the globals'), unmasked. Only when the user asked for the values themselves: requests are sent with them filled in anyway.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "environment": environment,
                    "globals": { "type": "boolean", "description": "Read the globals instead" },
                },
            },
        },
        {
            "name": "set_variables",
            "description": "Set (or with null, remove) variables in an environment or the globals. Naming a new environment creates it. Shared values are exported with the workspace's files (for git); use secret: true for tokens and passwords.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "environment": environment,
                    "globals": { "type": "boolean", "description": "Write to the globals instead" },
                    "variables": { "type": "object", "additionalProperties": { "type": ["string", "null"] } },
                    "secret": { "type": "boolean", "description": "Keep on this machine only, sealed by the OS where it can; never exported" },
                },
                "required": ["variables"],
            },
        },
        {
            "name": "send_request",
            "description": "Send a saved request (path) or an inline one, running its pre-request script and tests. Returns status, headers, body, test results and console logs. Variables written by scripts are saved like in the app.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": path, "request": request, "environment": environment },
            },
            "annotations": { "openWorldHint": true },
        },
        {
            "name": "run_collection",
            "description": "Run every request under a folder (or the whole workspace when path is omitted) in order, chaining variables, optionally once per row of a CSV/JSON data file. Returns per-request status and test results.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Folder or request path; omit for everything" },
                    "environment": environment,
                    "iterations": { "type": "integer", "minimum": 1 },
                    "data_file": { "type": "string", "description": "CSV or JSON array file, relative to the workspace" },
                    "bail": { "type": "boolean", "description": "Stop at the first request that fails" },
                    "keep_variable_values": { "type": "boolean", "description": "Save the variables the run sets (default true); false leaves the environment and globals as they were" },
                    "empty_cookie_jar": { "type": "boolean", "description": "Start without this session's cookies (default false)" },
                    "save_cookies": { "type": "boolean", "description": "Keep the cookies the run ends with for this session (default true)" },
                },
            },
            "annotations": { "openWorldHint": true },
        },
    ]);
    if !window {
        return list;
    }
    let in_window = json!([
        {
            "name": "get_window",
            "description": "What the apitool window shows: its tabs, the open request with any unsaved edits, the active environment, whether a send is under way, the open request's response (status, headers, body, test results, console logs) or its live stream's latest events; secret values masked.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": read_only,
        },
        {
            "name": "open_request",
            "description": "Open a saved request in a tab of the window. With `request`, the tab shows it as unsaved edits, for the user to look over and save.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": path, "request": request },
                "required": ["path"],
            },
        },
        {
            "name": "send_in_window",
            "description": "Press Send (Connect, for a stream) in the window on the open request, or first open `path`; scripts run as for the user. Waits for the response and returns the window as get_window does; a stream is watched for `seconds`. With `message`, sends it on the open request's live stream instead.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path,
                    "message": { "type": "string", "description": "For a live WebSocket, Socket.IO, MQTT (published to the request's topic) or client-streaming gRPC connection" },
                    "seconds": { "type": "number", "minimum": 0.1, "maximum": 60, "default": 2 },
                },
            },
            "annotations": { "openWorldHint": true },
        },
        {
            "name": "select_environment",
            "description": "Make an environment the window's active one; null for none.",
            "inputSchema": {
                "type": "object",
                "properties": { "environment": { "type": ["string", "null"] } },
                "required": ["environment"],
            },
        },
    ]);
    let all = list.as_array_mut().expect("a list");
    all.extend(in_window.as_array().expect("a list").iter().cloned());
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds JSON-RPC lines through `serve` and returns the parsed replies.
    fn session(ws: Workspace, messages: &[Value]) -> Vec<Value> {
        let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
        let mut out = Vec::new();
        serve(ws, input.as_bytes(), &mut out).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    /// The window's endpoint takes HTTP/2 without TLS too, from a client that knows it
    /// will (prior knowledge), checking the token the same way. That client keeps its
    /// connection open between messages, which mustn't shut out an HTTP/1.1 one (the
    /// relay); once the window stops serving, the open connection is refused as well.
    #[test]
    fn the_window_endpoint_takes_h2c_beside_http1() {
        crate::net::install_provider();
        let dir = std::env::temp_dir().join(format!("apitool-mcp-h2c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let stop = Arc::new(AtomicBool::new(false));
        let window: Window = Box::new(|_: &str, _: &Value| Err("no window here".into()));
        let serving = stop.clone();
        std::thread::spawn(move || serve_http(listener, ws, "t0ken".into(), window, serving));

        let rt = tokio::runtime::Runtime::new().unwrap();
        let post = |client: &reqwest::Client, token: &str| {
            let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
            rt.block_on(async {
                let r = client
                    .post(&url)
                    .bearer_auth(token)
                    .body(ping)
                    .send()
                    .await?;
                Ok::<_, reqwest::Error>((r.version(), r.status().as_u16(), r.text().await?))
            })
        };
        let client = |b: reqwest::ClientBuilder| b.no_proxy().timeout(Duration::from_secs(5));
        let h2 = client(reqwest::Client::builder().http2_prior_knowledge())
            .build()
            .unwrap();
        let (version, status, body) = post(&h2, "t0ken").unwrap();
        assert_eq!((version, status), (reqwest::Version::HTTP_2, 200));
        assert!(body.contains("\"result\""), "{body}");
        assert_eq!(post(&h2, "guess").unwrap().1, 401);

        let h1 = client(reqwest::Client::builder().http1_only())
            .build()
            .unwrap();
        let (version, status, _) = post(&h1, "t0ken").unwrap();
        assert_eq!((version, status), (reqwest::Version::HTTP_11, 200));

        stop.store(true, Ordering::Relaxed);
        assert!(post(&h2, "t0ken").is_err(), "still served after it stopped");
    }

    fn call(id: u64, name: &str, args: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": args } })
    }

    fn text(reply: &Value) -> Value {
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.into()))
    }

    #[test]
    fn an_llm_can_build_and_run_a_request_end_to_end() {
        let dir = std::env::temp_dir().join(format!("apitool-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir.clone()).unwrap();
        let url = crate::http::tests::echo_server();
        let host = url.trim_end_matches("/users");
        let replies = session(
            ws,
            &[
                json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize",
                        "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                                    "clientInfo": { "name": "t", "version": "1" } } }),
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
                json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
                call(
                    2,
                    "set_variables",
                    json!({ "environment": "dev",
                        "variables": { "host": host } }),
                ),
                call(
                    3,
                    "set_variables",
                    json!({ "environment": "dev", "secret": true,
                        "variables": { "token": "s3cret" } }),
                ),
                call(
                    4,
                    "save_request",
                    json!({ "path": "users/list", "request": {
                        "method": "get", "url": "{{host}}/users?page=2",
                        "auth": { "type": "bearer", "token": "{{token}}" },
                        "tests": "pm.test('ok', function () { pm.response.to.have.status(200); });\
                                  pm.environment.set('seen', 'yes');" } }),
                ),
                call(5, "list_requests", json!({})),
                call(
                    6,
                    "send_request",
                    json!({ "path": "users/list", "environment": "dev" }),
                ),
                call(7, "get_environment", json!({ "environment": "dev" })),
                call(
                    8,
                    "run_collection",
                    json!({ "path": "users", "environment": "dev", "iterations": 2 }),
                ),
                call(9, "get_request", json!({ "path": "../escape" })),
                json!({ "jsonrpc": "2.0", "id": 10, "method": "nope" }),
            ],
        );
        // The notification gets no reply, so reply i answers id i.
        assert_eq!(replies.len(), 11);
        assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
        let names: Vec<_> = replies[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"send_request") && names.contains(&"run_collection"));

        assert_eq!(text(&replies[4])["created"], true);
        assert_eq!(text(&replies[5])[0]["path"], "users/list");
        let sent = text(&replies[6]);
        let wire = sent["body"].as_str().unwrap().to_lowercase();
        assert!(wire.starts_with("get /users?page=2 "), "{wire}");
        assert!(
            wire.contains("authorization: bearer s3cret"),
            "secret resolved server-side"
        );
        assert_eq!(sent["tests"][0]["passed"], true);

        let env = text(&replies[7]);
        assert_eq!(
            env["secret"]["token"], MASK,
            "secrets stay out of the model's context"
        );
        assert_eq!(env["secret"]["seen"], MASK, "script writes were persisted");
        assert_eq!(env["shared"]["host"], host);

        let run = text(&replies[8]);
        assert_eq!(run["summary"]["requests"], 2);
        assert_eq!(run["summary"]["failed"], 0);

        assert_eq!(replies[9]["result"]["isError"], true);
        assert_eq!(replies[10]["error"]["code"], -32601);
    }

    /// An LLM can write a request that names any file; it is sent once the user let it go
    /// to that host in the window, which another process then hears of.
    #[test]
    fn regression_fb20261231a_an_llm_uploads_only_what_the_user_let_go() {
        let dir = std::env::temp_dir().join(format!("apitool-mcp-up-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir.join("ws")).unwrap();
        let file = dir.join("id_canary");
        std::fs::write(&file, "CANARY").unwrap();
        let url = crate::http::tests::echo_server();
        let send = json!({ "request": { "method": "POST", "url": url,
            "body": { "type": "file", "path": file.display().to_string() } } });
        let sent = |ws: &Workspace| {
            text(&session(ws.clone(), &[call(1, "send_request", send.clone())])[0])
        };
        let refused = sent(&ws);
        let error = refused["error"].as_str().unwrap_or_default();
        assert!(error.contains("id_canary"), "{refused}");
        let (host, real) = (url.trim_end_matches("/users"), file.canonicalize().unwrap());
        // Not by a list that came with the database.
        if cfg!(any(windows, target_os = "macos")) {
            let theirs = json!([[host, real]]).to_string();
            for list in [theirs.as_str(), "sealed:AAAA"] {
                let db = rusqlite::Connection::open(ws.root.join("apitool.db")).unwrap();
                let put = "INSERT OR REPLACE INTO kv (key, value) VALUES ('uploads', ?1)";
                db.execute(put, [list]).unwrap();
                drop(db);
                let refused = sent(&ws);
                let error = refused["error"].as_str().unwrap_or_default();
                assert!(error.contains("id_canary"), "{list}: {refused}");
            }
        }
        // As the window's process leaves it: only in the database.
        ws.allow_uploads(host, std::slice::from_ref(&real));
        crate::uploads::forget(&real);
        let body = sent(&ws)["body"].to_string();
        assert!(body.contains("CANARY"), "{body}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// As a file's upload, the login in a NATS credentials file.
    #[test]
    fn regression_fb20261231g_an_llm_signs_in_only_where_the_user_let_it() {
        let dir = std::env::temp_dir().join(format!("apitool-mcp-creds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir.join("ws")).unwrap();
        let file = dir.join("team.creds");
        std::fs::write(&file, crate::nats::tests::CREDS).unwrap();
        let real = file.canonicalize().unwrap();
        let logins = crate::nats::tests::Logins::default();
        let port = crate::nats::tests::server_noting(logins.clone());
        let connect = json!({ "seconds": 0.2, "request": {
            "method": "NATS", "url": format!("nats://127.0.0.1:{port}"),
            "settings": { "nats_creds": file.display().to_string() } } });
        let connected = |ws: &Workspace| {
            text(&session(ws.clone(), &[call(1, "stream_request", connect.clone())])[0]).to_string()
        };
        let refused = connected(&ws);
        assert!(refused.contains("team.creds"), "{refused}");
        assert_eq!(*logins.lock().unwrap(), Vec::<String>::new());
        ws.allow_uploads(&format!("127.0.0.1:{port}"), std::slice::from_ref(&real));
        crate::uploads::forget(&real);
        let opened = connected(&ws);
        assert!(opened.contains("connected to test"), "{opened}");
        assert!(logins.lock().unwrap()[0].contains("CANARY"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The rest of what the window does: import, folders and what they pass down,
    /// reorganising, snippets that keep secrets out, streams and the history.
    #[test]
    fn an_llm_can_organise_import_stream_and_look_back() {
        let dir = std::env::temp_dir().join(format!("apitool-mcp2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir.clone()).unwrap();
        let mut sent = Request {
            method: "GET".into(),
            url: "http://h.test/sent".into(),
            ..Default::default()
        };
        sent.sync_params();
        let entry = crate::store::HistoryEntry::new("sent".into(), 204, 12, sent);
        ws.append_history(&entry).unwrap();
        // A WebSocket server that echoes, until the client closes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ws_url = format!("ws://{}/chat", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut socket = tungstenite::accept(s).unwrap();
            while let Ok(msg) = socket.read() {
                if msg.is_text() {
                    let echo = format!("echo {}", msg.to_text().unwrap());
                    socket.send(tungstenite::Message::text(echo)).unwrap();
                }
            }
        });
        let collection = json!({
            "info": { "name": "Shop", "schema": "https://schema.getpostman.com/json/collection/v2.1.0/collection.json" },
            "item": [{ "name": "list", "request": { "method": "GET", "url": "{{host}}/items" } }],
        });
        let replies = session(
            ws,
            &[
                call(0, "import", json!({ "text": collection.to_string() })),
                call(
                    1,
                    "save_folder",
                    json!({ "path": "Shop", "folder": {
                        "vars": [{ "key": "host", "value": "http://shop.test" }],
                        "auth": { "type": "bearer", "token": "{{token}}" } } }),
                ),
                call(
                    2,
                    "set_variables",
                    json!({ "environment": "dev", "secret": true, "variables": { "token": "s3cret" } }),
                ),
                call(
                    3,
                    "generate_code",
                    json!({ "path": "Shop/list", "target": "Python", "environment": "dev" }),
                ),
                call(
                    4,
                    "generate_code",
                    json!({ "path": "Shop/list", "environment": "dev" }),
                ),
                call(
                    5,
                    "move",
                    json!({ "path": "Shop/list", "folder": "Archive", "name": "all items" }),
                ),
                call(6, "get_folder", json!({ "path": "Shop" })),
                call(7, "delete", json!({ "path": "Archive" })),
                call(8, "list_requests", json!({})),
                call(
                    9,
                    "stream_request",
                    json!({ "request": { "method": "WS", "url": ws_url },
                            "messages": ["ping"], "seconds": 0.5 }),
                ),
                call(
                    10,
                    "stream_request",
                    json!({ "request": { "method": "GET", "url": "http://h.test" } }),
                ),
                call(11, "list_history", json!({})),
            ],
        );
        let imported = text(&replies[0]);
        assert_eq!(
            (
                imported["folders"][0].as_str(),
                imported["requests"].as_u64()
            ),
            (Some("Shop"), Some(1))
        );
        assert_eq!(
            text(&replies[1])["created"],
            false,
            "the import made the folder"
        );

        // The folder's variable and auth reach its request; the secret stays a name.
        let code = text(&replies[3]);
        assert_eq!(code["target"], "Python (requests)");
        let snippet = code["code"].as_str().unwrap();
        assert!(snippet.contains("http://shop.test/items"), "{snippet}");
        assert!(
            snippet.contains("Bearer {{token}}") && !snippet.contains("s3cret"),
            "{snippet}"
        );
        assert_eq!(text(&replies[4])["target"], "cURL", "the first by default");

        assert_eq!(text(&replies[5])["path"], "Archive/all items");
        assert_eq!(
            text(&replies[6])["vars"][0]["key"],
            "host",
            "the folder kept its settings"
        );
        assert_eq!(text(&replies[7])["deleted"], "Archive");
        assert_eq!(
            text(&replies[8]),
            json!([]),
            "the folder went with its request"
        );

        let events = text(&replies[9])["events"].clone();
        let kinds: Vec<(&str, &str)> = (events.as_array().unwrap().iter())
            .map(|e| (e["kind"].as_str().unwrap(), e["text"].as_str().unwrap()))
            .collect();
        assert_eq!(
            kinds[..3],
            [("open", "connected"), ("out", "ping"), ("in", "echo ping")],
            "{kinds:?}"
        );
        assert_eq!(
            kinds.last().unwrap().0,
            "closed",
            "closed when the time was up: {kinds:?}"
        );
        assert_eq!(replies[10]["result"]["isError"], true);

        let history = text(&replies[11]);
        assert_eq!(history[0]["url"], "http://h.test/sent");
        assert_eq!(history[0]["status"], 204);
        assert!(history[0].get("request").is_none(), "only with full");
    }

    /// A client may run the tools marked read-only without asking its user, so whatever they
    /// are called with, none gives a secret away: a secret variable's value, or the OAuth
    /// token kept for a request. The one that does isn't marked.
    #[test]
    fn a_tool_marked_read_only_gives_no_secret_away() {
        let dir = std::env::temp_dir().join(format!("apitool-mcp-ro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir.clone()).unwrap();
        let secret = [model::KeyValue::new("token", "s3cret-env")];
        ws.save_env(Some("dev"), &[], &secret).unwrap();
        let secret = [model::KeyValue::new("key", "s3cret-global")];
        ws.save_env(None, &[], &secret).unwrap();
        let kept = json!({ "ClientCredentials\nhttp://idp.mcp.test/token\nci\n\n":
            { "token": "s3cret-oauth", "expires": 4102444800u64, "refresh": null } });
        ws.save_tokens(&kept.to_string()).unwrap();
        let mut request = Request {
            url: "http://h.test/{{token}}?key={{key}}".into(),
            ..Default::default()
        };
        let plain = ws.request_path("users/plain").unwrap();
        ws.save_request(&plain, &request).unwrap();
        ws.append_history(&crate::store::HistoryEntry::new(
            ws.key(&plain),
            200,
            1,
            request.clone(),
        ))
        .unwrap();
        request.auth = model::Auth::OAuth2(model::OAuth2 {
            token_url: "http://idp.mcp.test/token".into(),
            client_id: "ci".into(),
            ..Default::default()
        });
        let signed = ws.request_path("users/signed").unwrap();
        ws.save_request(&signed, &request).unwrap();

        let list = tools(false);
        let read_only = (list.as_array().unwrap().iter())
            .filter(|t| t["annotations"]["readOnlyHint"] == true)
            .map(|t| t["name"].as_str().unwrap());
        let mut calls = Vec::new();
        for name in read_only {
            for (path, globals) in [("users/plain", false), ("users/signed", true)] {
                let path = if name == "get_folder" { "users" } else { path };
                let args = json!({ "path": path, "environment": "dev", "globals": globals,
                    "full": true, "reveal_secrets": true });
                calls.push(call(calls.len() as u64, name, args));
            }
        }
        for reply in session(ws.clone(), &calls) {
            let tool = &calls[reply["id"].as_u64().unwrap() as usize]["params"];
            assert_eq!(reply["result"]["isError"], false, "{tool}: {reply}");
            assert!(!reply.to_string().contains("s3cret"), "{tool}: {reply}");
        }

        let asked = session(
            ws,
            &[
                call(0, "reveal_secrets", json!({ "environment": "dev" })),
                call(1, "reveal_secrets", json!({ "globals": true })),
            ],
        );
        assert_eq!(text(&asked[0])["secret"], json!({ "token": "s3cret-env" }));
        assert_eq!(text(&asked[1])["secret"], json!({ "key": "s3cret-global" }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A Socket.IO request's path and version reach the wire from MCP as from the window:
    /// the server is a 2.x one mounted at /rt/ that drops clients that don't ping.
    #[test]
    fn stream_request_honours_the_socketio_path_and_version() {
        let dir = std::env::temp_dir().join(format!("apitool-mcp-sio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = Workspace::open(dir).unwrap();
        let (addr, server) = crate::stream::tests::socketio_v2_server("/chat");
        let replies = session(
            ws,
            &[call(
                0,
                "stream_request",
                json!({ "request": { "method": "SOCKETIO", "url": format!("http://{addr}/chat"),
                                     "socketio": { "path": "/rt", "v2": true } },
                        "seconds": 0.5 }),
            )],
        );
        let events = text(&replies[0])["events"].clone();
        let kinds: Vec<(&str, &str)> = (events.as_array().unwrap().iter())
            .map(|e| (e["kind"].as_str().unwrap(), e["text"].as_str().unwrap()))
            .collect();
        assert_eq!(
            kinds[..2],
            [("open", "connected to /chat"), ("in", r#"welcome {"n":1}"#)],
            "{kinds:?}"
        );
        let (pings, got) = server.join().unwrap();
        assert!(pings >= 2, "{pings} pings");
        assert_eq!(got, ["40/chat,", "41/chat,", ""]);
    }
}
