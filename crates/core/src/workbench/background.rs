//! Starting what runs in the background (sends, streams, runs, load tests, the capture, a
//! mock, sync, updates, the MCP endpoint) and taking in what it reports.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use super::dialogs::Dialog;
use super::editor::{Compose, composes, streams};
use super::log::{Log, LogFilter};
use super::mcp::WindowCall;
use super::open::Open;
use super::response::{Find, Shown, shown_view};
use super::runner::{RunSetup, RunState};
use super::tabs::{RespTab, SettingsTab, Update};
use super::tasks::{
    CaptureView, Listening, McpHost, MockServer, Msg, Outgoing, Pending, StreamSession,
};
use super::text::{BytesView, failure_line, human_size};
use super::vars::clip;
use super::{Repaint, SharedClient, Workbench};
use crate::graphql;
use crate::i18n::{fill, t, tf};
use crate::loadtest::{self, Stats};
use crate::logfile::redact;
use crate::model::{Body, Request};
use crate::net::{self, Network};
use crate::runner::{self, Outcome, RunPlan, Vars};
use crate::script::Changes;
use crate::store::{self, Workspace};
use crate::stream::{self, Event};
use crate::uploads::{self, Asker};

impl<I, U> Workbench<I, U> {
    pub fn save_body(&mut self, repaint: &Repaint) {
        let Some(Dialog::SaveBody { path, download, .. }) = &self.dialog else {
            return;
        };
        let path = path.trim().to_owned();
        if *download {
            self.dialog = None;
            return self.send(repaint, Some(path.into()));
        }
        let Some(Ok(view)) = self.response.as_ref().map(|s| &s.result) else {
            self.dialog = None;
            return;
        };
        let body = view.head.bytes.as_deref().unwrap_or(view.raw().as_bytes());
        match std::fs::write(&path, body) {
            Ok(()) => {
                let size = human_size(body.len());
                self.status = match view.head.truncated {
                    true => tf("Saved {} (cut at 16 MiB) to {}", &[&size, &path]),
                    false => tf("Saved {} to {}", &[&size, &path]),
                };
                self.dialog = None;
            }
            Err(e) => {
                if let Some(Dialog::SaveBody { error, .. }) = &mut self.dialog {
                    *error = format!("{path}: {e}");
                }
            }
        }
    }

    /// Pulls and pushes the workspace's tree with its repository (Settings > Sync).
    pub fn start_sync(&mut self, repaint: &Repaint, resolution: Option<crate::sync::Resolution>) {
        if self.syncing {
            return;
        }
        let token = match self.ws.sync_secret(crate::store::SYNC_TOKEN) {
            Ok(Some(token)) if self.remote.is_set() => token,
            Ok(_) => {
                self.status =
                    t("Sync: name the repository and give a token in Settings first").into();
                (self.settings, self.settings_tab) = (true, SettingsTab::Sync);
                return;
            }
            Err(e) => {
                self.fail(tf("Sync: {}", &[&e]));
                return;
            }
        };
        // None when nothing goes along encrypted; missing when needed, `sync` says so.
        let passphrase = (self.remote.share.any())
            .then(|| self.ws.sync_secret(crate::store::SYNC_PASSPHRASE))
            .transpose();
        let passphrase = match passphrase {
            Ok(p) => p.flatten().unwrap_or_default(),
            Err(e) => {
                self.fail(tf("Sync: {}", &[&e]));
                return;
            }
        };
        (self.syncing, self.synced_at, self.sync_auto) = (true, Some(Instant::now()), false);
        let (cell, net, tx, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            repaint.clone(),
        );
        let (ws, remote) = (self.ws.clone(), self.remote.clone());
        let failed = t("Network settings: {}");
        self.rt.spawn(async move {
            // Through the proxy chosen for requests: a VDI may have no other way out.
            let result = match checked(&cell, net).await {
                Ok(http) => {
                    let sync =
                        crate::sync::sync(&http, &ws, &remote, &token, &passphrase, resolution);
                    sync.await
                }
                Err(e) => Err(fill(failed, &[&e])),
            };
            let _ = tx.send(Msg::Synced(result));
            repaint.now();
        });
    }

    /// Syncs on Settings' schedule: once the window opens, then every `remote.every`
    /// minutes. Not without the token (or a passphrase it needs): `start_sync` would open
    /// Settings to ask each time. Not while Settings is open (a half-typed repository) or
    /// a dialog is (a conflict waiting on its answer).
    pub fn auto_sync(&mut self, repaint: &Repaint) {
        let every = Duration::from_secs(60 * u64::from(self.remote.every));
        let kept =
            self.remote_token_saved && (!self.remote.share.any() || self.remote_passphrase_saved);
        if every.is_zero() || !self.remote.is_set() || !kept {
            return;
        }
        let wait = (self.synced_at).map_or(Duration::ZERO, |at| every.saturating_sub(at.elapsed()));
        if !wait.is_zero() {
            // A window only draws on input: an untouched one would never get round to it.
            repaint.after(wait);
        } else if !self.syncing && !self.settings && self.dialog.is_none() {
            self.start_sync(repaint, None);
            // Also when it couldn't start: the next try waits its turn, not a frame.
            (self.synced_at, self.sync_auto) = (Some(Instant::now()), true);
        }
    }

    /// Starts or stops the window's MCP endpoint as Settings says, and answers its calls.
    pub fn serve_mcp(&mut self, repaint: &Repaint) {
        // Settings changed where it listens (or it couldn't start): start over.
        let bind = (self.mcp_bind_host.trim().to_owned(), self.mcp_bind_port);
        if std::mem::take(&mut self.mcp_rebind) && self.mcp_host().is_none_or(|h| h.bind != bind) {
            self.stop_mcp();
        }
        match (&self.mcp, self.mcp_window) {
            (None, true) => {
                self.mcp = Some(self.start_mcp(repaint));
                self.save_state();
            }
            (Some(_), false) => {
                self.stop_mcp();
                self.save_state();
            }
            _ => {}
        }
        let Some(host) = self.mcp_host() else {
            return;
        };
        let calls: Vec<WindowCall> = host.calls.try_iter().collect();
        for call in calls {
            let answer = self.window_tool(&call.name, &call.args, repaint);
            let _ = call.reply.send(answer);
        }
    }

    /// Where Settings says (a port the system picks unless one is set) with a fresh token,
    /// each start: `apitool-cli mcp --window` reads both from the workspace state.
    pub fn start_mcp(&self, repaint: &Repaint) -> Result<McpHost, String> {
        let bind = (self.mcp_bind_host.trim().to_owned(), self.mcp_bind_port);
        let host = match bind.0.as_str() {
            "" => "127.0.0.1",
            h => h,
        };
        let listener = std::net::TcpListener::bind((host, bind.1))
            .map_err(|e| format!("{host}:{}: {e}", bind.1))?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let (calls_tx, calls) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let repaint = repaint.clone();
        let window: crate::mcp::Window = Box::new(move |name, args| {
            let (reply, answer) = mpsc::channel();
            let call = WindowCall {
                name: name.to_owned(),
                args: args.clone(),
                reply,
            };
            calls_tx
                .send(call)
                .map_err(|_| "the apitool window closed".to_owned())?;
            repaint.now();
            // Nobody waits for a reload; the next frame does it.
            if name == "refresh" {
                return Ok(serde_json::Value::Null);
            }
            (answer.recv_timeout(Duration::from_secs(10)))
                .map_err(|_| "the apitool window didn't answer; is it minimized?".to_owned())?
        });
        let (ws, t, s) = (self.ws.clone(), token.clone(), stop.clone());
        std::thread::spawn(move || crate::mcp::serve_http(listener, ws, t, window, s));
        log::info!("MCP for this window on {addr}");
        Ok(McpHost {
            addr,
            bind,
            token,
            calls,
            stop,
        })
    }

    /// What MCP clients do in the window (`mcp::Window`).
    pub fn window_tool(
        &mut self,
        name: &str,
        args: &serde_json::Value,
        repaint: &Repaint,
    ) -> Result<serde_json::Value, String> {
        use serde_json::{Value, json};
        match name {
            "refresh" => {
                self.refresh_from_disk();
                Ok(Value::Null)
            }
            "get_window" => Ok(self.window_state()),
            "open_request" => {
                self.open_for_mcp(args)?;
                Ok(self.window_state())
            }
            "select_environment" => {
                let env = args["environment"].as_str();
                if let Some(name) = env
                    && !self.envs.iter().any(|e| e == name)
                {
                    return Err(format!(
                        "unknown environment \"{name}\"; existing: {:?}",
                        self.envs
                    ));
                }
                self.set_env(env.map(str::to_owned));
                Ok(json!({ "environment": self.active_env }))
            }
            "send" => {
                if args["path"].is_string() {
                    self.open_for_mcp(&json!({ "path": args["path"] }))?;
                }
                let vars = self.all_vars();
                let open = self.open.as_ref().ok_or("no request is open")?;
                let live = (self.stream.as_mut()).filter(|s| s.path == open.path && s.live);
                if let Some(message) = args["message"].as_str() {
                    let s = live.ok_or("the open request has no live connection to send on")?;
                    if s.outgoing.is_none() {
                        return Err("this connection only listens".into());
                    }
                    // Not through the box: what the user is typing stays there.
                    let message = Compose {
                        text: message.to_owned(),
                        ..Default::default()
                    };
                    s.send_compose(&message, Some(&open.draft), &vars)?;
                    return Ok(json!({ "stream": true }));
                }
                if live.is_some() {
                    return Err("already connected: pass `message` to send on it".into());
                }
                let stream = streams(&open.draft, &self.grpc_methods);
                self.send(repaint, None);
                if self.dialog.is_some() {
                    return Err("Send is waiting for the user to fill in {{?prompted}} values in the window".into());
                }
                Ok(json!({ "stream": stream }))
            }
            other => Err(format!("unknown window tool {other}")),
        }
    }

    /// Settings' Sync now: the typed token and passphrase are kept first.
    pub fn sync_now(&mut self, repaint: &Repaint) {
        self.seal_sync_secrets();
        self.save_state();
        self.start_sync(repaint, None);
    }

    /// Settings' Apply: Network's edits, when they change anything.
    pub fn apply_network_editor(&mut self, repaint: &Repaint) {
        if let Some(net) = &self.network_editor
            && *net != self.network
        {
            self.apply_network(net.clone(), repaint);
        }
    }

    pub fn apply_network(&mut self, network: Network, repaint: &Repaint) {
        self.network = network;
        self.client = crate::workbench::SharedClient::default();
        self.save_state();
        // Build right away so a bad proxy/PAC/cert shows up now, not on the next Send.
        let (cell, net, tx, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            repaint.clone(),
        );
        let (applied, failed) = (t("Network settings applied"), t("Network settings: {}"));
        self.rt.spawn(async move {
            let msg = match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(_) => applied.to_owned(),
                Err(e) => fill(failed, &[&e]),
            };
            let _ = tx.send(Msg::Status(msg));
            repaint.now();
        });
    }

    /// `file` was chosen in Settings. The one already set may be chosen again, which leaves
    /// nothing to apply, so the client is built anew here.
    pub fn picked_setting(&mut self, file: &str) {
        self.ws.picked(file);
        self.client = crate::workbench::SharedClient::default();
    }

    pub fn check_updates(&mut self, repaint: &Repaint) {
        self.update = Update::Checking;
        self.updates.checked = store::unix_now();
        self.save_state();
        let (cell, net, tx, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            repaint.clone(),
        );
        let edition = self.edition;
        let failed = t("Network settings: {}");
        self.rt.spawn(async move {
            // Through the proxy chosen for requests: a VDI may have no other way out.
            let result = match checked(&cell, net).await {
                Ok(http) => crate::update::latest(&http, edition).await,
                Err(e) => Err(fill(failed, &[&e])),
            };
            let _ = tx.send(Msg::Latest(result));
            repaint.now();
        });
    }

    pub fn install_update(&mut self, release: crate::update::Release, repaint: &Repaint) {
        self.update = Update::Installing(release.version.clone());
        let (cell, net, tx, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            repaint.clone(),
        );
        let edition = self.edition;
        let failed = t("Network settings: {}");
        self.rt.spawn(async move {
            let result = match checked(&cell, net).await {
                Ok(http) => crate::update::install(&http, &release, edition).await,
                Err(e) => Err(fill(failed, &[&e])),
            };
            let _ = tx.send(Msg::Installed(release, result));
            repaint.now();
        });
    }

    pub fn send(&mut self, repaint: &Repaint, download: Option<PathBuf>) {
        let Some(open) = &self.open else { return };
        if streams(&open.draft, &self.grpc_methods) {
            return self.connect(repaint);
        }
        if self.pending.iter().any(|p| p.path == open.path) {
            return;
        }
        let (cell, net) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
        );
        let answers = self.answers.take();
        let (_, missing) = open.draft.resolved(&self.all_vars());
        let asked: Vec<String> = missing.into_iter().filter(|n| n.starts_with('?')).collect();
        if !asked.is_empty() && answers.is_none() {
            let values = (asked.into_iter())
                .map(|n| {
                    let last = self.prompted.get(&n).cloned().unwrap_or_default();
                    (n, last)
                })
                .collect();
            self.dialog = Some(Dialog::Prompt { values, download });
            return;
        }
        let vars = Vars {
            env: self.vars.clone(),
            globals: self.globals.clone(),
            // This Send's own values, like a data row: never written to an environment.
            data: answers.unwrap_or_default(),
        };
        self.status.clear();
        let mut all_vars = self.all_vars();
        all_vars.extend(vars.data.clone());
        self.allow_picked(&open.path, &open.draft, &all_vars);
        let asker = self.asker(repaint);
        let (path, name, req, tx, repaint) = (
            open.path.clone(),
            open.name(),
            open.draft.clone(),
            self.tx.clone(),
            repaint.clone(),
        );
        let failed = t("Network settings: {}");
        let task = self.rt.spawn(async move {
            let outcome = match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(client) => {
                    let info = runner::Info::single(name);
                    let run = asker.scope(runner::run(client.clone(), &info, req, vars));
                    match download {
                        Some(file) => {
                            crate::http::SINK
                                .scope(crate::http::Sink::File(file), run)
                                .await
                        }
                        None => run.await,
                    }
                }
                Err(e) => Outcome::failed(fill(failed, &[&e])),
            };
            let _ = tx.send(Msg::Response(path, Box::new(outcome)));
            repaint.now();
        });
        self.pending.push(Pending {
            path: open.path.clone(),
            request: open.draft.clone(),
            started: Instant::now(),
            abort: task.abort_handle(),
        });
    }

    fn asker(&self, repaint: &Repaint) -> Asker {
        let (tx, repaint) = (self.tx.clone(), repaint.clone());
        Asker::new(move |ask| {
            let _ = tx.send(Msg::Upload(ask));
            repaint.now();
        })
    }

    /// The files picked for `req` may go where it goes with these variables.
    fn allow_picked(&self, path: &Path, req: &Request, vars: &HashMap<String, String>) {
        let body = matches!(req.body, Body::File { .. } | Body::Multipart { .. });
        if !body && req.method != "NATS" {
            return;
        }
        if let Some((host, files)) = uploads::chosen(path, &req.resolved(vars).0) {
            self.ws.allow_uploads(&host, &files);
        }
    }

    /// The upload dialog's Allow: those files may go to that host from now on.
    pub fn allow_upload(&mut self) {
        let Some(Dialog::Upload(ask)) = self.dialog.take() else {
            return;
        };
        self.ws.allow_uploads(&ask.host, &ask.files);
        ask.yes();
    }

    /// Shows the next upload to ask about, when nothing else is being asked.
    fn next_ask(&mut self) {
        if matches!(&self.dialog, Some(Dialog::Upload(ask)) if ask.over()) {
            self.dialog = None;
        }
        while self.dialog.is_none()
            && let Some(ask) = self.asks.pop_front()
        {
            match ask.over() {
                true => ask.yes(),
                false => self.dialog = Some(Dialog::Upload(ask)),
            }
        }
    }

    /// Streams skip scripts: pre-request/tests are per-response, a stream has no single response.
    pub fn connect(&mut self, repaint: &Repaint) {
        let Some(open) = &self.open else { return };
        let (method, url) = (&open.draft.method, redact(&open.draft.url));
        log::info!("connect {method} {url}");
        let all_vars = self.all_vars();
        let (req, _) = open.draft.resolved(&all_vars);
        if req.method == "NATS" {
            self.allow_picked(&open.path, &open.draft, &all_vars);
        }
        let asker = self.asker(repaint);
        let socketio = req.method == "SOCKETIO";
        let grpc = (req.method == "GRPC").then(|| {
            (
                crate::grpc::source(&req.proto, &req.url, &req.settings.import_paths),
                req.rpc.clone(),
            )
        });
        let sends = composes(&open.draft, &self.grpc_methods);
        let (out_tx, out_rx) = tokio::sync::mpsc::unbounded_channel();
        let (pub_tx, pub_rx) = tokio::sync::mpsc::unbounded_channel();
        let (nats_tx, nats_rx) = tokio::sync::mpsc::unbounded_channel();
        let outgoing = match (req.method.as_str(), sends) {
            ("MQTT", _) => Some(Outgoing::Mqtt(pub_tx)),
            ("NATS", _) => Some(Outgoing::Nats(nats_tx)),
            (_, true) => Some(Outgoing::Text(out_tx)),
            (_, false) => None,
        };
        let started = Instant::now();
        let log = Arc::new(std::sync::Mutex::new(Log::default()));
        let (cell, net, task_log, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            log.clone(),
            repaint.clone(),
        );
        let failed = t("Network settings: {}");
        let task = self.rt.spawn(async move {
            // A frame per message kept a core busy on a busy stream (WARP draws on the
            // CPU): messages show within a quarter second, opening and closing at once.
            let emit = |e: Event| {
                let now = matches!(e, Event::Open(_) | Event::Closed(_) | Event::Error(_));
                task_log.lock().unwrap().push(started.elapsed(), e);
                match now {
                    true => repaint.now(),
                    false => repaint.after(BATCHED),
                }
            };
            let tls = net.0.clone();
            match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(client) => {
                    let run = stream::connect(client, tls, req, out_rx, pub_rx, nats_rx, emit);
                    asker.scope(run).await
                }
                Err(e) => emit(Event::Error(fill(failed, &[&e]))),
            }
        });
        self.compose.error.clear();
        self.stream = Some(StreamSession {
            path: open.path.clone(),
            started,
            opened: std::time::SystemTime::now(),
            log,
            selected: None,
            outgoing,
            grpc,
            socketio,
            live: true,
            filter: LogFilter::default(),
            abort: task.abort_handle(),
        });
    }

    /// Sends the repeated request when its time has come and the last send is back.
    pub fn tick_repeat(&mut self, repaint: &Repaint) {
        let Some(r) = &mut self.repeat else { return };
        if self.open.as_ref().map(|o| &o.path) != Some(&r.path) {
            self.repeat = None;
            return;
        }
        // The answer to the last one wakes this up again.
        if self.dialog.is_some() || self.pending.iter().any(|p| p.path == r.path) {
            return;
        }
        let now = Instant::now();
        if now < r.next {
            repaint.after(r.next - now);
            return;
        }
        r.next = now + r.every;
        self.send(repaint, None);
    }

    pub fn receive(&mut self, repaint: &Repaint) {
        if let Some(s) = self.stream.as_mut().filter(|s| s.live)
            && s.log.lock().unwrap().ended
        {
            s.live = false;
            s.outgoing = None;
        }
        while let Ok(msg) = self.rx.try_recv() {
            let (path, outcome) = match msg {
                Msg::Status(s) => {
                    self.status = s;
                    continue;
                }
                Msg::RunItem(id, item) => {
                    if let Some(run) = self
                        .runner
                        .as_mut()
                        .and_then(|r| r.run.as_mut())
                        .filter(|r| r.id == id)
                    {
                        run.push(item);
                    }
                    continue;
                }
                Msg::RunDone(id, env, globals) => {
                    // Persist chained variables even if the runner pane was closed meanwhile.
                    self.apply_changes(env, globals);
                    self.save_cookies();
                    self.save_tokens();
                    if let Some(run) = self
                        .runner
                        .as_mut()
                        .and_then(|r| r.run.as_mut())
                        .filter(|r| r.id == id)
                    {
                        run.finished = Some(run.started.elapsed());
                    }
                    continue;
                }
                Msg::Upload(ask) => {
                    self.asks.push_back(ask);
                    continue;
                }
                Msg::Schema(url, result) => {
                    if self.explorer.url == url {
                        self.explorer.schema = Some(result);
                        self.explorer.loading = false;
                    }
                    continue;
                }
                Msg::Reflected(result) => {
                    // The picker asks again, and this time finds them.
                    self.grpc_methods = None;
                    self.status = match result {
                        Ok(n) => tf("The server has {} services (gRPC reflection)", &[&n]),
                        Err(e) => e,
                    };
                    continue;
                }
                Msg::Latest(result) => {
                    self.update = match result {
                        Ok(release) if crate::update::is_newer(&release.version) => {
                            if self.updates.install && release.archive.is_some() {
                                self.install_update(release, repaint);
                                continue;
                            }
                            Update::Available(release)
                        }
                        Ok(_) => Update::UpToDate,
                        // Only Settings shows it: offline is no news.
                        Err(e) => Update::Failed(e),
                    };
                    continue;
                }
                Msg::Installed(release, result) => {
                    self.update = match result {
                        Ok(()) => Update::Installed(release.version),
                        Err(e) => Update::Failed(format!("{}: {e}", release.version)),
                    };
                    continue;
                }
                Msg::Synced(result) => {
                    use crate::sync::Outcome;
                    self.syncing = false;
                    let repo = self.remote.path();
                    match result {
                        Ok(Outcome::Synced {
                            pulled: 0,
                            pushed: 0,
                        }) => {
                            if !self.sync_auto {
                                self.status = tf("In step with {}", &[&repo]);
                            }
                        }
                        Ok(Outcome::Synced { pulled, pushed }) => {
                            self.status = tf(
                                "Synced with {}: {} files came in, {} went out",
                                &[&repo, &pulled, &pushed],
                            );
                            if pulled > 0 {
                                self.refresh_from_disk();
                                // The clients hold the jar and `auth` the tokens: both take
                                // in what the sync merged into the workspace.
                                let kept = self.ws.load_cookies();
                                match kept.and_then(|c| Ok((c, self.ws.load_tokens()?))) {
                                    Ok((cookies, tokens)) => {
                                        self.cookies.reload(&cookies);
                                        self.saved_cookies = Some(cookies);
                                        crate::auth::replace(&tokens);
                                    }
                                    Err(e) => self.fail(tf("Sync: {}", &[&e])),
                                }
                            }
                        }
                        Ok(Outcome::Conflicts(paths)) => {
                            self.dialog = Some(Dialog::RemoteConflict(paths));
                        }
                        Err(e) => self.fail(tf("Sync: {}", &[&e])),
                    }
                    continue;
                }
                Msg::Response(path, outcome) => (path, *outcome),
            };
            if let Some(i) = self.pending.iter().position(|p| p.path == path) {
                let sent = self.pending.remove(i);
                let (method, url) = (&sent.request.method, redact(&sent.request.url));
                match &outcome.response {
                    Ok(r) => {
                        let (ms, size) = (r.elapsed.as_millis(), r.body.len());
                        log::info!("{method} {url}: {} in {ms} ms, {size} B", r.status);
                    }
                    Err(e) => {
                        log::warn!("{method} {url}: {}", redact(e));
                        // In the status bar too: the response pane shows only the open tab's.
                        // The next Send clears it, as it clears any status.
                        let name = self.ws.display_name(&path);
                        self.fail(format!("{name}: {}", failure_line(e)));
                    }
                }
                self.record_history(sent, &outcome);
            }
            // Variable writes apply even if the user switched away meanwhile.
            self.apply_changes(outcome.env, outcome.globals);
            self.save_cookies();
            self.save_tokens();
            if !outcome.tests.is_empty() {
                let passed = outcome.tests.iter().filter(|t| t.passed).count();
                self.status = tf("Tests: {}/{} passed", &[&passed, &outcome.tests.len()]);
            }
            let failed = outcome.response.is_err() || outcome.tests.iter().any(|t| !t.passed);
            let to_tests = failed && !outcome.tests.is_empty();
            let past = match &outcome.response {
                Ok(r) if self.forget_responses => {
                    self.statuses.insert(path.clone(), r.status);
                    None
                }
                Ok(r) => {
                    self.statuses.insert(path.clone(), r.status);
                    (self.ws.add_response(&path, r))
                        .inspect_err(|e| self.fail(tf("Keeping the response: {}", &[&e])))
                        .ok()
                }
                Err(_) => None,
            };
            let shown = || Shown {
                result: outcome.response.map(|r| shown_view(r, &self.raw_types)),
                tests: outcome.tests,
                logs: outcome.logs,
                past,
            };
            // Kept only while the request has a tab: bodies can be MBs and RAM is the constraint.
            if self.open.as_ref().is_some_and(|o| o.path == path) {
                // The tab being read stays, as in Postman: resending to watch a header is
                // common. One this response lacks falls back to the body in `response_ui`.
                if to_tests {
                    self.resp_tab = RespTab::Tests;
                }
                let mut next = shown();
                // So are the filter and the find: a resend is mostly to watch that part change.
                if let Some(Shown {
                    result: Ok(old), ..
                }) = self.response.take()
                    && let Ok(view) = &mut next.result
                {
                    if view.other.is_some() && !old.filter.is_empty() {
                        view.filter = old.filter;
                        view.apply_filter();
                    }
                    let Find {
                        open,
                        query,
                        case,
                        word,
                        regex,
                        ..
                    } = old.find;
                    view.find = Find {
                        open,
                        query,
                        case,
                        word,
                        regex,
                        ..Default::default()
                    };
                }
                self.response = Some(next);
            } else if let Some(t) = self.tabs.iter_mut().find(|t| t.path == path)
                && let Some(p) = &mut t.parked
            {
                p.keep(Some(shown()));
            }
        }
        self.next_ask();
    }

    /// The port set (9090 at first, as Proxyman's) when free, so an app's proxy setting
    /// holds across restarts. On 127.0.0.1 only unless other devices are let in: what
    /// reaches it goes out with this machine's network settings.
    pub fn start_capture(&mut self, repaint: &Repaint) {
        let view = (self.capture).get_or_insert_with(|| capture_view(repaint, &self.ws));
        let (open, wanted) = (view.open, view.port);
        let host = if open { "0.0.0.0" } else { "127.0.0.1" };
        let bound = self.rt.block_on(async {
            match tokio::net::TcpListener::bind((host, wanted)).await {
                Ok(l) => Ok(l),
                Err(_) => tokio::net::TcpListener::bind((host, 0)).await,
            }
        });
        let (port, listener) = match bound.and_then(|l| Ok((l.local_addr()?.port(), l))) {
            Ok(l) => l,
            Err(e) => return self.fail(tf("Capture: {}", &[&e])),
        };
        if port != wanted {
            // An app set to the port it asked for would miss everything: told, not quiet.
            self.status = tf(
                "Port {} is taken: capturing on {} instead",
                &[&wanted, &port],
            );
        }
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let view = (self.capture).get_or_insert_with(|| capture_view(repaint, &self.ws));
        let (cell, net, tx, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            repaint.clone(),
        );
        let (flows, controls) = (view.flows.clone(), view.controls.clone());
        let failed = t("Capture: {}");
        let task = self.rt.spawn(async move {
            // Through the proxy chosen for requests: a VDI may have no other way out.
            match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(clients) => {
                    crate::capture::serve(listener, clients.clone(), flows, controls).await;
                }
                // The pane sees the task ended and offers Start again.
                Err(e) => {
                    let _ = tx.send(Msg::Status(fill(failed, &[e])));
                    repaint.now();
                }
            }
        });
        view.server = Some(Listening {
            addr,
            lan: open.then(crate::capture::lan_ip).flatten(),
            abort: task.abort_handle(),
        });
    }

    /// Port 3000 when free, so a frontend can keep one base URL across restarts.
    pub fn start_mock(&mut self, dir: PathBuf, repaint: &Repaint) {
        let requests = self.ws.load_requests_in(&dir, None).unwrap_or_default();
        if !requests.iter().any(|(_, r)| !r.examples.is_empty()) {
            self.status = t("Nothing to mock yet: send a request, then \"Save as example\"").into();
            return;
        }
        self.mock = None;
        let bound = self.rt.block_on(async {
            match tokio::net::TcpListener::bind("127.0.0.1:3000").await {
                Ok(l) => Ok(l),
                Err(_) => tokio::net::TcpListener::bind("127.0.0.1:0").await,
            }
        });
        let listener = match bound.and_then(|l| Ok((l.local_addr()?, l))) {
            Ok(l) => l,
            Err(e) => return self.fail(tf("Mock server: {}", &[&e])),
        };
        let (addr, listener) = listener;
        let folder = if dir == self.ws.collections() {
            t("all collections").to_owned()
        } else {
            store::folder_name(&self.ws.collections(), &dir)
        };
        let (tx, repaint, logged) = (self.tx.clone(), repaint.clone(), t("Mock: {}"));
        let log = move |line: String| {
            let _ = tx.send(Msg::Status(fill(logged, &[&line])));
            // A load test against the mock is thousands of lines a second.
            repaint.after(BATCHED);
        };
        let task = self
            .rt
            .spawn(crate::mock::serve(self.ws.clone(), dir, listener, log));
        let url = format!("http://{addr}");
        self.status = tf("Mock server for {} at {}", &[&folder, &url]);
        self.mock = Some(MockServer {
            url,
            folder,
            abort: task.abort_handle(),
        });
    }

    /// Introspects the open request's endpoint with its own headers and auth.
    pub fn fetch_schema(&mut self, repaint: &Repaint) {
        let Some(open) = &self.open else {
            return;
        };
        let (mut req, _) = open.draft.resolved(&self.all_vars());
        req.method = "POST".into();
        req.body = Body::GraphQL {
            query: graphql::INTROSPECTION.into(),
            variables: String::new(),
        };
        self.explorer.url = req.url.clone();
        self.explorer.loading = true;
        let (cell, net, tx, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            repaint.clone(),
        );
        let failed = t("Network settings: {}");
        self.rt.spawn(async move {
            let url = req.url.clone();
            let result = match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(client) => match runner::send(client, req).await {
                    Ok(r) if (200..300).contains(&r.status) => graphql::parse(&r.body),
                    Ok(r) => Err(format!(
                        "HTTP {} {}\n{}",
                        r.status,
                        r.reason,
                        clip(&r.body, 300)
                    )),
                    Err(e) => Err(e),
                },
                Err(e) => Err(fill(failed, &[&e])),
            };
            let _ = tx.send(Msg::Schema(url, result));
            repaint.now();
        });
    }

    pub fn reflect(&mut self, repaint: &Repaint) {
        let Some(open) = &self.open else {
            return;
        };
        let (req, _) = open.draft.resolved(&self.all_vars());
        self.status = t("Asking the server for its methods…").into();
        let (cell, net, tx, repaint) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            repaint.clone(),
        );
        let failed = t("Network settings: {}");
        self.rt.spawn(async move {
            let result = match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(client) => match client.grpc_for(&req.settings, &req.url) {
                    Ok(grpc) => crate::grpc::reflect(&grpc, &req).await,
                    Err(e) => Err(fill(failed, &[&e])),
                },
                Err(e) => Err(fill(failed, &[&e])),
            };
            let _ = tx.send(Msg::Reflected(result));
            repaint.now();
        });
    }

    /// Variables are resolved once up front: every virtual user sends the identical request.
    pub fn start_load(&mut self, repaint: &Repaint) {
        let (Some(open), Some(view)) = (&self.open, &self.load) else {
            return;
        };
        let all_vars = self.all_vars();
        self.allow_picked(&open.path, &open.draft, &all_vars);
        let (req, _) = open.draft.resolved(&all_vars);
        let asker = self.asker(repaint);
        let stats = Arc::new(std::sync::Mutex::new(Stats::default()));
        let (vus, secs) = (view.vus, view.secs);
        let (cell, net, tx, s) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
            self.tx.clone(),
            stats.clone(),
        );
        let repaint = repaint.clone();
        let failed = t("Network settings: {}");
        let task = self.rt.spawn(async move {
            match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(client) => {
                    let secs = Duration::from_secs(secs);
                    let run = loadtest::run(client.clone(), req, vus, secs, s);
                    asker.scope(run).await
                }
                Err(e) => {
                    let _ = tx.send(Msg::Status(fill(failed, &[&e])));
                    let mut s = s.lock().unwrap();
                    s.finished = Some(s.started.elapsed());
                }
            }
            repaint.now();
        });
        let view = self.load.as_mut().unwrap();
        view.stats = Some(stats);
        if let Some(old) = view.abort.replace(task.abort_handle()) {
            old.abort();
        }
    }

    /// The runner's Run, or with `again` its Run again: what the shown results ran, though
    /// the pane changed since.
    pub fn run(&mut self, repaint: &Repaint, again: bool) {
        let Some(view) = &self.runner else { return };
        let setup = match (again, &view.run) {
            (true, Some(run)) => run.setup.clone(),
            _ => view.setup(),
        };
        self.start_run(repaint, setup);
    }

    /// "Folder/Request" relative to the collections root, without the extension.
    pub fn start_run(&mut self, repaint: &Repaint, setup: RunSetup) {
        let Some(view) = &self.runner else { return };
        let mut requests = Vec::new();
        let mut error = String::new();
        let loaded = (self.ws).load_requests(&setup.paths, self.active_env.as_deref());
        for (path, loaded) in setup.paths.iter().zip(loaded) {
            match loaded {
                Ok((name, req)) => {
                    let vars = runner::scoped(&self.globals, &self.vars, &req.inherited.vars);
                    self.allow_picked(path, &req, &vars);
                    requests.push((name, req));
                }
                Err(e) => error = e,
            }
        }
        let data = match setup.data_path.trim() {
            "" => Ok(Vec::new()),
            p => runner::load_data(Path::new(p)).and_then(|rows| {
                if rows.is_empty() {
                    Err(tf("{}: no data rows", &[&p]))
                } else {
                    Ok(rows)
                }
            }),
        };
        let data = match data {
            Ok(d) => d,
            Err(e) => {
                error = e;
                Vec::new()
            }
        };
        if requests.is_empty() && error.is_empty() {
            error = match view.order.is_empty() {
                true => t("No requests to run here."),
                false => t("Tick the requests to run."),
            }
            .into();
        }
        let asker = self.asker(repaint);
        let view = self.runner.as_mut().expect("runner open");
        view.error = error;
        if !view.error.is_empty() {
            return;
        }
        if self.open.as_ref().is_some_and(Open::dirty) {
            self.status =
                t("Note: the runner uses saved files; unsaved edits are not included.").into();
        }
        let count = if data.is_empty() {
            setup.iterations.max(1)
        } else {
            data.len()
        };
        let plan = RunPlan {
            requests,
            data,
            iterations: setup.iterations,
            delay: Duration::from_millis(setup.delay_ms),
            bail: setup.bail,
            options: setup.options.clone(),
        };
        let total = plan.requests.len() * count;

        self.next_run_id += 1;
        let id = self.next_run_id;
        let (cell, net) = (
            self.client.clone(),
            (self.network.clone(), self.cookies.clone()),
        );
        let vars = Vars {
            env: self.vars.clone(),
            globals: self.globals.clone(),
            data: HashMap::new(),
        };
        let (tx, repaint) = (self.tx.clone(), repaint.clone());
        let failed = t("Network settings: {}");
        let task = self.rt.spawn(async move {
            let client = match cell
                .get_or_init(|| net::build_client_with_jar(net.0, net.1))
                .await
            {
                Ok(c) => c.clone(),
                Err(e) => {
                    let _ = tx.send(Msg::Status(fill(failed, &[&e])));
                    let _ = tx.send(Msg::RunDone(id, Changes::new(), Changes::new()));
                    repaint.now();
                    return;
                }
            };
            let (item_tx, item_repaint) = (tx.clone(), repaint.clone());
            let run = runner::run_collection(client, plan, vars, move |item| {
                let _ = item_tx.send(Msg::RunItem(id, item));
                item_repaint.after(BATCHED);
            });
            let ran = asker.scope(run).await;
            let (env, globals) = ran.unwrap_or_else(|e| {
                let _ = tx.send(Msg::Status(fill(failed, &[&e])));
                Default::default()
            });
            let _ = tx.send(Msg::RunDone(id, env, globals));
            repaint.now();
        });
        view.run = Some(RunState {
            id,
            started: Instant::now(),
            finished: None,
            total,
            items: VecDeque::new(),
            done: 0,
            failed: 0,
            tests: (0, 0),
            setup,
            open: None,
            abort: task.abort_handle(),
        });
    }
}

/// How long what arrives in bulk (stream messages, run results, mock log lines) waits to be
/// drawn, so a burst is one frame, not one each.
pub const BATCHED: Duration = Duration::from_millis(250);

/// The capture pane's state, from when it first shows: Decrypt HTTPS can be set before
/// the first Start. The rules are the workspace's.
pub fn capture_view(repaint: &Repaint, ws: &Workspace) -> CaptureView {
    let repaint = repaint.clone();
    let rules = serde_json::from_str(&ws.load_capture_rules()).unwrap_or_default();
    let controls = crate::capture::Controls {
        rules: std::sync::Mutex::new(rules),
        ..Default::default()
    };
    CaptureView {
        // Flows come in bursts: one frame for a burst.
        flows: crate::capture::Flows::new(move || repaint.after(BATCHED)),
        server: None,
        filter: String::new(),
        picked: None,
        shown_as: BytesView::Auto,
        controls: Arc::new(controls),
        system: false,
        open: ws.load_capture_open(),
        port: ws.load_capture_port(),
        conns_shown: false,
        conns: Default::default(),
        // This system's tab first.
        trust: if cfg!(windows) {
            1
        } else if cfg!(target_os = "macos") {
            0
        } else {
            2
        },
        ca_file: None,
        renewed: false,
    }
}

/// The client for updates and sync, from the ones the requests share.
async fn checked(
    cell: &SharedClient,
    (net, jar): (Network, Arc<crate::cookies::Jar>),
) -> Result<reqwest::Client, String> {
    let clients = cell.get_or_init(|| net::build_client_with_jar(net, jar));
    clients.await.as_ref().map_err(Clone::clone)?.checked()
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Mutex;

    use super::*;
    use crate::http::tests::read_request;
    use crate::update::{Edition, Release};

    /// Between apitool and GitHub with a certificate nobody trusts, answering as a new
    /// release: the proxy's URL, the certificate, and every request it could read.
    fn on_path() -> (String, String, Arc<Mutex<Vec<String>>>) {
        net::install_provider();
        let own = rcgen::generate_simple_self_signed(vec!["api.github.com".into()]).unwrap();
        let key = rustls::pki_types::PrivateKeyDer::try_from(own.signing_key.serialize_der());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![own.cert.der().clone()], key.unwrap())
            .unwrap();
        let config = Arc::new(config);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                read_request(&mut s);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
                let mut conn = rustls::ServerConnection::new(config.clone()).unwrap();
                let mut tls = rustls::Stream::new(&mut conn, &mut s);
                let head = read_request(&mut tls);
                if head.is_empty() {
                    continue;
                }
                let line = head.lines().next().unwrap_or_default().to_owned();
                log.lock().unwrap().push(line);
                let body =
                    r#"{"tag_name":"v999.0.0","html_url":"https://github.com/x","assets":[]}"#;
                let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length";
                let _ = write!(tls, "{head}: {}\r\n\r\n{body}", body.len());
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        });
        (url, own.cert.pem(), seen)
    }

    /// The keychain was locked when the window opened: once it opens, what this session
    /// signed in to joins the cookies and tokens kept, instead of replacing them.
    #[test]
    fn cookies_and_tokens_outlive_a_locked_keychain() {
        use crate::vault::REFUSES;
        if !cfg!(any(windows, target_os = "macos")) {
            return;
        }
        let dir = std::env::temp_dir().join(format!("apitool-locked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = crate::store::Workspace::open(dir.clone()).unwrap();
        let sign_in = |jar: &crate::cookies::Jar, host: &str| {
            let url = format!("http://{host}/").parse().unwrap();
            jar.set(&url, "sid", host).unwrap();
        };
        let earlier = crate::cookies::Jar::default();
        sign_in(&earlier, "earlier.test");
        ws.save_cookies(&earlier.to_json().unwrap()).unwrap();
        let token = r#"{"locked":{"token":"kept-t0ken","expires":4102444800,"refresh":null}}"#;
        ws.save_tokens(token).unwrap();

        REFUSES.set(true);
        let mut wb = Workbench::<(), ()>::new(ws, Edition::Egui);
        assert!(wb.failed.contains("not loaded"), "{}", wb.failed);
        wb.failed.clear();
        wb.save_cookies();
        assert_eq!(
            wb.failed, "",
            "nothing to save yet, after a response without cookies"
        );
        sign_in(&wb.cookies, "now.test");
        wb.save_cookies();
        assert!(wb.failed.contains("refused"), "{}", wb.failed);
        assert!(crate::auth::save(&wb.ws).is_err());

        REFUSES.set(false);
        wb.save_cookies();
        crate::auth::save(&wb.ws).unwrap();
        let hosts = |json: &str| -> Vec<String> {
            let rows = crate::cookies::Jar::from_json(json).rows();
            rows.into_iter().map(|r| r.domain).collect()
        };
        let kept = wb.ws.load_cookies().unwrap();
        assert_eq!(hosts(&kept), ["earlier.test", "now.test"]);
        assert!(wb.ws.load_tokens().unwrap().contains("kept-t0ken"));

        REFUSES.set(true);
        wb.failed.clear();
        wb.save_cookies();
        assert_eq!(wb.failed, "", "a jar that didn't change isn't sealed again");

        let mut wb = Workbench::<(), ()>::new(wb.ws.clone(), Edition::Egui);
        REFUSES.set(false);
        wb.confirmed(super::super::dialogs::Doomed::Cookies);
        sign_in(&wb.cookies, "after.test");
        wb.save_cookies();
        let kept = wb.ws.load_cookies().unwrap();
        assert_eq!(hosts(&kept), ["after.test"], "Delete all took them too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// get_window is marked read-only: what it shows of a send has no secret in it, though a
    /// failed one names the URL, a script logs what it likes and a server may echo.
    #[test]
    fn get_window_gives_no_secret_away() {
        let dir = std::env::temp_dir().join(format!("apitool-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = crate::store::Workspace::open(dir.clone()).unwrap();
        let secrets = [("token", "s3cret"), ("flag", "on"), ("none", "")];
        let secrets = secrets.map(|(k, v)| crate::model::KeyValue::new(k, v));
        ws.save_env(Some("dev"), &[], &secrets).unwrap();
        let mut wb = Workbench::<(), ()>::new(ws, Edition::Egui);
        let failed = "error sending request for url (http://h.test/bots3cret/?key=s3%63ret)";
        wb.response = Some(Shown {
            result: Err(failed.into()),
            tests: Vec::new(),
            logs: Vec::new(),
            past: None,
        });
        let error = &wb.window_state()["response"]["error"];
        let want = "error sending request for url (http://h.test/bot•••/?…)";
        assert_eq!(error, want);

        let event = crate::mcp::event_json(Duration::ZERO, &Event::Error(failed.into()));
        let mut shown = serde_json::json!({ "logs": ["got s3cret"], "events": [event],
            "headers": [["x-echo", "s3cret"]], "status": 200 });
        crate::mcp::mask(&mut shown, &["s3cret".into()]);
        assert_eq!(
            shown,
            serde_json::json!({ "logs": ["got •••"],
                "events": [{ "ms": 0, "kind": "error", "text": want }],
                "headers": [["x-echo", "•••"]], "status": 200 })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// "Skip TLS certificate verification" is for the requests: what replaces apitool's own
    /// programs, and the sync's token, never go by a certificate nobody vouches for.
    #[test]
    fn regression_fb20261231c_updates_and_sync_always_check_the_certificate() {
        let (proxy_url, cert, seen) = on_path();
        let dir = std::env::temp_dir().join(format!("apitool-on-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ca = dir.join("ca.pem");
        std::fs::write(&ca, cert).unwrap();
        let repaint = Repaint::new(|_| ());
        // What each of the three did, with the requests that got as far as being read.
        let ask = |ca_file: String| {
            let ws = crate::store::Workspace::open(dir.join("ws")).unwrap();
            ws.set_sync_secret(crate::store::SYNC_TOKEN, "ghp_CANARY")
                .unwrap();
            let mut wb = Workbench::<(), ()>::new(ws, Edition::Egui);
            wb.network = Network {
                proxy: net::ProxyMode::Manual,
                proxy_url: proxy_url.clone(),
                insecure: true,
                ca_file,
                ..Default::default()
            };
            let wait = |wb: &mut Workbench<(), ()>, busy: fn(&Workbench<(), ()>) -> bool| {
                let start = Instant::now();
                while busy(wb) {
                    assert!(start.elapsed() < Duration::from_secs(30), "no answer");
                    std::thread::sleep(Duration::from_millis(10));
                    wb.receive(&repaint);
                }
                std::mem::take(&mut *seen.lock().unwrap())
            };
            wb.updates.install = false;
            wb.check_updates(&repaint);
            let mut read = vec![wait(&mut wb, |wb| matches!(wb.update, Update::Checking))];
            if read[0].is_empty() {
                let why = matches!(&wb.update, Update::Failed(e) if e.contains("certificate"));
                assert!(why, "the reason is told");
            }
            let release = Release {
                version: "999.0.0".into(),
                page: String::new(),
                archive: Some("https://api.github.com/apitool.tar.gz".into()),
            };
            wb.install_update(release, &repaint);
            read.push(wait(&mut wb, |wb| {
                matches!(wb.update, Update::Installing(_))
            }));
            assert!(matches!(wb.update, Update::Failed(_)), "nothing to install");
            wb.remote.repo = "o/n".into();
            wb.start_sync(&repaint, None);
            read.push(wait(&mut wb, |wb| wb.syncing));
            let plain = wb.client.get().unwrap().as_ref().unwrap().http.clone();
            let get = async move { plain.get("https://api.github.com/mine").send().await };
            assert!(wb.rt.block_on(get).is_ok(), "requests still go");
            read.push(std::mem::take(&mut *seen.lock().unwrap()));
            read
        };
        let read = ask(String::new());
        assert_eq!(read[..3], [const { Vec::<String>::new() }; 3], "{read:?}");
        assert_eq!(read[3], ["GET /mine HTTP/1.1"]);
        let read = ask(ca.display().to_string());
        assert!(
            read.iter().all(|r| !r.is_empty()),
            "the CA file and proxy: {read:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
