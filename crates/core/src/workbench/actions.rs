//! What the window does when asked: opening and closing tabs, saving, environments, importing and exporting, the capture's system proxy, folder pages, the runner.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::Workbench;
use super::dialogs::{Dialog, Doomed, EnvEditor, FolderEditor, NameKind, Named, Next};
use super::editor::Format;
use super::mcp::reach;
use super::open::{MAX_PARKED_RESPONSE, Open, Parked, Tab};
use super::response::{Shown, external_type, media_type, shown_view};
use super::runner::{RunState, RunnerView, run_order, tree_requests};
use super::switcher::{Go, switch_targets};
use super::tabs::{FolderTab, ReqTab};
use super::tasks::{McpHost, Pending};
use super::text::{human_size, leaf_name};
use crate::cookies::Jar;
use crate::i18n::{t, tf};
use crate::logfile::redact;
use crate::model::{Example, Inherited, KeyValue, Request, Source};
use crate::net;
use crate::runner::{self, Outcome};
use crate::script::Changes;
use crate::store::{self, HistoryEntry, Node, State, Synced};
use crate::stream::Event;

impl<I, U> Workbench<I, U> {
    /// Offers Downloads/<request name>.<extension from the content type>.
    pub fn ask_save_body(&mut self) {
        let Some(Ok(view)) = self.response.as_ref().map(|s| &s.result) else {
            return;
        };
        let content_type = (view.head.headers.iter())
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map_or("", |(_, v)| v.as_str());
        let ext = match content_type {
            c if c.contains("json") => "json",
            c if c.contains("xml") => "xml",
            c if c.contains("html") => "html",
            c if c.contains("pdf") => "pdf",
            c if c.starts_with("text/") => "txt",
            // image/png, image/svg+xml…
            c if c.starts_with("image/") => c[6..].split([';', '+']).next().unwrap_or("bin"),
            _ => "bin",
        };
        let name = self.open.as_ref().map(Open::name).unwrap_or_default();
        let file = format!("{}.{ext}", crate::store::safe_name(&name));
        self.dialog = Some(Dialog::SaveBody {
            path: self.downloads().join(file).display().to_string(),
            error: String::new(),
            download: false,
        });
    }

    /// Before Send, so no content type yet: the URL's file name if it has one
    /// (`/files/report.pdf`), else the request's name.
    pub fn ask_save_as(&mut self) {
        let Some(open) = &self.open else { return };
        let kind = NameKind::SaveAs {
            old: open.path.clone(),
            folder: (open.path.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| self.ws.collections()),
        };
        self.dialog = Some(Dialog::name(kind, format!("{} copy", open.name())));
    }

    pub fn ask_download(&mut self) {
        let Some(open) = &self.open else { return };
        let url = open.draft.url.split(['?', '#']).next().unwrap_or("");
        let last = url.rsplit('/').next().unwrap_or("");
        let file = match last.contains('.') && !last.contains("{{") {
            true => crate::store::safe_name(last),
            false => crate::store::safe_name(&open.name()),
        };
        self.dialog = Some(Dialog::SaveBody {
            path: self.downloads().join(file).display().to_string(),
            error: String::new(),
            download: true,
        });
    }

    pub fn downloads(&self) -> PathBuf {
        let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
        (home.map(|h| PathBuf::from(h).join("Downloads")))
            .filter(|d| d.is_dir())
            .unwrap_or_else(|| self.ws.root.clone())
    }

    /// HTML and PDF aren't drawn here: the browser (or the system's PDF viewer) shows them
    /// from a temp file, so an HTML page's relative links and assets won't load.
    pub fn open_external(&mut self) {
        let Some(Ok(view)) = self.response.as_ref().map(|s| &s.result) else {
            return;
        };
        let Some(ext) = external_type(&view.head) else {
            return;
        };
        let dir = store::cache_dir();
        let path = dir.join(format!("apitool-response.{ext}"));
        let body = view.head.bytes.as_deref().unwrap_or(view.raw().as_bytes());
        let opened = (store::create_dir(&dir).and_then(|()| std::fs::write(&path, body)))
            .map_err(|e| e.to_string())
            .and_then(|()| crate::auth::open_browser(&path.display().to_string()));
        if let Err(e) = opened {
            self.fail(e);
        }
    }

    pub fn save_state(&self) {
        self.ws.save_state(&State {
            active_env: self.active_env.clone(),
            open: self.open.as_ref().map(|o| o.path.clone()),
            tabs: self.tabs.iter().map(|t| t.path.clone()).collect(),
            network: self.network.clone(),
            code_lang: self.code_lang.clone(),
            wrap_response: self.wrap_response,
            stacked: !self.side_by_side,
            hide_sidebar: self.hide_sidebar,
            hide_response: self.hide_response,
            env_colors: self.env_colors.clone(),
            recent_filters: self.recent_filters.clone(),
            raw_types: self.raw_types.clone(),
            gql_replace: self.explorer.replace,
            gql_blank: self.explorer.blank,
            run_orders: self.run_orders.clone(),
            run_options: self.run_options.clone(),
            appearance: self.appearance.clone(),
            log_level: self.log_level,
            forget_responses: self.forget_responses,
            copied: self.copied.clone(),
            updates: self.updates.clone(),
            mcp_window: self.mcp_window,
            mcp_bind_host: self.mcp_bind_host.clone(),
            mcp_bind_port: self.mcp_bind_port,
            mcp_addr: (self.mcp_host()).map_or(String::new(), |h| reach(h.addr).to_string()),
            mcp_token: self.mcp_host().map(|h| h.token.clone()).unwrap_or_default(),
            remote: self.remote.clone(),
        });
    }

    pub fn mcp_host(&self) -> Option<&McpHost> {
        self.mcp.as_ref().and_then(|m| m.as_ref().ok())
    }

    pub fn stop_mcp(&mut self) {
        if let Some(Ok(host)) = self.mcp.take() {
            host.stop.store(true, Ordering::Relaxed);
            // Wakes the thread from accept() to see the flag.
            let _ = std::net::TcpStream::connect(reach(host.addr));
        }
    }

    /// Opens `path` in a tab; `request`, if given, becomes its unsaved edits.
    pub fn open_for_mcp(&mut self, args: &serde_json::Value) -> Result<(), String> {
        let name = args["path"].as_str().ok_or("missing `path`")?;
        let path = self.ws.request_path(name)?;
        if !self.ws.exists(&path) {
            return Err(format!("no request at \"{name}\""));
        }
        self.activate(path.clone(), true);
        let open = (self.open.as_mut())
            .filter(|o| o.path == path)
            .ok_or_else(|| self.status.clone())?;
        if let Some(inline) = args.get("request").filter(|r| !r.is_null()) {
            let mut req: Request =
                serde_json::from_value(inline.clone()).map_err(|e| format!("request: {e}"))?;
            req.method = req.method.trim().to_uppercase();
            req.sync_params();
            req.inherited = open.draft.inherited.clone();
            // An agent edits the URL, headers or body; leaving out the name isn't renaming.
            if req.name.is_empty() {
                req.name = open.draft.name.clone();
            }
            open.draft = req;
        }
        Ok(())
    }

    /// The window as `get_window` reports it: what the user sees of the open request. That
    /// tool is marked read-only, so no secret's value is in it: an error names the URL it
    /// was filled into, a script may log it and a server send it back.
    pub fn window_state(&self) -> serde_json::Value {
        use serde_json::{Value, json};
        let open = self.open.as_ref();
        let mut response = match &self.response {
            Some(Shown {
                result: Ok(view),
                tests,
                logs,
                ..
            }) => {
                let head = &view.head;
                let body = view.unfiltered.as_deref().unwrap_or(&view.text);
                json!({
                    "status": head.status,
                    "reason": head.reason,
                    "time_ms": head.elapsed.as_millis() as u64,
                    "headers": head.headers,
                    "body": crate::mcp::cut(body, crate::mcp::MAX_BODY),
                    "tests": tests,
                    "logs": logs,
                })
            }
            Some(Shown { result: Err(e), .. }) => json!({ "error": redact(e) }),
            None => Value::Null,
        };
        let mut stream = (self.stream.as_ref())
            .filter(|s| open.is_some_and(|o| o.path == s.path))
            .map(|s| {
                let log = s.log.lock().unwrap();
                let latest = log.events.iter().rev().take(50).rev();
                let events: Vec<Value> = latest
                    .map(|(at, e)| crate::mcp::event_json(*at, e))
                    .collect();
                json!({ "connected": s.live, "events": events })
            });
        // Sent from any environment, not only the active one. Shorter ones are in any text.
        let envs = std::iter::once(None).chain(self.envs.iter().map(|e| Some(e.as_str())));
        let secrets: Vec<String> = (envs.filter_map(|env| self.ws.load_env(env).ok()))
            .flat_map(|(_, secret)| secret.into_iter().map(|kv| kv.value))
            .filter(|value| value.trim().len() >= 4)
            .collect();
        crate::mcp::mask(&mut response, &secrets);
        stream
            .iter_mut()
            .for_each(|s| crate::mcp::mask(s, &secrets));
        json!({
            "tabs": self.tabs.iter().map(|t| self.ws.display_name(&t.path)).collect::<Vec<_>>(),
            "open": open.map(|o| self.ws.display_name(&o.path)),
            "unsaved": open.is_some_and(|o| o.dirty()),
            "request": open.map(|o| &o.draft),
            "environment": self.active_env,
            "sending": open.is_some_and(|o| self.pending.iter().any(|p| p.path == o.path)),
            "asking_to_upload": match &self.dialog {
                Some(Dialog::Upload(ask)) => json!({ "host": ask.host, "files": ask.files }),
                _ => Value::Null,
            },
            "response": response,
            "stream": stream,
        })
    }

    pub fn set_env(&mut self, name: Option<String>) {
        self.active_env = name;
        self.reload_vars();
        self.save_state();
    }

    /// Re-reads globals and the active environment from disk. A broken file is shown in
    /// the status bar instead of quietly leaving every variable undefined.
    pub fn reload_vars(&mut self) {
        let mut load = |env: Option<&str>| {
            self.ws.env_vars(env).unwrap_or_else(|e| {
                let e = tf("Variables not loaded: {}", &[&e]);
                (self.status, self.failed) = (e.clone(), e);
                HashMap::new()
            })
        };
        let globals = load(None);
        let vars = self
            .active_env
            .clone()
            .map(|n| load(Some(&n)))
            .unwrap_or_default();
        (self.globals, self.vars) = (globals, vars);
        // The environment's headers, auth, scripts and settings come with its variables.
        self.refresh_inherited();
        let env = self.active_env.as_deref();
        let secret = |env| {
            self.ws
                .load_env(env)
                .map_or_else(|_| Vec::new(), |(_, s)| s)
        };
        let rows = secret(None)
            .into_iter()
            .chain(env.map(|e| secret(Some(e))).into_iter().flatten());
        self.secrets = rows.filter(|r| r.enabled).map(|r| r.key).collect();
    }

    pub fn reload(&mut self) {
        // A folder deleted, here or on disk, takes its page along.
        let shown = self.folder_editor().map(|ed| ed.dir.clone());
        self.folders.retain(|ed| self.ws.exists(&ed.dir));
        match shown.and_then(|dir| self.folders.iter().position(|ed| ed.dir == dir)) {
            Some(i) => self.folder_at = i,
            None => (self.folder_at, self.folder_shown) = (0, false),
        }
        self.set_tree(self.ws.tree());
        self.statuses = self.ws.last_statuses();
        self.envs = self.ws.env_names();
    }

    /// For the real app, not tests: clears what the last update left and checks for the
    /// next on the schedule chosen in Settings.
    pub fn auto_update(&mut self) {
        crate::update::clean_up(self.edition);
        self.auto_update = true;
    }

    /// The workspace folder's files and the database into step (`Workspace::sync`): on
    /// start, on leaving the window (about to commit) and coming back (maybe pulled), on
    /// close. Not while a remote sync pulls: it writes the tree file by file, and a look
    /// meanwhile pruned the files written after it read the folder, which the sync then
    /// pushed as deletions. It brings the two into step itself when it is done.
    pub fn sync(&mut self) {
        if self.syncing {
            return;
        }
        match self.ws.sync() {
            Ok(Synced::Imported) => {
                self.status = t("Read the changed workspace files").into();
                // May replace the status: an open request with unsaved edits is flagged.
                self.refresh_from_disk();
            }
            // Never over another dialog; the next look asks again.
            Ok(Synced::Conflict) if self.dialog.is_none() => self.dialog = Some(Dialog::Sync),
            Ok(_) => {}
            Err(e) => self.fail(tf("Workspace files not in step: {}", &[&e])),
        }
    }

    /// Picks up edits made outside the window (git pull, an MCP client, an editor) when the
    /// user comes back to it. Unsaved work is never replaced, only flagged.
    pub fn refresh_from_disk(&mut self) {
        self.reload();
        self.history = self.ws.load_history();
        if self
            .active_env
            .as_ref()
            .is_some_and(|e| !self.envs.contains(e))
        {
            self.active_env = None;
        }
        self.reload_vars();
        self.refresh_open();
    }

    /// The open request against its file: reloaded if it has no unsaved edits, else flagged.
    pub fn refresh_open(&mut self) {
        self.refresh_open_file();
        // After: a request read from disk has only what the folders give it.
        self.refresh_inherited();
    }

    pub fn refresh_open_file(&mut self) {
        let Some(open) = &mut self.open else {
            return;
        };
        match self.ws.load_request(&open.path) {
            // As saved, not as typed: an empty body picked in the editor reads back as none.
            Ok(disk) if disk.same_as(&open.saved) => {}
            Ok(disk) if !open.dirty() => {
                open.saved = disk.clone();
                open.draft = disk;
                self.status = tf("Reloaded {}: changed on disk", &[&open.name()]);
            }
            Ok(_) => {
                self.status = tf(
                    "{} changed on disk; saving will overwrite that change",
                    &[&open.name()],
                )
            }
            Err(_) if !self.ws.exists(&open.path) => {
                self.status = tf("{} was deleted on disk; Save recreates it", &[&open.name()])
            }
            Err(e) => self.fail(e),
        }
    }

    /// Folder and environment settings apply to the open request at once, unsaved edits
    /// or not: they aren't part of its file.
    pub fn refresh_inherited(&mut self) {
        let env = self.active_env.clone();
        for ed in &mut self.folders {
            match self.ws.inherited(&ed.dir, env.as_deref()) {
                // A folder above that read badly once (a git conflict) and is fixed now.
                Ok(parent) => (ed.parent, ed.error) = (parent, String::new()),
                Err(e) => ed.error = e,
            }
        }
        let Some(open) = &mut self.open else {
            return;
        };
        match self.ws.inherited(&open.path, env.as_deref()) {
            Ok(inherited) => {
                open.saved.inherited = inherited.clone();
                open.draft.inherited = inherited;
            }
            Err(e) => self.fail(e),
        }
    }

    pub fn tab_index(&self, path: &Path) -> Option<usize> {
        self.tabs.iter().position(|t| t.path == path)
    }

    /// Shows `path` in its tab, opening one if needed. A clean preview tab is reused, so
    /// clicking through the tree doesn't pile up tabs; `pin` makes the tab a normal one.
    pub fn activate(&mut self, path: PathBuf, pin: bool) {
        log::debug!("open {}", self.ws.key(&path));
        // The tree is at the request now, not at the folder clicked before.
        self.tree_folder = None;
        (self.runner_shown, self.capture_shown, self.folder_shown) = (false, false, false);
        let current = self.open.as_ref().map(|o| o.path.clone());
        let kinds = |app: &Self| (app.open.as_ref()).map(|o| ReqTab::of(&o.draft.method));
        let before = kinds(self);
        if current.as_ref() != Some(&path) {
            let from = current.as_ref().and_then(|p| self.tab_index(p));
            let parked = self.open.take().map(|open| {
                let mut p = Parked {
                    open,
                    response: None,
                    dropped: false,
                    load: self.load.take(),
                };
                p.keep(self.response.take());
                p
            });
            let clean = !parked.as_ref().is_some_and(|p| p.open.dirty());
            let reuse = from.filter(|&i| self.tabs[i].preview && clean);
            let to = match (self.tab_index(&path), reuse) {
                (Some(i), _) => i,
                (None, Some(i)) => {
                    self.tabs[i] = Tab::new(path.clone(), true);
                    i
                }
                (None, None) => {
                    let at = from.map_or(self.tabs.len(), |i| i + 1);
                    self.tabs.insert(at, Tab::new(path.clone(), true));
                    at
                }
            };
            // The tab left behind keeps its draft, response and load test (unless reused).
            if let (Some(f), Some(p)) = (from, parked)
                && self.tabs[f].path == p.open.path
            {
                self.tabs[f].parked = Some(p);
            }
            match self.tabs[to].parked.take() {
                Some(p) => {
                    (self.open, self.response, self.load) = (Some(p.open), p.response, p.load);
                    if p.dropped {
                        self.status = tf(
                            "The response was over {} and wasn't kept while the tab was in the background: send again to see it",
                            &[&human_size(MAX_PARKED_RESPONSE)],
                        );
                    }
                    self.refresh_open();
                    self.save_state();
                }
                None => {
                    self.force_open(path.clone());
                    if self.open.is_none() {
                        // Unreadable file: the status bar says why; go back to where we were.
                        self.tabs.remove(to);
                        if let Some(back) = current.filter(|p| self.tab_index(p).is_some()) {
                            self.activate(back, false);
                        }
                        return;
                    }
                }
            }
            // Another kind lands on its main tab (a gRPC call on Message, MQTT on Topics):
            // the tab read last, Headers say, was the other kind's. HTTP to HTTP keeps it.
            if let Some(now) = kinds(self).filter(|now| before != Some(*now)) {
                self.req_tab = now[0];
            }
        }
        if pin && let Some(i) = self.tab_index(&path) {
            self.tabs[i].preview = false;
        }
    }

    /// Editing turns a preview tab into a normal one, as in VS Code; so does using it: the
    /// next request clicked in the tree took the place of a live stream's tab (the stream
    /// went on, out of reach), a Send under way or a load test.
    pub fn pin_busy_tab(&mut self) {
        let busy = (self.open.as_ref()).filter(|o| {
            o.dirty()
                || self.stream.as_ref().is_some_and(|s| s.path == o.path)
                || self.pending.iter().any(|p| p.path == o.path)
                || self.load.is_some()
        });
        if let Some(i) = busy.and_then(|o| self.tab_index(&o.path)) {
            self.tabs[i].preview = false;
        }
    }

    /// The newest closed tab that still exists and isn't open again, back where it was.
    pub fn reopen_tab(&mut self) {
        while let Some((path, at)) = self.closed.pop() {
            if self.tab_index(&path).is_some() || !self.ws.exists(&path) {
                continue;
            }
            self.tabs
                .insert(at.min(self.tabs.len()), Tab::new(path.clone(), false));
            self.activate(path, true);
            return;
        }
    }

    /// Asks first if the tab has unsaved edits, with it brought to the front.
    pub fn close_tab(&mut self, path: &Path) {
        let Some(i) = self.tab_index(path) else {
            return;
        };
        if self.tab_dirty(i) {
            self.activate(path.to_owned(), false);
            self.dialog = Some(Dialog::Unsaved(Next::Close(path.to_owned())));
        } else {
            self.drop_tab(i);
        }
    }

    /// `add` appends empty rows for these keys, e.g. the undefined names in the URL. Gives
    /// the cell (row, column) ready to type in: the value of the first added row, else the
    /// blank row's key.
    pub fn open_env_editor(
        &mut self,
        env: Option<String>,
        add: &[String],
    ) -> Option<(usize, usize)> {
        let loaded = self.ws.load_env(env.as_deref()).and_then(|vars| {
            let scope = self.ws.load_scope(env.as_deref())?;
            let parent = match env {
                Some(_) => Inherited::default().under(Source::Globals, &self.ws.load_scope(None)?),
                None => Inherited::default(),
            };
            Ok((vars, scope, parent))
        });
        match loaded {
            Ok(((mut shared, secret), scope, parent)) => {
                let saved = (shared.clone(), secret.clone(), scope.clone());
                for key in add {
                    shared.push(KeyValue::new(key.clone(), ""));
                }
                let cell = match add.len() {
                    0 => (shared.len(), 0),
                    n => (shared.len() - n, 1),
                };
                self.env_editor = Some(EnvEditor {
                    env,
                    shared,
                    secret,
                    scope,
                    saved,
                    parent,
                    tab: FolderTab::Vars,
                    error: String::new(),
                    confirm_discard: false,
                });
                Some(cell)
            }
            Err(e) => {
                self.fail(e);
                None
            }
        }
    }

    /// Keeps tabs (and their unsaved drafts) pointing at moved or renamed files.
    pub fn follow_move(&mut self, old: &Path, new: &Path) {
        let moved = |p: &mut PathBuf| follow(p, old, new);
        let parked = self.tabs.iter_mut().filter_map(|t| t.parked.as_mut());
        let opens = self.open.iter_mut().chain(parked.map(|p| &mut p.open));
        opens.for_each(|o| moved(&mut o.path));
        self.tabs.iter_mut().for_each(|t| moved(&mut t.path));
        self.closed.iter_mut().for_each(|(p, _)| moved(p));
        self.tree_folder.iter_mut().for_each(moved);
        for ed in &mut self.folders {
            moved(&mut ed.dir);
            ed.name = store::folder_name(&self.ws.collections(), &ed.dir);
        }
        // Folders' names are where a request's inherited parts say they're from.
        self.refresh_inherited();
    }

    /// Like Postman: the original keeps what was saved, and this tab, response included,
    /// becomes the new request.
    pub fn save_as(&mut self, old: &Path, folder: &Path, name: &str) -> Result<PathBuf, String> {
        let new = store::new_request_in(folder);
        let name = store::request_name(name)?;
        let Some(open) = self.open.as_mut().filter(|o| o.path == old) else {
            return Err(t("The request isn't open any more").into());
        };
        open.draft.name = name;
        self.ws.save_request(&new, &open.draft)?;
        open.saved = open.draft.clone();
        self.follow_move(old, &new);
        // Another folder passes down other variables, auth and scripts.
        self.refresh_inherited();
        self.reveal = Some(new.clone());
        self.status = tf("Saved as \"{}\"", &[&self.ws.display_name(&new)]);
        Ok(new)
    }

    /// Where the name dialog can put what it makes, when it asks for a folder: the top
    /// level, then every folder, by path.
    pub fn name_folders(&self) -> Vec<(String, PathBuf)> {
        let asks = matches!(&self.dialog, Some(Dialog::Name { kind, .. }) if matches!(
            kind,
            NameKind::SaveAs { .. } | NameKind::NewRequest(_) | NameKind::Captured { .. }
        ));
        if !asks {
            return Vec::new();
        }
        let root = self.ws.collections();
        let mut found = vec![(t("(top level)").to_owned(), root.clone())];
        let all = switch_targets(&self.tree, &root, &[]).into_iter();
        found.extend(all.filter_map(|(label, _, go, _)| match go {
            Go::Folder(dir) => Some((label, dir)),
            _ => None,
        }));
        found
    }

    /// Does what the name dialog was for. A failure stays in the dialog, under the name.
    pub fn submit_name(&mut self) -> Named {
        let mut named = Named::default();
        let Some(Dialog::Name { kind, name, .. }) = &mut self.dialog else {
            return named;
        };
        let name = name.trim().to_owned();
        let result = match kind {
            NameKind::NewRequest(dir) => self.ws.create_request(dir, &name).map(Some),
            NameKind::Captured { folder, request } => (self.ws.create_request(folder, &name))
                .and_then(|path| {
                    request.name = name.clone();
                    self.ws.save_request(&path, request).map(|()| Some(path))
                }),
            NameKind::NewFolder(dir) => self.ws.create_folder(dir, &name).map(|_| None),
            // Never overwrite: an existing name would silently wipe that environment.
            NameKind::NewEnv | NameKind::DuplicateEnv(_) if self.envs.contains(&name) => {
                Err(tf("Environment \"{}\" already exists", &[&name]))
            }
            NameKind::NewEnv => self.ws.save_env(Some(&name), &[], &[]).map(|()| None),
            NameKind::DuplicateEnv(from) => self
                .ws
                .load_env(Some(from))
                .and_then(|(shared, secret)| self.ws.save_env(Some(&name), &shared, &secret))
                .and_then(|()| {
                    self.ws
                        .save_scope(Some(&name), &self.ws.load_scope(Some(from))?)
                })
                .map(|()| None),
            NameKind::Rename(old) => {
                let old = old.clone();
                self.ws.rename(&old, &name).map(|new| {
                    self.follow_move(&old, &new);
                    // A request's name is a field of it: its tab saves what it holds, so
                    // a tab still holding the old name put it back on the next Ctrl+S.
                    if store::is_request(&new)
                        && let Ok(stored) = self.ws.load_request(&new)
                    {
                        let parked = self.tabs.iter_mut().filter_map(|t| t.parked.as_mut());
                        let opens = self.open.iter_mut().chain(parked.map(|p| &mut p.open));
                        for o in opens.filter(|o| o.path == new) {
                            o.saved.name.clone_from(&stored.name);
                            o.draft.name.clone_from(&stored.name);
                        }
                    }
                    named.moved = Some((old, new));
                    None
                })
            }
            NameKind::SaveAs { old, folder } => {
                let (old, folder) = (old.clone(), folder.clone());
                self.save_as(&old, &folder, &name).map(|new| {
                    named.moved = Some((old, new));
                    None
                })
            }
            NameKind::NewVar { .. } if name.is_empty() => Err(t("A variable needs a name").into()),
            NameKind::NewVar { env, value, secret } => {
                let (env, value, secret) = (env.clone(), value.clone(), *secret);
                self.set_var(env.as_deref(), &name, &value, secret)
                    .map(|()| None)
            }
        };
        let Some(Dialog::Name { kind, error, .. }) = &mut self.dialog else {
            return named;
        };
        match result {
            Err(e) => *error = e,
            Ok(created) => {
                let new_env = matches!(kind, NameKind::NewEnv | NameKind::DuplicateEnv(_));
                self.dialog = None;
                self.reload();
                self.save_state();
                if new_env {
                    self.set_env(Some(name.clone()));
                    // A new environment is only useful once it has variables.
                    named.env_cell = self.open_env_editor(Some(name), &[]);
                }
                if let Some(path) = created {
                    self.activate(path, true);
                }
            }
        }
        named
    }

    /// Save or Discard in the unsaved-changes question, then what it held up. A failed
    /// save keeps the question; the status bar says why.
    pub fn answer_unsaved(&mut self, save: bool) {
        if save && !self.save() {
            return;
        }
        let Some(Dialog::Unsaved(next)) = self.dialog.take() else {
            return;
        };
        match next {
            Next::Open(path, draft) => self.force_open_with(path, draft),
            Next::Close(path) => {
                if let Some(i) = self.tab_index(&path) {
                    self.drop_tab(i);
                }
            }
        }
    }

    pub fn tab_dirty(&self, i: usize) -> bool {
        let path = &self.tabs[i].path;
        match &self.tabs[i].parked {
            Some(p) => p.open.dirty(),
            None => (self.open.as_ref()).is_some_and(|o| &o.path == path && o.dirty()),
        }
    }

    /// Closes the given tabs except those with unsaved edits: one question per tab would
    /// turn "Close All" into a chore, so they stay open and the status bar says so.
    pub fn close_tabs(&mut self, paths: Vec<PathBuf>) {
        let mut kept = 0;
        for path in paths {
            match self.tab_index(&path) {
                Some(i) if self.tab_dirty(i) => kept += 1,
                Some(i) => self.drop_tab(i),
                None => {}
            }
        }
        if kept > 0 {
            self.status = match kept {
                1 => t("1 tab with unsaved edits left open").to_owned(),
                n => tf("{} tabs with unsaved edits left open", &[&n]),
            };
        }
    }

    /// Without asking. The tab to its right (else left) takes over if it was active.
    pub fn drop_tab(&mut self, i: usize) {
        let tab = self.tabs.remove(i);
        self.closed.push((tab.path.clone(), i));
        if self.closed.len() > 20 {
            self.closed.remove(0);
        }
        if self.stream.as_ref().is_some_and(|s| s.path == tab.path) {
            self.stream = None;
        }
        if self.open.as_ref().is_some_and(|o| o.path == tab.path) {
            (self.open, self.response, self.load) = (None, None, None);
            let next = self
                .tabs
                .get(i)
                .or(i.checked_sub(1).and_then(|j| self.tabs.get(j)));
            if let Some(next) = next.map(|t| t.path.clone()) {
                self.activate(next, false);
                return;
            }
        }
        self.save_state();
    }

    /// The drafts of requests with unsaved edits, in tab order: switching tabs alone
    /// changes nothing to write.
    pub fn drafts(&self) -> Vec<(PathBuf, Request)> {
        let mut drafts = Vec::new();
        for tab in &self.tabs {
            let open = match &tab.parked {
                Some(p) => Some(&p.open),
                None => self.open.as_ref().filter(|o| o.path == tab.path),
            };
            if let Some(o) = open.filter(|o| o.dirty()) {
                drafts.push((o.path.clone(), o.draft.clone()));
            }
        }
        drafts
    }

    /// Writes the unsaved edits for the next start, if they changed since last written.
    /// Quitting doesn't ask to save: they come back as they were, like an editor's hot exit.
    pub fn keep_drafts(&mut self) {
        let drafts = self.drafts();
        if drafts == self.kept_drafts {
            return;
        }
        match self.ws.save_drafts(&drafts) {
            Ok(()) => self.kept_drafts = drafts,
            Err(e) => self.fail(tf("Unsaved edits not kept for the next start: {}", &[&e])),
        }
    }

    /// Puts the unsaved edits the last run left back in their tabs. A request deleted or
    /// renamed meanwhile has no tab to go back to, and its edits are dropped.
    pub fn restore_drafts(&mut self) {
        for (path, mut draft) in self.ws.load_drafts() {
            let Some(i) = self.tab_index(&path) else {
                continue;
            };
            let saved = match self.ws.load_request(&path) {
                Ok(saved) => saved,
                Err(e) => {
                    self.fail(e);
                    continue;
                }
            };
            // As `force_open_with`: examples belong to the file, folder settings to the folder.
            draft.examples = saved.examples.clone();
            draft.inherited = saved.inherited.clone();
            self.kept_drafts.push((path.clone(), draft.clone()));
            let open = Open {
                path,
                saved,
                draft,
                undo: Vec::new(),
            };
            self.tabs[i].parked = Some(Parked {
                open,
                response: None,
                dropped: false,
                load: None,
            });
        }
    }

    /// The runner pane can't be left mid-run; says so in the status bar.
    /// Puts a request from history in its tab, asking first if that has unsaved edits.
    pub fn restore(&mut self, path: PathBuf, draft: Box<Request>) {
        self.activate(path.clone(), true);
        if self.open.as_ref().is_some_and(Open::dirty) {
            self.dialog = Some(Dialog::Unsaved(Next::Open(path, draft)));
        } else {
            self.force_open_with(path, draft);
        }
    }

    pub fn force_open_with(&mut self, path: PathBuf, mut draft: Box<Request>) {
        self.force_open(path.clone());
        if let Some(open) = &mut self.open
            && open.path == path
        {
            // Examples belong to the file, not to one send; folder settings to the folder.
            draft.examples = open.saved.examples.clone();
            draft.inherited = open.saved.inherited.clone();
            open.draft = *draft;
        }
    }

    /// An error for the status bar. Where all of `self` is borrowed, the two fields are set
    /// as here instead.
    pub fn fail(&mut self, e: impl Into<String>) {
        self.status = e.into();
        self.failed = self.status.clone();
    }

    /// The cookies and OAuth tokens of earlier runs.
    pub fn load_kept(&mut self) {
        let cookies = self.ws.load_cookies().map(|json| {
            self.cookies.reload(&json);
            self.saved_cookies = Some(json);
        });
        if let Err(e) = cookies.and(crate::auth::load(&self.ws)) {
            let e = tf("Cookies and OAuth tokens not loaded: {}", &[&e]);
            // The environments' secrets need the same keychain, and matter more.
            match self.failed.is_empty() {
                true => self.fail(e),
                false => log::warn!("{e}"),
            }
        }
    }

    pub fn save_cookies(&mut self) {
        if let Err(e) = self.keep_cookies() {
            self.fail(e);
        }
    }

    fn keep_cookies(&mut self) -> Result<(), String> {
        if self.saved_cookies.is_none() {
            if self.cookies.rows().is_empty() {
                return Ok(());
            }
            let kept = Jar::from_json(&self.ws.load_cookies()?);
            kept.store_all(&self.cookies);
            self.cookies.reload(&kept.to_json()?);
        }
        let json = self.cookies.to_json()?;
        if self.saved_cookies.as_ref() != Some(&json) {
            self.ws.save_cookies(&json)?;
            self.saved_cookies = Some(json);
        }
        Ok(())
    }

    /// The cookie manager's Delete: gone from the jar and from the workspace.
    pub fn delete_cookie(&mut self, row: &crate::cookies::Row) {
        self.cookies.remove(row);
        self.save_cookies();
    }

    /// The token and passphrase typed in Settings go into the workspace's sealed store,
    /// never into the window's saved state, and the fields empty.
    pub fn seal_sync_secrets(&mut self) {
        let typed = [
            (
                store::SYNC_TOKEN,
                &mut self.remote_token,
                &mut self.remote_token_saved,
            ),
            (
                store::SYNC_PASSPHRASE,
                &mut self.remote_passphrase,
                &mut self.remote_passphrase_saved,
            ),
        ];
        for (name, value, saved) in typed.into_iter().filter(|(_, v, _)| !v.is_empty()) {
            match self.ws.set_sync_secret(name, std::mem::take(value).trim()) {
                Ok(()) => *saved = true,
                Err(e) => {
                    let e = tf("Sync: {}", &[&e]);
                    (self.status, self.failed) = (e.clone(), e);
                }
            }
        }
    }

    /// Why Settings' Sync now can't sync yet: the next thing to fill in.
    pub fn sync_blocked(&self) -> Option<&'static str> {
        if self.syncing {
            Some(t("Syncing…"))
        } else if !self.remote.is_set() {
            Some(t("Fill in the repository and branch first"))
        } else if !self.remote_token_saved && self.remote_token.is_empty() {
            Some(t("Paste a token first"))
        } else if self.remote.share.any()
            && !self.remote_passphrase_saved
            && self.remote_passphrase.is_empty()
        {
            Some(t("Set a passphrase first: what's ticked goes encrypted"))
        } else {
            None
        }
    }

    /// Settings closed, by Close or otherwise: the MCP endpoint moves if its host or port
    /// changed, typed secrets are sealed, and what Network has that wasn't applied is
    /// dropped, saying so.
    pub fn close_settings(&mut self) {
        self.mcp_rebind = true;
        self.seal_sync_secrets();
        self.settings = false;
        if (self.network_editor.as_ref()).is_some_and(|n| *n != self.network) {
            self.status = t("Network settings not applied: closed without Apply").into();
        }
        self.save_state();
        self.network_editor = None;
    }

    /// The folder page's Discard changes: back to what's on disk.
    pub fn discard_folder_edits(&mut self) {
        if let Some(ed) = self.folders.get_mut(self.folder_at) {
            ed.folder = ed.saved.clone();
            ed.confirm_discard = false;
        }
    }

    pub fn save_tokens(&mut self) {
        let grants = crate::auth::grants();
        if grants == self.saved_grants {
            return;
        }
        self.saved_grants = grants;
        if let Err(e) = crate::auth::save(&self.ws) {
            self.fail(e);
        }
    }

    pub fn record_history(&mut self, sent: Pending, outcome: &Outcome) {
        let (status, elapsed) = match &outcome.response {
            Ok(r) => (r.status, r.elapsed),
            Err(_) => (0, sent.started.elapsed()),
        };
        // The key, not the name as shown: it has to lead back to the request.
        let path = self.ws.key(&sent.path);
        let entry = HistoryEntry::new(path, status, elapsed.as_millis() as u64, sent.request);
        if let Err(e) = self.ws.append_history(&entry) {
            self.fail(e);
        }
        self.history.push(entry);
        if self.history.len() > store::MAX_HISTORY {
            self.history.remove(0);
        }
    }

    pub fn force_open(&mut self, path: PathBuf) {
        match self.ws.load_request_in(&path, self.active_env.as_deref()) {
            Ok(req) => {
                self.open = Some(Open {
                    path,
                    saved: req.clone(),
                    draft: req,
                    undo: Vec::new(),
                });
                self.response = None;
                self.load = None;
                self.save_state();
            }
            Err(e) => self.fail(e),
        }
    }

    /// Raw or Pretty, as just picked for the shown body, is how the next body of its
    /// content type opens.
    pub fn remember_pretty(&mut self) {
        let Some(Ok(view)) = self.response.as_ref().map(|s| &s.result) else {
            return;
        };
        let media = media_type(&view.head);
        self.raw_types.retain(|t| *t != media);
        if !view.pretty {
            self.raw_types.push(media);
        }
    }

    /// Shows a past response of the open request. Tests and console output aren't kept:
    /// the response is what's looked back at.
    pub fn pick_response(&mut self, id: i64) {
        match self.ws.load_response(id) {
            Ok(r) => {
                self.response = Some(Shown {
                    result: Ok(shown_view(r, &self.raw_types)),
                    tests: Vec::new(),
                    logs: Vec::new(),
                    past: Some(id),
                })
            }
            Err(e) => self.fail(tf("Reading that response: {}", &[&e])),
        }
    }

    pub fn delete_response(&mut self, id: i64) {
        match self.ws.delete_response(id) {
            Ok(()) => {
                // Still on screen, but no longer one History can bring back.
                if let Some(shown) = self.response.as_mut().filter(|s| s.past == Some(id)) {
                    shown.past = None;
                }
            }
            Err(e) => self.fail(e),
        }
    }

    /// Not the sidebar's "Clear history", which drops the sent requests.
    pub fn clear_responses(&mut self) {
        let Some(path) = self.open.as_ref().map(|o| o.path.clone()) else {
            return;
        };
        match self.ws.clear_responses(&path) {
            Ok(()) => {
                self.statuses.remove(&path);
                self.status = t("Cleared this request's response history").into();
            }
            Err(e) => self.fail(e),
        }
    }

    /// Written to disk at once on top of the last saved version, so unsaved edits in the
    /// draft are neither saved along with it nor lost.
    pub fn save_example(&mut self, example: Example) {
        let Some(open) = &mut self.open else {
            return;
        };
        let mut on_disk = open.saved.clone();
        on_disk.examples.push(example.clone());
        match self.ws.save_request(&open.path, &on_disk) {
            Ok(()) => {
                self.status = tf("Saved example \"{}\"", &[&example.name]);
                open.saved = on_disk;
                open.draft.examples.push(example);
                self.req_tab = ReqTab::Examples;
            }
            Err(e) => self.fail(e),
        }
    }

    /// Returns false if the save failed, so callers never drop unsaved work.
    pub fn save(&mut self) -> bool {
        let Some(open) = &mut self.open else {
            return true;
        };
        match self.ws.save_request(&open.path, &open.draft) {
            Ok(()) => {
                open.saved = open.draft.clone();
                self.status = tf("Saved {}", &[&open.name()]);
                self.set_tree(self.ws.tree()); // method badge may have changed
                true
            }
            Err(e) => {
                self.fail(e);
                false
            }
        }
    }

    pub fn disconnect(&mut self) {
        let Some(s) = &mut self.stream else { return };
        match s.outgoing.take() {
            // gRPC half-closes and the server may still answer; pressing again cancels.
            Some(_) if s.grpc.is_some() => return,
            Some(_) => {}
            // SSE and server streams have no close handshake; dropping the connection is
            // how clients stop.
            None => {
                s.abort.abort();
                let mut log = s.log.lock().unwrap();
                log.push(s.started.elapsed(), Event::Closed("disconnected".into()));
            }
        }
        s.live = false;
    }

    pub fn cancel(&mut self) {
        let path = self.open.as_ref().map(|o| &o.path);
        if let Some(i) = self.pending.iter().position(|p| Some(&p.path) == path) {
            self.pending.remove(i).abort.abort();
            self.status = t("Request cancelled").into();
        }
    }

    /// `pm.environment.set` lands in the gitignored secret file: like Postman's "current
    /// value" it stays on this machine, and it survives restarts so chained tokens keep working.
    pub fn apply_changes(&mut self, env: Changes, globals: Changes) {
        let mut globals = globals;
        let mut failed = false;
        if !env.is_empty() {
            match self.active_env.clone() {
                Some(name) => {
                    if let Err(e) = self.ws.apply_changes(Some(&name), &env) {
                        self.fail(tf("Saving environment: {}", &[&e]));
                        failed = true;
                    }
                }
                None => {
                    self.status =
                        t("No environment selected: pm.environment.set was stored as a global")
                            .into();
                    globals.extend(env);
                }
            }
        }
        if let Err(e) = self.ws.apply_changes(None, &globals) {
            self.fail(tf("Saving globals: {}", &[&e]));
            failed = true;
        }
        if !failed {
            self.reload_vars();
        }
    }

    /// A selection stored from a right-click menu; `env` `None` is the globals. `secret`
    /// is the side a new variable goes to.
    pub fn set_var(
        &mut self,
        env: Option<&str>,
        name: &str,
        value: &str,
        secret: bool,
    ) -> Result<(), String> {
        self.ws.set_var(env, name, value, secret)?;
        self.reload_vars();
        self.status = tf("Set {} in {}", &[&name, &env.unwrap_or(t("Globals"))]);
        Ok(())
    }

    /// Everything `{{name}}` can resolve to, with the same precedence as the runner.
    pub fn all_vars(&self) -> HashMap<String, String> {
        let none = HashMap::new();
        let folders = self
            .open
            .as_ref()
            .map_or(&none, |o| &o.draft.inherited.vars);
        crate::runner::scoped(&self.globals, &self.vars, folders)
    }

    pub fn set_tree(&mut self, tree: Vec<Node>) {
        fn walk(nodes: &[Node], out: &mut HashMap<PathBuf, String>) {
            for node in nodes {
                match node {
                    Node::Folder { children, .. } => walk(children, out),
                    Node::Request { name, path, .. } => {
                        drop(out.insert(path.clone(), name.clone()))
                    }
                }
            }
        }
        self.names.clear();
        walk(&tree, &mut self.names);
        self.tree = tree;
        self.tree_changes += 1;
    }

    /// A request's or folder's name as the tree shows it.
    pub fn name_of(&self, path: &Path) -> String {
        (self.names.get(path).cloned()).unwrap_or_else(|| leaf_name(path))
    }

    /// "folder/request": as `Workspace::display_name`, without asking the database.
    pub fn full_name(&self, path: &Path) -> String {
        let name = self.name_of(path);
        match (path.parent()).map(|dir| self.ws.display_name(dir)) {
            Some(dir) if !dir.is_empty() => format!("{dir}/{name}"),
            _ => name,
        }
    }

    /// From the saved files, so unsaved edits aren't documented.
    /// Copies what's saved, like Postman: unsaved edits stay in the original's tab. A
    /// duplicated request opens, ready to change.
    pub fn duplicate(&mut self, path: &Path) {
        match self.ws.duplicate(path, &self.copied) {
            Ok(new) => {
                self.reload();
                self.status = tf("Duplicated as \"{}\"", &[&self.ws.display_name(&new)]);
                if crate::store::is_request(&new) {
                    self.activate(new, true);
                }
            }
            Err(e) => self.fail(e),
        }
    }

    /// Closes the dialog when everything came over and nothing with it that a look at the
    /// requests wouldn't show; else it stays to say so.
    pub fn submit_import(&mut self, input: &str) {
        let result = self.import_text(input);
        let Some(Dialog::Paste { text, note }) = &mut self.dialog else {
            return;
        };
        match result {
            Ok(said) if said.is_empty() => self.dialog = None,
            Ok(said) => {
                text.clear();
                *note = format!("{}\n{}", self.status, said.join("\n"));
            }
            Err(e) => *note = e,
        }
    }

    /// `input` is the JSON, or the path to its file or folder (quoted, as Explorer's "Copy
    /// as path" gives it). What to show the user about it comes back, in lines.
    pub fn import_text(&mut self, input: &str) -> Result<Vec<String>, String> {
        let input = input.trim();
        // One line that isn't JSON is a path; YAML is never a single line worth importing.
        let i = match input.starts_with('{') || input.contains('\n') {
            true => crate::import::into_workspace(&self.ws, input)?,
            false => {
                let path = Path::new(input.trim_matches('"'));
                crate::import::path_into_workspace(&self.ws, path)?
            }
        };
        self.status = match (i.folders.as_slice(), i.environments.as_slice()) {
            ([], []) => tf("Imported {} globals", &[&i.globals]),
            ([], [env]) => tf("Imported environment \"{}\"", &[env]),
            ([], envs) => tf("Imported {} environments", &[&envs.len()]),
            (folders, envs) => {
                let into = folders.join("\", \"");
                let mut status = tf("Imported {} requests into \"{}\"", &[&i.requests, &into]);
                match envs.len() {
                    0 => {}
                    1 => status += t(" and 1 environment"),
                    n => status += &tf(" and {} environments", &[&n]),
                }
                status
            }
        };
        if i.globals > 0 && !(i.folders.is_empty() && i.environments.is_empty()) {
            self.status += &tf(" and {} globals", &[&i.globals]);
        }
        self.reload();
        let mut said = Vec::new();
        if i.scripts + i.files > 0 {
            said.push(t("Look these over before you send:").to_owned());
        }
        if i.scripts > 0 {
            said.push(tf("• Scripts that run when you send: {}", &[&i.scripts]));
        }
        if i.files > 0 {
            said.push(tf("• Paths to files on this computer: {}", &[&i.files]));
        }
        if !i.warnings.is_empty() {
            const SHOWN: usize = 12;
            said.push(t("Not carried over as it was:").to_owned());
            said.extend(i.warnings.iter().take(SHOWN).map(|w| format!("• {w}")));
            if i.warnings.len() > SHOWN {
                said.push(tf("… and {} more", &[&(i.warnings.len() - SHOWN)]));
            }
        }
        Ok(said)
    }

    pub fn export(&mut self, dir: &Path, format: Format, to: &Path) {
        let shown = to.display();
        let vars = (&self.globals, &self.vars, self.active_env.as_deref());
        let written = format
            .text(&self.ws, dir, to, vars)
            .and_then(|(text, left)| {
                std::fs::write(to, text).map_err(|e| format!("{shown}: {e}"))?;
                Ok(left)
            });
        self.status = match written {
            Ok(left) => tf("Saved {}{}", &[&shown, &left]),
            Err(e) => e,
        };
    }

    /// Where the capture proxy listens, if it still does.
    pub fn capturing(&mut self) -> Option<std::net::SocketAddr> {
        let view = self.capture.as_mut()?;
        if view.server.as_ref().is_some_and(|s| s.abort.is_finished()) {
            view.server = None;
            self.restore_system_proxy();
        }
        self.capture.as_ref()?.server.as_ref().map(|s| s.addr)
    }

    /// The system's proxy at the capture, what it was kept in the workspace first: killed
    /// meanwhile, apitool puts it back at its next start.
    pub fn point_system_proxy(&mut self, addr: std::net::SocketAddr) -> Result<(), String> {
        // The capture's clients, which it may still be building, read the system's proxy
        // before it points here: after, they would forward into the capture itself.
        let (cell, net) = (self.client.clone(), self.network.clone());
        let built = self.rt.block_on(async {
            let build = || net::build_client_with_jar(net, self.cookies.clone());
            cell.get_or_init(build)
                .await
                .as_ref()
                .map(|_| ())
                .map_err(Clone::clone)
        });
        built?;
        let saved = crate::sysproxy::current()?;
        let json = serde_json::to_string(&saved).map_err(|e| e.to_string())?;
        log::info!("system proxy: was {json}, now {addr}");
        self.ws.save_system_proxy(&json)?;
        crate::sysproxy::point(&saved, addr).inspect_err(|_| {
            let _ = self.ws.save_system_proxy("");
        })?;
        self.follow_system_proxy();
        Ok(())
    }

    /// apitool's own requests go where the system's proxy now points, as other apps' do:
    /// through the capture while it's the system's proxy. The capture keeps forwarding
    /// with the clients it started with, so it doesn't go into itself.
    pub fn follow_system_proxy(&mut self) {
        if self.network.proxy == net::ProxyMode::System {
            self.client = crate::workbench::SharedClient::default();
        }
    }

    /// The system's proxy as it was before the capture pointed it at itself, if it did.
    pub fn restore_system_proxy(&mut self) {
        if let Some(view) = &mut self.capture {
            view.system = false;
        }
        let kept = self.ws.load_system_proxy();
        let Ok(saved) = serde_json::from_str::<crate::sysproxy::Saved>(&kept) else {
            return;
        };
        match crate::sysproxy::restore(&saved) {
            Ok(()) => {
                log::info!("system proxy: back to {kept}");
                let _ = self.ws.save_system_proxy("");
                self.follow_system_proxy();
                self.status = t("The system proxy is back as it was").into();
            }
            // Kept in the workspace: the next start tries again.
            Err(e) => self.fail(tf("The system proxy couldn't be put back: {}", &[&e])),
        }
    }

    /// Decrypting's CA: made the first time, then kept in the workspace, its key sealed as
    /// secrets are, so an app that trusts it once goes on doing so.
    pub fn capture_ca(&self) -> Result<Arc<crate::capture::Ca>, String> {
        let kept = serde_json::from_str::<(String, String)>(&self.ws.load_capture_ca());
        match kept {
            Ok((cert, sealed)) => {
                crate::capture::Ca::load(&cert, &crate::vault::open(&sealed)?).map(Arc::new)
            }
            Err(_) => self.new_capture_ca(),
        }
    }

    /// A new CA in place of the kept one: for a key that may have got out, as apps that
    /// trusted the old one stop trusting what the capture shows them.
    pub fn new_capture_ca(&self) -> Result<Arc<crate::capture::Ca>, String> {
        let (cert, key) = crate::capture::Ca::generate()?;
        let sealed = crate::vault::seal(&key)?;
        let json = serde_json::to_string(&(&cert, sealed)).map_err(|e| e.to_string())?;
        self.ws.save_capture_ca(&json)?;
        crate::capture::Ca::load(&cert, &key).map(Arc::new)
    }

    /// Every flow kept, as HAR.
    pub fn export_capture(&mut self, to: &Path) {
        let Some(view) = &self.capture else {
            return;
        };
        let saved =
            std::fs::File::create(to).and_then(|file| crate::capture::save_har(&view.flows, file));
        match saved {
            Ok(()) => self.status = tf("Saved {}", &[&to.display()]),
            Err(e) => self.fail(format!("{}: {e}", to.display())),
        }
    }

    /// The capture's Stop: what it held goes with the server, and the system's proxy
    /// goes back.
    pub fn stop_capture(&mut self) {
        if let Some(view) = &mut self.capture {
            view.server = None;
            view.controls.paused.lock().unwrap().clear();
        }
        self.status = t("Capture stopped").into();
        // After: a failure to put it back is the message that stays.
        self.restore_system_proxy();
    }

    /// Closing the capture drops what it captured, the system's proxy put back first.
    pub fn close_capture(&mut self) {
        self.restore_system_proxy();
        (self.capture, self.capture_shown) = (None, false);
    }

    /// Other devices let in or not, kept for the workspace: it applies at the next start.
    pub fn let_devices_in(&mut self, on: bool) {
        let Some(view) = &mut self.capture else {
            return;
        };
        view.open = on;
        if let Err(e) = self.ws.save_capture_open(on) {
            self.fail(e);
        }
    }

    /// The port the next start listens on, kept for the workspace.
    pub fn set_capture_port(&mut self, port: u16) {
        if let Some(view) = &mut self.capture {
            view.port = port;
        }
        if let Err(e) = self.ws.save_capture_port(port) {
            self.fail(e);
        }
    }

    /// Use as the system proxy, ticked while listening or unticked.
    pub fn use_as_system_proxy(&mut self, on: bool) {
        match (on, self.capturing()) {
            (true, Some(addr)) => match self.point_system_proxy(addr) {
                Ok(()) => {
                    if let Some(view) = &mut self.capture {
                        view.system = true;
                    }
                    self.status = tf("The system proxy points at {}", &[&addr]);
                }
                Err(e) => self.fail(tf("Setting the system proxy: {}", &[&e])),
            },
            (false, _) => self.restore_system_proxy(),
            _ => {}
        }
    }

    /// Decrypt HTTPS: ticked, the kept CA signs each host's certificate; unticked, tunnels
    /// pass untouched.
    pub fn set_decrypt(&mut self, on: bool) {
        let ca = match on {
            true => match self.capture_ca() {
                Ok(ca) => Some(ca),
                Err(e) => return self.fail(e),
            },
            false => None,
        };
        if let Some(view) = &self.capture {
            *view.controls.decrypt.lock().unwrap() = ca;
        }
    }

    /// The CA written to `to`, which the trust guide's commands then name.
    pub fn export_ca(&mut self, to: &str) {
        let ca = match self.capture_ca() {
            Ok(ca) => ca,
            Err(e) => return self.fail(e),
        };
        match std::fs::write(to, ca.pem()) {
            Ok(()) => {
                self.status = tf("Saved {}", &[&to]);
                if let Some(view) = &mut self.capture {
                    view.ca_file = Some(to.to_owned());
                }
            }
            Err(e) => self.fail(format!("{to}: {e}")),
        }
    }

    /// The capture's rules as the pane has them, kept for the workspace.
    pub fn keep_capture_rules(&mut self) {
        let Some(view) = &self.capture else {
            return;
        };
        let json = serde_json::to_string(&*view.controls.rules.lock().unwrap());
        if let Err(e) = self.ws.save_capture_rules(&json.unwrap_or_default()) {
            self.fail(e);
        }
    }

    /// The exchange held first goes on as its text says, or is dropped: the app gets a 502.
    pub fn release_held(&mut self, go: bool) {
        let Some(view) = &self.capture else {
            return;
        };
        let mut paused = view.controls.paused.lock().unwrap();
        if paused.is_empty() {
            return;
        }
        let held = paused.remove(0);
        if go {
            held.resume();
        }
    }

    /// Open as request: a name asked for, the flow's request to keep with its answer as
    /// an example.
    pub fn open_captured(&mut self, name: String, request: Request) {
        let kind = NameKind::Captured {
            folder: self.ws.collections(),
            request: Box::new(request),
        };
        self.dialog = Some(Dialog::name(kind, name));
    }

    /// Does what a `Dialog::Confirm` asked about, now that it's confirmed.
    pub fn confirmed(&mut self, doomed: Doomed) {
        match doomed {
            Doomed::History => match self.ws.clear_history() {
                Ok(()) => self.history.clear(),
                Err(e) => self.fail(e),
            },
            Doomed::Env(name) => match self.ws.delete_env(&name) {
                Ok(()) => {
                    self.env_editor = None;
                    if self.active_env.as_ref() == Some(&name) {
                        self.set_env(None);
                    }
                    self.reload();
                }
                Err(e) => match &mut self.env_editor {
                    Some(ed) => ed.error = e,
                    None => self.fail(e),
                },
            },
            Doomed::Cookies => {
                self.cookies.clear();
                // Those that couldn't be opened go too.
                self.saved_cookies = Some(String::new());
                self.save_cookies();
            }
            Doomed::Ca => match self.new_capture_ca() {
                Ok(ca) => {
                    if let Some(view) = &mut self.capture {
                        *view.controls.decrypt.lock().unwrap() = Some(ca);
                        // The exported file holds the old one: the guide asks for a new
                        // export before naming a file again.
                        view.ca_file = None;
                        view.renewed = true;
                    }
                    self.status = t("Made a new CA").into();
                }
                Err(e) => self.fail(e),
            },
        }
    }

    /// Returns false (and shows why in the editor) if writing failed.
    pub fn save_env_editor(&mut self) -> bool {
        let Some(ed) = &mut self.env_editor else {
            return false;
        };
        let env = ed.env.as_deref();
        let saved = (self.ws.save_env(env, &ed.shared, &ed.secret))
            .and_then(|()| self.ws.save_scope(env, &ed.scope));
        match saved {
            Ok(()) => {
                let name = ed.env.clone().unwrap_or_else(|| t("Globals").into());
                self.status = tf("Saved {}", &[&name]);
                self.env_editor = None;
                self.reload_vars();
                true
            }
            Err(e) => {
                ed.error = e;
                false
            }
        }
    }

    /// Opens the page that sets the auth the open request inherits, on its Auth tab: the
    /// nearest folder that sets it, or the environment (or the globals).
    pub fn open_auth_source(&mut self) {
        let Some(open) = &self.open else { return };
        let Some((from, _)) = &open.draft.inherited.auth else {
            return;
        };
        let env = match from {
            Source::Folder(name) => {
                let root = self.ws.collections();
                let Some(dir) = (open.path.ancestors())
                    .find(|dir| store::folder_name(&root, dir) == *name)
                    .map(Path::to_path_buf)
                else {
                    return;
                };
                self.reveal = Some(dir.clone());
                self.open_folder_editor(dir.clone());
                if let Some(ed) = self.folders.get_mut(self.folder_at)
                    && ed.dir == dir
                {
                    ed.tab = FolderTab::Auth;
                }
                return;
            }
            Source::Environment(name) => Some(name.clone()),
            Source::Globals => None,
        };
        self.open_env_editor(env, &[]);
        if let Some(ed) = &mut self.env_editor {
            ed.tab = FolderTab::Auth;
        }
    }

    /// The folder page in front, or last in front.
    pub fn folder_editor(&self) -> Option<&FolderEditor> {
        self.folders.get(self.folder_at)
    }

    /// Shows the folder's page: its tab if one is open, else a new tab after the one in
    /// front, as Open in new tab puts a request's.
    pub fn open_folder_editor(&mut self, dir: PathBuf) {
        (self.runner_shown, self.capture_shown) = (false, false);
        if let Some(i) = self.folders.iter().position(|ed| ed.dir == dir) {
            (self.folder_at, self.folder_shown) = (i, true);
            return;
        }
        // A folder inherits from its parents exactly like a request in it would.
        let loaded = self.ws.load_folder(&dir);
        let env = self.active_env.clone();
        match loaded.and_then(|f| Ok((f, self.ws.inherited(&dir, env.as_deref())?))) {
            Ok((folder, parent)) => {
                let tab = self.folder_editor().map_or(FolderTab::Vars, |ed| ed.tab);
                let at = match self.folders.is_empty() {
                    true => 0,
                    false => self.folder_at + 1,
                };
                self.folders.insert(
                    at,
                    FolderEditor {
                        name: store::folder_name(&self.ws.collections(), &dir),
                        dir,
                        saved: folder.clone(),
                        folder,
                        parent,
                        tab,
                        error: String::new(),
                        confirm_discard: false,
                    },
                );
                (self.folder_at, self.folder_shown) = (at, true);
            }
            Err(e) => self.fail(e),
        }
    }

    pub fn save_folder_editor(&mut self) {
        let Some(ed) = self.folders.get_mut(self.folder_at) else {
            return;
        };
        // The page edits what requests share; the order and sort are the tree's, changed
        // there (a drag, Sort requests, a rename) while the page stayed open: the copy the
        // page loaded would put them back.
        if let Ok(disk) = self.ws.load_folder(&ed.dir) {
            for f in [&mut ed.folder, &mut ed.saved] {
                (f.order, f.sort, f.descending) = (disk.order.clone(), disk.sort, disk.descending);
            }
        }
        match self.ws.save_folder(&ed.dir, &ed.folder) {
            Ok(()) => {
                self.status = tf("Saved {}", &[&ed.name]);
                (ed.saved, ed.error) = (ed.folder.clone(), String::new());
                // Asked about the edits just saved: later ones are asked about again.
                ed.confirm_discard = false;
                self.refresh_inherited();
            }
            Err(e) => ed.error = e,
        }
    }

    /// Closing a folder page throws its edits away: the first click shows it and asks, by
    /// turning its Discard red. The page beside it comes forward, as with request tabs.
    pub fn close_folder_page(&mut self, i: usize) {
        let Some(ed) = self.folders.get_mut(i) else {
            return;
        };
        if ed.folder != ed.saved && !ed.confirm_discard {
            ed.confirm_discard = true;
            (self.folder_at, self.folder_shown) = (i, true);
            self.status = tf(
                "{} has unsaved changes: close again to discard them",
                &[&ed.name],
            );
            return;
        }
        self.folders.remove(i);
        if self.folders.is_empty() {
            (self.folder_at, self.folder_shown) = (0, false);
        } else if i < self.folder_at || self.folder_at == self.folders.len() {
            self.folder_at -= 1;
        }
    }

    pub fn open_runner(&mut self, scope: PathBuf) {
        if self
            .runner
            .as_ref()
            .and_then(|r| r.run.as_ref())
            .is_some_and(RunState::running)
        {
            self.status = t("The collection runner is already running.").into();
            (self.runner_shown, self.capture_shown, self.folder_shown) = (true, false, false);
            return;
        }
        let title = if scope == self.ws.collections() {
            t("All collections").to_owned()
        } else {
            self.ws.display_name(&scope)
        };
        // Keep the previous settings when re-opening, which is how people iterate on a run.
        let prev = self.runner.take();
        let kept: Vec<(PathBuf, bool)> = (self.run_orders.get(&self.ws.key(&scope)))
            .into_iter()
            .flatten()
            .filter_map(|(key, on)| Some((self.ws.request_path(key).ok()?, *on)))
            .collect();
        let options = self.run_options.get(&self.ws.key(&scope)).cloned();
        self.runner = Some(RunnerView {
            scope,
            title,
            iterations: prev.as_ref().map_or(1, |p| p.iterations),
            data_path: prev
                .as_ref()
                .map(|p| p.data_path.clone())
                .unwrap_or_default(),
            delay_ms: prev.as_ref().map_or(0, |p| p.delay_ms),
            order: kept,
            tree: Vec::new(),
            shown: HashMap::new(),
            seen: None,
            bail: prev.as_ref().is_some_and(|p| p.bail),
            options: options.unwrap_or_default(),
            only_failures: false,
            error: String::new(),
            run: None,
        });
        self.refresh_run_order();
        (self.runner_shown, self.capture_shown, self.folder_shown) = (true, false, false);
    }

    /// Stops a run still going: closed, nothing would show its results.
    pub fn close_runner(&mut self) {
        if let Some(run) = (self.runner.as_ref())
            .and_then(|r| r.run.as_ref())
            .filter(|r| r.running())
        {
            run.abort.abort();
        }
        self.runner = None;
    }

    /// The runner's order follows the tree: requests made since the pane opened join at
    /// the end.
    pub fn refresh_run_order(&mut self) {
        let Some(mut view) = self.runner.take() else {
            return;
        };
        if view.seen != Some(self.tree_changes) {
            let tree = tree_requests(&self.tree, &view.scope);
            view.order = run_order(&tree, &view.order);
            view.tree = tree.iter().map(|(p, _)| p.clone()).collect();
            view.shown = (tree.into_iter())
                .map(|(p, method)| {
                    let name = self.full_name(&p);
                    (p, (method, name))
                })
                .collect();
            view.seen = Some(self.tree_changes);
        }
        self.runner = Some(view);
    }

    /// Back to the tree's order, every request ticked.
    pub fn reset_run_order(&mut self) {
        self.refresh_run_order();
        if let Some(view) = &mut self.runner {
            view.order = view.tree.iter().map(|p| (p.clone(), true)).collect();
        }
        self.keep_run_order();
    }

    /// Keeps the runner's order and ticks for its scope, for next time; the tree's own
    /// order, all ticked, needs no entry.
    pub fn keep_run_order(&mut self) {
        self.refresh_run_order();
        let Some(view) = &self.runner else {
            return;
        };
        let key = self.ws.key(&view.scope);
        let as_tree = (view.order.iter().map(|(p, _)| p)).eq(&view.tree);
        match as_tree && view.order.iter().all(|(_, on)| *on) {
            true => self.run_orders.remove(&key),
            false => {
                let keys = view.order.iter().map(|(p, on)| (self.ws.key(p), *on));
                self.run_orders.insert(key, keys.collect())
            }
        };
    }

    /// Keeps the runner's options for its scope; the defaults need no entry.
    pub fn keep_run_options(&mut self) {
        let Some(view) = &self.runner else {
            return;
        };
        let key = self.ws.key(&view.scope);
        match view.options == runner::RunOptions::default() {
            true => self.run_options.remove(&key),
            false => self.run_options.insert(key, view.options.clone()),
        };
    }

    /// Cancel: what the run set is dropped.
    pub fn cancel_run(&mut self) {
        let Some(run) = (self.runner.as_mut())
            .and_then(|r| r.run.as_mut())
            .filter(|r| r.running())
        else {
            return;
        };
        run.abort.abort();
        run.finished = Some(run.started.elapsed());
        self.status = t("Run cancelled; variable changes from it were discarded.").into();
    }

    /// The runner's results as JUnit XML: the ones it kept, which are every failure and
    /// the latest passes.
    pub fn export_run(&mut self, path: &Path) {
        let Some(run) = self.runner.as_ref().and_then(|r| r.run.as_ref()) else {
            return;
        };
        let suites: String = run.items.iter().map(runner::junit_suite).collect();
        let (kept, shown) = (run.items.len(), path.display());
        self.status = match std::fs::write(path, runner::junit(&suites)) {
            Ok(()) if kept < run.done => tf(
                "Exported {} of {} results (the failures and the latest passes) to {}",
                &[&kept, &run.done, &shown],
            ),
            Ok(()) => tf("Exported {} results to {}", &[&kept, &shown]),
            Err(e) => format!("{shown}: {e}"),
        };
    }

    /// Asks for its name, in the folder last clicked in the tree, else beside the open
    /// request: where the user is working. The dialog can still pick another.
    pub fn new_request(&mut self) {
        let beside = self.open.as_ref().and_then(|o| o.path.parent());
        let dir = (self.tree_folder.clone())
            .or_else(|| beside.map(Path::to_path_buf))
            .unwrap_or_else(|| self.ws.collections());
        self.dialog = Some(Dialog::name(NameKind::NewRequest(dir), ""));
    }

    /// Whether the code panel is laid out this frame: asked for, and a request is what
    /// the main area shows (`main_area`'s own order of what it shows).
    pub fn code_beside(&self) -> bool {
        let page = self.capture_shown
            || self.runner.is_some() && self.runner_shown
            || self.folder_shown && self.folder_editor().is_some();
        self.code && !page && self.open.is_some()
    }
}

/// `p`, or where it is now that `old` moved to `new`.
pub fn follow(p: &mut PathBuf, old: &Path, new: &Path) {
    if p == old {
        *p = new.to_owned();
    } else if let Ok(rest) = p.strip_prefix(old) {
        *p = new.join(rest);
    }
}
