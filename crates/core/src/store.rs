//! The workspace is a directory holding `apitool.db`, one SQLite file with the requests,
//! folders, environments (secrets included), history, cookies and UI state.
//!
//! Folders are keyed by their place in the tree ("users"), requests by their folder's key
//! and their id ("users/0190…"): names repeat and hold any character, so a request's name
//! is a field of it. Callers name them by the path they would have as files under
//! `collections/`, which is where `export` writes them: this TOML tree, for git. A path
//! ending in a name rather than an id stands for the request of that name there (`key`).
//!   collections/**/<id>.toml     one request per file, folders are directories
//!   collections/**/.folder.toml  variables, auth and scripts shared by a folder
//!   environments/<name>.toml      shared variables
//!   globals.toml                  workspace-wide shared variables
//! A directory with the tree and no database yet (a fresh clone, or a workspace from before
//! the database) is imported when opened; after that `sync` keeps the tree and the database
//! in step, either way. Secrets, history, cookies and UI state are never
//! exported; workspaces from before the database kept them in `*.secret.toml`,
//! `.history.jsonl`, `.cookies.json` and `.state.toml`, which are read in that first import.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::i18n::{t, tf};
use crate::model::{
    Auth, Body, Folder, Inherited, KeyValue, Request, Scope, Settings, SortBy, Source,
};

const DB: &str = "apitool.db";
/// The workspace directory may be a git repo of the exported tree; the database and the
/// per-machine files of older workspaces stay out of it.
const GITIGNORE: &str = "apitool.db\napitool.db-journal\n*.secret.toml\n.state.toml\n.history.jsonl\n.cookies.json\n*.tmp\napitool.log*\n.window.ron\n";
const SECRET_SUFFIX: &str = ".secret";
/// Rows of `kv` that are sealed, each under its key as the purpose.
const COOKIES: &str = "cookies";
const TOKENS: &str = "oauth-tokens";
/// The row of `kv` there while the file may still hold what was sealed as plain text.
const PLAIN_LEFT: &str = "plain-left";
const HISTORY: &str = ".history.jsonl";
/// Starts with a dot, so it is never taken for a request.
const FOLDER: &str = ".folder.toml";
pub const MAX_HISTORY: usize = 200;
/// The sync's repository token and the passphrase for what goes along encrypted.
pub const SYNC_TOKEN: &str = "remote-token";
pub const SYNC_PASSPHRASE: &str = "remote-passphrase";
/// History is for re-sending, and RAM is tight: bigger bodies are left out.
const MAX_HISTORY_BODY: usize = 32 * 1024;

/// Rows hold JSON. `path` is the tree path; the root folder is "" and globals are the
/// environment named "".
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS folders (path TEXT PRIMARY KEY, settings TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS requests (path TEXT PRIMARY KEY, method TEXT NOT NULL, request TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS envs (name TEXT PRIMARY KEY, shared TEXT NOT NULL, secret TEXT NOT NULL, scope TEXT NOT NULL DEFAULT '');
CREATE TABLE IF NOT EXISTS history (id INTEGER PRIMARY KEY, entry TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS responses (id INTEGER PRIMARY KEY, path TEXT NOT NULL, at INTEGER NOT NULL, status INTEGER NOT NULL, ms INTEGER NOT NULL, response TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS responses_path ON responses (path);
";
/// Past responses kept per request, newest first; older ones are deleted.
pub const MAX_RESPONSES: usize = 10;
/// A past response keeps this much of its body: they live on disk, but one is read back
/// whole when picked.
const MAX_RESPONSE_BODY: usize = 1 << 20;

/// One past response of a request, without its body.
#[derive(Clone)]
pub struct ResponseMeta {
    pub id: i64,
    /// Unix seconds.
    pub at: u64,
    pub status: u16,
    pub ms: u64,
    /// The body's size as kept, in bytes; `cut` when that's only its start.
    pub size: usize,
    pub cut: bool,
}

/// One request sent from the app, as it was edited at the time (variables unresolved).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    /// Unix seconds.
    pub at: u64,
    /// Its key, `users/<id>` (`users/get user` from before ids, which `key` still finds).
    pub path: String,
    /// 0 when there was no response.
    pub status: u16,
    pub ms: u64,
    pub request: Request,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub body_dropped: bool,
}

impl HistoryEntry {
    /// "folder/name" as people read it.
    pub fn display(&self) -> String {
        let (parent, leaf) = self.path.rsplit_once('/').unwrap_or(("", &self.path));
        let name = match self.request.name.is_empty() {
            true => unescape_name(leaf),
            false => self.request.name.clone(),
        };
        match parent {
            "" => name,
            p => format!("{}/{name}", unescape_path(p)),
        }
    }

    pub fn new(path: String, status: u16, ms: u64, mut request: Request) -> Self {
        // Examples are saved with the request already; repeating them per send is waste.
        request.examples.clear();
        let body_size = serde_json::to_string(&request.body).map_or(0, |b| b.len());
        let body_dropped = body_size > MAX_HISTORY_BODY;
        if body_dropped {
            request.body = crate::model::Body::None;
        }
        Self {
            at: unix_now(),
            path,
            status,
            ms,
            request,
            body_dropped,
        }
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone)]
pub enum Node {
    Folder {
        name: String,
        path: PathBuf,
        children: Vec<Node>,
        /// How it lists its requests, and whether the other way round (`Folder::sort`).
        sort: (SortBy, bool),
    },
    Request {
        name: String,
        path: PathBuf,
        method: String,
        /// As saved, `{{variables}}` unresolved: for Ctrl+K.
        url: String,
        /// Unix milliseconds: from its id, and of its last saved change; 0 unknown.
        created: u64,
        updated: u64,
    },
}

impl Node {
    pub fn path(&self) -> &Path {
        match self {
            Node::Folder { path, .. } | Node::Request { path, .. } => path,
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
struct EnvFile {
    #[serde(default)]
    vars: Vec<KeyValue>,
    #[serde(flatten)]
    scope: Scope,
}

/// A window's place on the screen, in logical pixels.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(default)]
pub struct WindowPlace {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
    pub fullscreen: bool,
}

/// What Duplicate takes along besides a request's name, method, URL and what its kind
/// connects to: a switch for each tab, and for a stream's saved messages. A folder's own
/// headers, auth, scripts, settings and docs go by the same switches.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Copied {
    pub headers: bool,
    pub body: bool,
    pub auth: bool,
    pub scripts: bool,
    pub vars: bool,
    pub asserts: bool,
    pub settings: bool,
    pub examples: bool,
    pub docs: bool,
    pub messages: bool,
}

impl Default for Copied {
    fn default() -> Self {
        Self {
            headers: true,
            body: true,
            auth: true,
            scripts: true,
            vars: true,
            asserts: true,
            settings: true,
            examples: true,
            docs: true,
            messages: true,
        }
    }
}

impl Copied {
    /// Each switch under its tab's name, in the tabs' order.
    pub fn switches(&mut self) -> [(&'static str, &mut bool); 10] {
        [
            (t("Headers"), &mut self.headers),
            (t("Body"), &mut self.body),
            (t("Auth"), &mut self.auth),
            (t("Scripts"), &mut self.scripts),
            (t("Vars"), &mut self.vars),
            (t("Asserts"), &mut self.asserts),
            (t("Settings"), &mut self.settings),
            (t("Examples"), &mut self.examples),
            (t("Docs"), &mut self.docs),
            (t("Saved messages"), &mut self.messages),
        ]
    }

    fn trim_request(&self, req: &mut Request) {
        if !self.headers {
            req.headers.clear();
        }
        if !self.body {
            req.body = Body::None;
            req.operation.clear();
        }
        if !self.auth {
            req.auth = Auth::default();
        }
        if !self.scripts {
            req.pre_request.clear();
            req.tests.clear();
        }
        if !self.vars {
            req.response_vars.clear();
        }
        if !self.asserts {
            req.asserts.clear();
        }
        if !self.settings {
            req.reset_settings();
        }
        if !self.examples {
            req.examples.clear();
        }
        if !self.docs {
            req.description.clear();
        }
        if !self.messages {
            req.messages.clear();
        }
    }

    fn trim_folder(&self, folder: &mut Folder) {
        let scope = &mut folder.scope;
        if !self.headers {
            scope.headers.clear();
        }
        if !self.auth {
            scope.auth = Auth::default();
        }
        if !self.scripts {
            scope.pre_request.clear();
            scope.tests.clear();
        }
        if !self.settings {
            scope.settings = Settings::default();
        }
        if !self.docs {
            folder.description.clear();
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct State {
    pub active_env: Option<String>,
    /// The active tab.
    pub open: Option<PathBuf>,
    /// Every open tab, in order.
    pub tabs: Vec<PathBuf>,
    pub network: crate::net::Network,
    /// The language the code panel shows.
    pub code_lang: String,
    pub wrap_response: bool,
    /// Response under the request. Off (side by side) unless chosen, as in bruno, insomnia
    /// and yaak: wide screens have the room, and long JSON reads better tall.
    pub stacked: bool,
    pub hide_sidebar: bool,
    /// The response folded to a bar, for room to edit the request.
    pub hide_response: bool,
    /// By environment name. ponytail: a renamed or deleted environment leaves its entry
    /// behind; harmless, prune it if the list ever matters.
    pub env_colors: HashMap<String, [u8; 3]>,
    /// JSON filters that applied, newest first.
    pub recent_filters: Vec<String>,
    /// Content types last switched to Raw: their responses open that way.
    pub raw_types: Vec<String>,
    /// A clicked root field in the GraphQL explorer replaces the query; off, it joins it.
    pub gql_replace: bool,
    /// Variables and fields added in the GraphQL form start empty, not random.
    pub gql_blank: bool,
    /// What the collection runner runs, by scope (`Workspace::key`): its requests in run
    /// order, each ticked or not. Only scopes that differ from the tree with all ticked.
    pub run_orders: HashMap<String, Vec<(String, bool)>>,
    /// Its options by scope, like `run_orders`: only scopes that differ from the defaults.
    pub run_options: HashMap<String, crate::runner::RunOptions>,
    pub appearance: crate::appearance::Appearance,
    /// How much goes into apitool.log (Settings).
    pub log_level: crate::logfile::Level,
    /// Sends don't add to a request's past responses (Settings); off, so they're kept.
    pub forget_responses: bool,
    /// What Duplicate takes along (Settings).
    pub copied: Copied,
    pub updates: crate::update::Updates,
    /// MCP clients may operate the window (Settings).
    pub mcp_window: bool,
    /// Where it listens (Settings): an empty host is 127.0.0.1, port 0 one the system
    /// picks, new each start.
    pub mcp_bind_host: String,
    pub mcp_bind_port: u16,
    /// Where the window serves MCP while it runs, for `apitool-cli mcp --window`: its
    /// address (empty while it doesn't) and the token a caller must send, new each start.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mcp_addr: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mcp_token: String,
    /// The repository the workspace syncs with (Settings).
    pub remote: crate::sync::Remote,
}

/// The tree as `Workspace::mine` last laid it out.
struct Written {
    version: (i64, u64),
    /// A hash of the rows it was laid out from.
    rows: u64,
    fingerprint: String,
}

/// Clones share one connection: the GUI's mock server reads from its own thread.
#[derive(Clone)]
pub struct Workspace {
    pub root: PathBuf,
    db: Arc<Mutex<Connection>>,
    /// The tree files' sizes and times as `disk` last read them, and their fingerprint.
    seen: Arc<Mutex<Option<(u64, String)>>>,
    written: Arc<Mutex<Option<Written>>>,
    /// What `responses` last listed: a kept response never changes, and its size takes
    /// reading all of it.
    listed: Arc<Mutex<Vec<ResponseMeta>>>,
    /// The last `load_tokens` failed: what is kept isn't in what a save would write.
    tokens_unread: Arc<AtomicBool>,
}

/// `$var/apitool`, or `~/default/apitool` when `var` isn't set (or is relative, which the
/// XDG spec says to ignore). None on Windows, where everything stays beside the exe.
fn xdg(var: &str, default: &str) -> Option<PathBuf> {
    match cfg!(windows) {
        true => None,
        false => xdg_in(|name| std::env::var_os(name), var, default),
    }
}

fn xdg_in(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    var: &str,
    default: &str,
) -> Option<PathBuf> {
    let set = env(var).map(PathBuf::from).filter(|p| p.is_absolute());
    let base = set.or_else(|| env("HOME").map(|home| Path::new(&home).join(default)))?;
    Some(base.join("apitool"))
}

/// Where the log goes on macOS and Linux (`$XDG_STATE_HOME/apitool`); None on Windows.
pub fn state_dir() -> Option<PathBuf> {
    xdg("XDG_STATE_HOME", ".local/state")
}

/// For files that may be lost (a response handed to the browser): `$XDG_CACHE_HOME/apitool`
/// on macOS and Linux, the temp folder on Windows.
pub fn cache_dir() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache").unwrap_or_else(std::env::temp_dir)
}

/// apitool's own folders on macOS and Linux: the default workspace, the log's, the cache.
/// None on Windows, whose folders take who may read them from the one they are in.
fn own_dirs() -> impl Iterator<Item = PathBuf> {
    [
        xdg("XDG_DATA_HOME", ".local/share"),
        state_dir(),
        xdg("XDG_CACHE_HOME", ".cache"),
    ]
    .into_iter()
    .flatten()
}

/// Creates `dir`, one of apitool's own for this user alone; one the user chose gets the
/// system's usual mode, and keeps the mode it has.
pub fn create_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    if own_dirs().any(|own| own == dir) {
        keep_private(dir);
    }
    Ok(())
}

/// Takes what other accounts may do with `path` away: 0755 becomes 0700, 0644 0600.
#[cfg(unix)]
fn keep_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let set = fs::metadata(path).and_then(|m| {
        let mode = m.permissions().mode();
        match mode & 0o077 {
            0 => Ok(()),
            _ => fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o700)),
        }
    });
    if let Err(e) = set {
        let path = path.display();
        log::warn!("other accounts on this computer may read {path}: {e}");
    }
}

#[cfg(not(unix))]
fn keep_private(_: &Path) {}

/// Opens the workspace and makes it the working directory, so relative paths in requests
/// (.proto, data files) keep working after a git clone on another machine. It is `dir`,
/// else `APITOOL_WORKSPACE`, else `$XDG_DATA_HOME/apitool` on macOS and Linux, else
/// `workspace/` next to the exe: on Windows the tool is portable, so it can sit in a user
/// folder on a VDI without installation.
pub fn open_workspace(dir: Option<PathBuf>) -> Result<Workspace, String> {
    let dir = (dir.or_else(|| std::env::var_os("APITOOL_WORKSPACE").map(PathBuf::from)))
        .or_else(|| xdg("XDG_DATA_HOME", ".local/share"))
        .unwrap_or_else(|| {
            let exe = std::env::current_exe().unwrap_or_default();
            exe.parent().unwrap_or(Path::new(".")).join("workspace")
        });
    for own in own_dirs().filter(|own| own.is_dir()) {
        keep_private(&own);
    }
    // Absolute before changing directory, or a relative root would point elsewhere after.
    let dir = std::path::absolute(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let ws = Workspace::open(dir)?;
    std::env::set_current_dir(&ws.root)
        .map_err(|e| format!("cannot enter workspace {}: {e}", ws.root.display()))?;
    Ok(ws)
}

/// Requests under `scope` (a folder or a single request), in tree order.
pub fn requests_in(nodes: &[Node], scope: &Path, out: &mut Vec<PathBuf>) {
    for node in nodes {
        match node {
            Node::Folder { children, .. } => requests_in(children, scope, out),
            Node::Request { path, .. } if path.starts_with(scope) => out.push(path.clone()),
            Node::Request { .. } => {}
        }
    }
}

/// A request's id: a UUID v7, so ids sort by when they were made (`id_time`). Increasing
/// within this process even within one millisecond or with the clock set back.
pub fn new_id() -> String {
    static LAST: Mutex<(u64, u16)> = Mutex::new((0, 0));
    let now = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH))
        .map_or(0, |d| d.as_millis() as u64);
    let (ms, seq) = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        *last = match *last {
            (ms, seq) if now <= ms && seq < 0xfff => (ms, seq + 1),
            (ms, _) if now <= ms => (ms + 1, 0),
            _ => (now, 0),
        };
        *last
    };
    let mut b = [0u8; 16];
    getrandom::fill(&mut b[8..]).expect("the system's random source");
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = 0x70 | (seq >> 8) as u8;
    b[7] = seq as u8;
    b[8] = 0x80 | (b[8] & 0x3f);
    uuid_text(&b)
}

/// The id a request from before ids gets, from its key: the same on every machine that
/// converts the same tree, so a workspace shared through git doesn't fork. Its time is 0:
/// when it was made isn't known.
fn legacy_id(key: &str) -> String {
    use sha2::Digest;
    let hash = sha2::Sha256::digest(key.as_bytes());
    let mut b = [0u8; 16];
    b[6..].copy_from_slice(&hash[6..16]);
    b[6] = 0x70 | (b[6] & 0x0f);
    b[8] = 0x80 | (b[8] & 0x3f);
    uuid_text(&b)
}

fn uuid_text(b: &[u8; 16]) -> String {
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Whether a key's last segment is an id rather than a name from before ids.
pub fn is_id(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_digit() || ('a'..='f').contains(&c),
        })
}

/// When the request with this id was made, in Unix milliseconds; 0 for one from before ids.
pub fn id_time(id: &str) -> u64 {
    let hex = id.get(..8).unwrap_or_default().to_owned() + id.get(9..13).unwrap_or_default();
    u64::from_str_radix(&hex, 16).unwrap_or(0)
}

fn now_ms() -> u64 {
    (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH))
        .map_or(0, |d| d.as_millis() as u64)
}

fn join_key(parent: &str, leaf: &str) -> String {
    match parent {
        "" => leaf.to_owned(),
        p => format!("{p}/{leaf}"),
    }
}

fn leaf_of(key: &str) -> &str {
    key.rsplit_once('/').map_or(key, |(_, leaf)| leaf)
}

/// A request key from before ids → its id key; any other key as it is.
fn upgrade_key(key: &str) -> String {
    match is_id(leaf_of(key)) {
        true => key.to_owned(),
        false => join_key(parent_of(key), &legacy_id(key)),
    }
}

/// A folder's `order` entries from before ids, request names, as their ids.
fn upgrade_order(folder_key: &str, order: &mut [String]) {
    for t in order.iter_mut().filter(|t| !t.ends_with('/') && !is_id(t)) {
        *t = legacy_id(&join_key(folder_key, t));
    }
}

fn sql<T>(r: rusqlite::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("workspace database: {e}"))
}

fn connect(path: &Path) -> Result<Connection, String> {
    // A new file is empty until its mode is set. SQLite's journal takes the database's.
    let _ = fs::File::create_new(path);
    keep_private(path);
    let conn = Connection::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    // No WAL: it needs shared memory, which network folders (a VDI's redirected home)
    // don't give. The app and `apitool-cli mcp` take turns through the busy timeout.
    sql(conn.busy_timeout(Duration::from_secs(5)))?;
    sql(conn.execute_batch(SCHEMA))?;
    // Environments' headers, params, auth, scripts and settings came after the table. The
    // app and `apitool-cli mcp` may both add the column; the one that loses finds it there.
    let has_scope = |c: &Connection| c.prepare("SELECT scope FROM envs LIMIT 0").is_ok();
    if !has_scope(&conn) {
        let added =
            conn.execute_batch("ALTER TABLE envs ADD COLUMN scope TEXT NOT NULL DEFAULT ''");
        if !has_scope(&conn) {
            sql(added)?;
        }
    }
    Ok(conn)
}

/// A child's entry in its folder's `order`.
fn tag(path: &Path) -> String {
    match is_request(path) {
        true => path.file_stem(),
        false => path.file_name(),
    }
    .unwrap_or_default()
    .to_string_lossy()
    .into_owned()
        + if is_request(path) { "" } else { "/" }
}

/// A request's path ends in `.toml`; a folder's never does.
pub fn is_request(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "toml")
}

fn parent_of(key: &str) -> &str {
    key.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// The rows of the request or folder `?1`. A folder may share its name with a request
/// next to it, so only a folder takes what's inside.
fn rows_of(request: bool) -> &'static str {
    match request {
        true => "path = ?1",
        false => "(path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/')",
    }
}

/// "<name> copy", then "<name> copy 2", …
pub fn copy_name(name: &str, n: usize) -> String {
    match n {
        1 => format!("{name} copy"),
        n => format!("{name} copy {n}"),
    }
}

fn folder_json(folder: &Folder) -> Result<String, String> {
    let mut folder = folder.clone();
    folder.vars.retain(|v| !v.key.is_empty());
    match folder == Folder::default() {
        true => Ok(String::new()),
        false => to_json(&folder),
    }
}

/// Adds the folders of `key` ("a/b" → "a", "a/b") that aren't there yet.
fn ensure_folders(db: &Connection, key: &str) -> Result<(), String> {
    let mut prefix = String::new();
    for part in key.split('/').filter(|p| !p.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        sql(db.execute(
            "INSERT OR IGNORE INTO folders (path, settings) VALUES (?1, '')",
            [&prefix],
        ))?;
    }
    Ok(())
}

fn to_json<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|e| e.to_string())
}

impl Workspace {
    pub fn open(root: PathBuf) -> Result<Self, String> {
        create_dir(&root).map_err(|e| format!("create {}: {e}", root.display()))?;
        let path = root.join(DB);
        if !path.exists() {
            // Built under another name and renamed when complete, so an import that fails
            // is tried again next time instead of leaving an empty workspace behind.
            let new = root.join(format!("{DB}.new"));
            let _ = fs::remove_file(&new);
            let ws = Self {
                root: root.clone(),
                db: Arc::new(Mutex::new(connect(&new)?)),
                seen: Default::default(),
                written: Default::default(),
                listed: Default::default(),
                tokens_unread: Default::default(),
            };
            let imported = ws.import(&root, true).and_then(|_| {
                // In step with what was just read, so the first `sync` doesn't ask.
                ws.put(SYNCED, &ws.disk(&tree_stats(&root))?)
            });
            drop(ws); // Windows can't rename an open file.
            if let Err(e) = imported {
                let _ = fs::remove_file(&new);
                return Err(format!("import {}: {e}", root.display()));
            }
            fs::rename(&new, &path).map_err(|e| format!("create {}: {e}", path.display()))?;
        }
        let ws = Self {
            db: Arc::new(Mutex::new(connect(&path)?)),
            root,
            seen: Default::default(),
            written: Default::default(),
            listed: Default::default(),
            tokens_unread: Default::default(),
        };
        ws.ignore()?;
        ws.seal_secrets();
        ws.upgrade_ids()?;
        ws.tidy();
        Ok(ws)
    }

    /// A request deleted outside the app (git, the file manager) leaves its past responses
    /// behind, and SQLite keeps the file at its largest size until it is vacuumed. Best
    /// effort: the other process (`apitool-cli mcp`) may hold the file.
    fn tidy(&self) {
        let db = self.db();
        let pragma = |p: &str| db.query_row(&format!("PRAGMA {p}"), [], |r| r.get::<_, i64>(0));
        let orphans = "DELETE FROM responses WHERE path NOT IN (SELECT path FROM requests)";
        let plain_left = "SELECT count(*) FROM kv WHERE key = ?1";
        let plain_left = || db.query_row(plain_left, [PLAIN_LEFT], |r| r.get(0));
        let tidied = (db.execute(orphans, []))
            .and_then(|_| Ok((pragma("freelist_count")?, pragma("page_count")?)))
            // Rewriting the whole file pays off once a quarter of it is free.
            .and_then(|(free, all)| match free * 4 > all || plain_left()? {
                true => db.execute_batch("VACUUM"),
                false => Ok(()),
            })
            .and_then(|()| db.execute("DELETE FROM kv WHERE key = ?1", [PLAIN_LEFT]));
        if let Err(e) = tidied {
            log::warn!("tidying the workspace: {e}");
        }
    }

    /// Seals what is stored plain: from before sealing, or from a system without it. A
    /// keychain that fails is reported and tried again next time; the workspace opens.
    fn seal_secrets(&self) {
        let secrets = (
            "SELECT name, secret FROM envs WHERE secret NOT LIKE 'sealed:%'",
            "UPDATE envs SET secret = ?3 WHERE name = ?1 AND secret = ?2",
        );
        let kept = (
            "SELECT key, value FROM kv WHERE key IN ('cookies', 'oauth-tokens')
             AND value NOT LIKE 'sealed:%'",
            "UPDATE kv SET value = ?3 WHERE key = ?1 AND value = ?2",
        );
        for ((plain, update), own) in [(secrets, false), (kept, true)] {
            let db = self.db();
            let plain = db.prepare(plain).and_then(|mut q| {
                let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<Vec<(String, String)>>>()
            });
            drop(db);
            for (name, plain) in plain.unwrap_or_default() {
                let sealed = match crate::vault::seal_for(if own { &name } else { "" }, &plain) {
                    Ok(sealed) if sealed == plain => continue,
                    Ok(sealed) => sealed,
                    Err(e) => return log::warn!("sealing secrets: {e}"),
                };
                let updated = (self.put(PLAIN_LEFT, ""))
                    .and_then(|()| sql(self.db().execute(update, [&name, &plain, &sealed])));
                if let Err(e) = updated {
                    log::warn!("sealing secrets: {e}");
                }
            }
        }
    }

    /// Checked on every open, so rules added later reach existing workspaces too.
    fn ignore(&self) -> Result<(), String> {
        let gitignore = self.root.join(".gitignore");
        let current = fs::read_to_string(&gitignore).unwrap_or_default();
        let missing: String = GITIGNORE
            .lines()
            .filter(|line| !current.lines().any(|c| c.trim() == *line))
            .map(|line| format!("{line}\n"))
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        let sep = if current.is_empty() || current.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        write_atomic(&gitignore, &format!("{current}{sep}{missing}"))
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// "users/<id>" for a request, "users" for a folder, "" for the root: segments
    /// escaped (`escape_name`), so it goes back through `request_path` unchanged. A request
    /// path ending in a name instead of an id (typed in the CLI or MCP, or kept from before
    /// ids) is the oldest request of that name in its folder, else the one it was before
    /// ids; else it's left as it is, for `save_request` to create.
    pub fn key(&self, path: &Path) -> String {
        let rel = self.rel_key(path);
        match is_request(path) && !is_id(leaf_of(&rel)) {
            true => self.named(&rel).unwrap_or(rel),
            false => rel,
        }
    }

    fn rel_key(&self, path: &Path) -> String {
        let rel = path.strip_prefix(self.collections()).unwrap_or(path);
        let rel = match is_request(path) {
            true => rel.with_extension(""),
            false => rel.to_owned(),
        };
        rel.to_string_lossy().replace('\\', "/")
    }

    /// See `key`.
    fn named(&self, key: &str) -> Option<String> {
        let db = self.db();
        let query = "SELECT path FROM requests WHERE json_extract(request, '$.name') = ?1 \
                     ORDER BY path";
        let mut q = db.prepare_cached(query).ok()?;
        let hits = q.query_map([unescape_name(leaf_of(key))], |r| r.get::<_, String>(0));
        let parent = parent_of(key);
        let hit = (hits.ok()?.flatten()).find(|k| parent_of(k) == parent);
        hit.or_else(|| {
            let old = upgrade_key(key);
            let there = db.query_row("SELECT 1 FROM requests WHERE path = ?1", [&old], |_| Ok(()));
            there.ok().map(|_| old)
        })
    }

    /// A request as stored, without what `load_request` adds.
    fn stored(&self, key: &str) -> Result<Request, String> {
        let json: Option<String> = sql(self
            .db()
            .query_row("SELECT request FROM requests WHERE path = ?1", [key], |r| {
                r.get(0)
            })
            .optional())?;
        let json = json.ok_or_else(|| format!("no request \"{key}\""))?;
        serde_json::from_str(&json).map_err(|e| format!("request \"{key}\": {e}"))
    }

    /// Converts what's from before ids: requests keyed by name (their past responses with
    /// them), folder orders listing names, history, tabs, unsaved edits and run orders
    /// pointing at them. `legacy_id` makes each the id an import of the same tree gives.
    /// Each step writes only when it finds something to convert.
    fn upgrade_ids(&self) -> Result<(), String> {
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        let all = |query: &str| -> Result<Vec<(String, String)>, String> {
            let mut q = sql(tx.prepare(query))?;
            let rows = sql(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))))?;
            sql(rows.collect())
        };
        for (key, json) in all("SELECT path, request FROM requests")? {
            if is_id(leaf_of(&key)) {
                continue;
            }
            let mut req: Request =
                serde_json::from_str(&json).map_err(|e| format!("request \"{key}\": {e}"))?;
            if req.name.is_empty() {
                req.name = unescape_name(leaf_of(&key));
            }
            let new = upgrade_key(&key);
            sql(tx.execute(
                "UPDATE requests SET path = ?2, request = ?3 WHERE path = ?1",
                [&key, &new, &to_json(&req)?],
            ))?;
            sql(tx.execute(
                "UPDATE responses SET path = ?2 WHERE path = ?1",
                [&key, &new],
            ))?;
        }
        for (key, settings) in all("SELECT path, settings FROM folders WHERE settings != ''")? {
            let mut folder: Folder =
                serde_json::from_str(&settings).map_err(|e| format!("folder \"{key}\": {e}"))?;
            let before = folder.order.clone();
            upgrade_order(&key, &mut folder.order);
            if folder.order != before {
                let update = "UPDATE folders SET settings = ?2 WHERE path = ?1";
                sql(tx.execute(update, [&key, &folder_json(&folder)?]))?;
            }
        }
        let history: Vec<(i64, String)> = {
            let mut q = sql(tx.prepare("SELECT id, entry FROM history"))?;
            let rows = sql(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))))?;
            sql(rows.collect())?
        };
        for (id, json) in history {
            let Ok(mut e) = serde_json::from_str::<HistoryEntry>(&json) else {
                continue;
            };
            if is_id(leaf_of(&e.path)) {
                continue;
            }
            if e.request.name.is_empty() {
                e.request.name = unescape_name(leaf_of(&e.path));
            }
            e.path = upgrade_key(&e.path);
            let update = "UPDATE history SET entry = ?2 WHERE id = ?1";
            sql(tx.execute(update, rusqlite::params![id, to_json(&e)?]))?;
        }
        sql(tx.commit())?;
        drop(db);

        let upgrade_path = |p: &mut PathBuf| {
            let key = self.rel_key(p);
            if is_request(p) && !is_id(leaf_of(&key)) {
                *p = self.request_at(&upgrade_key(&key));
            }
        };
        let mut state = self.load_state();
        let before = to_json(&state)?;
        state.tabs.iter_mut().for_each(upgrade_path);
        state.open.iter_mut().for_each(upgrade_path);
        for order in state.run_orders.values_mut() {
            for (key, _) in order.iter_mut() {
                *key = upgrade_key(key);
            }
        }
        if to_json(&state)? != before {
            self.save_state(&state);
        }
        let mut drafts = self.load_drafts();
        let before = to_json(&drafts)?;
        for (path, req) in &mut drafts {
            if req.name.is_empty()
                && !is_id(&path.file_stem().unwrap_or_default().to_string_lossy())
            {
                req.name = unescape_name(&path.file_stem().unwrap_or_default().to_string_lossy());
            }
            upgrade_path(path);
        }
        if to_json(&drafts)? != before {
            self.save_drafts(&drafts)?;
        }
        Ok(())
    }

    fn folder_at(&self, key: &str) -> PathBuf {
        let parts = key.split('/').filter(|p| !p.is_empty());
        parts.fold(self.collections(), |path, part| path.join(part))
    }

    fn request_at(&self, key: &str) -> PathBuf {
        let (dir, name) = key.rsplit_once('/').unwrap_or(("", key));
        self.folder_at(dir).join(format!("{name}.toml"))
    }

    fn get(&self, key: &str) -> Option<String> {
        let db = self.db();
        let row = db.query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0));
        row.ok()
    }

    fn put(&self, key: &str, value: &str) -> Result<(), String> {
        sql(self.db().execute(
            "INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)",
            [key, value],
        ))
        .map(drop)
    }

    /// What `put_sealed` keeps under `key`; empty when there is nothing, or something sealed
    /// on another computer. An error when the OS can't open anything now: what is there
    /// mustn't be taken for nothing and saved over.
    fn get_sealed(&self, key: &str) -> Result<String, String> {
        let kept = self.get(key).unwrap_or_default();
        if !kept.starts_with(crate::vault::PREFIX) {
            return Ok(kept);
        }
        crate::vault::seal_for(key, key)?;
        crate::vault::open_own(key, &kept).or_else(|e| {
            log::warn!("the {key} kept here can't be used: {e}");
            crate::sync::forget_seen(self, key)?;
            Ok(String::new())
        })
    }

    fn put_sealed(&self, key: &str, json: &str) -> Result<(), String> {
        let sealed = crate::vault::seal_for(key, json).map_err(|e| {
            format!("cookies and OAuth tokens aren't saved unencrypted, and sealing failed: {e}")
        })?;
        self.put(key, &sealed)
    }

    /// Oldest first, at most `MAX_HISTORY` (appending trims).
    pub fn load_history(&self) -> Vec<HistoryEntry> {
        let db = self.db();
        let rows = db
            .prepare("SELECT entry FROM history ORDER BY id")
            .and_then(|mut q| {
                let rows = q.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            });
        let rows = rows.unwrap_or_default();
        rows.iter()
            .filter_map(|e| serde_json::from_str(e).ok())
            .collect()
    }

    pub fn append_history(&self, entry: &HistoryEntry) -> Result<(), String> {
        let json = to_json(entry)?;
        let db = self.db();
        sql(db.execute("INSERT INTO history (entry) VALUES (?1)", [&json]))?;
        sql(db.execute(
            "DELETE FROM history WHERE id <= (SELECT max(id) FROM history) - ?1",
            [MAX_HISTORY as i64],
        ))
        .map(drop)
    }

    /// In place of the history, oldest first: a sync merged it.
    pub fn replace_history(&self, entries: &[HistoryEntry]) -> Result<(), String> {
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        sql(tx.execute("DELETE FROM history", []))?;
        for entry in &entries[entries.len().saturating_sub(MAX_HISTORY)..] {
            sql(tx.execute(
                "INSERT INTO history (entry) VALUES (?1)",
                [&to_json(entry)?],
            ))?;
        }
        sql(tx.commit())
    }

    pub fn clear_history(&self) -> Result<(), String> {
        sql(self.db().execute("DELETE FROM history", [])).map(drop)
    }

    /// Keeps a response of the request at `path`; returns its id.
    pub fn add_response(&self, path: &Path, resp: &crate::http::Response) -> Result<i64, String> {
        let json = match resp.body.len() > MAX_RESPONSE_BODY {
            false => to_json(resp)?,
            true => to_json(&crate::http::Response {
                body: resp.body[..resp.body.floor_char_boundary(MAX_RESPONSE_BODY)].to_owned(),
                bytes: None,
                truncated: true,
                headers: resp.headers.clone(),
                sent: resp.sent.clone(),
                reason: resp.reason.clone(),
                version: resp.version.clone(),
                ..*resp
            })?,
        };
        let key = self.key(path);
        let at = unix_now() as i64;
        let ms = resp.elapsed.as_millis() as i64;
        let db = self.db();
        sql(db.execute(
            "INSERT INTO responses (path, at, status, ms, response) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![key, at, resp.status, ms, json],
        ))?;
        let id = db.last_insert_rowid();
        sql(db.execute(
            "DELETE FROM responses WHERE path = ?1 AND id NOT IN \
             (SELECT id FROM responses WHERE path = ?1 ORDER BY id DESC LIMIT ?2)",
            rusqlite::params![key, MAX_RESPONSES as i64],
        ))?;
        Ok(id)
    }

    /// Newest first.
    pub fn responses(&self, path: &Path) -> Vec<ResponseMeta> {
        let key = self.key(path);
        let db = self.db();
        let mut listed = self.listed.lock().unwrap_or_else(|e| e.into_inner());
        let rows = db
            .prepare_cached(
                "SELECT id, at, status, ms FROM responses WHERE path = ?1 ORDER BY id DESC",
            )
            .and_then(|mut q| {
                let rows = q.query_map([key], |r| {
                    Ok(ResponseMeta {
                        id: r.get(0)?,
                        at: r.get::<_, i64>(1)? as u64,
                        status: r.get(2)?,
                        ms: r.get::<_, i64>(3)? as u64,
                        size: 0,
                        cut: false,
                    })
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            });
        let mut rows = rows.unwrap_or_default();
        for row in &mut rows {
            // Not by id alone: SQLite gives a deleted row's id again.
            let same = |r: &&ResponseMeta| {
                (r.id, r.at, r.status, r.ms) == (row.id, row.at, row.status, row.ms)
            };
            (row.size, row.cut) = match listed.iter().find(same) {
                Some(r) => (r.size, r.cut),
                // From the kept JSON: no column of its own to fill for older rows.
                None => db
                    .query_row(
                        "SELECT length(CAST(json_extract(response, '$.body') AS BLOB)), \
                         coalesce(json_extract(response, '$.truncated'), 0) \
                         FROM responses WHERE id = ?1",
                        [row.id],
                        |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, i64>(1)?)),
                    )
                    .map_or((0, false), |(size, cut)| {
                        (size.unwrap_or_default() as usize, cut != 0)
                    }),
            };
        }
        listed.clone_from(&rows);
        rows
    }

    /// Each request's latest kept status, for the tree.
    pub fn last_statuses(&self) -> HashMap<PathBuf, u16> {
        let db = self.db();
        let sql = "SELECT path, status FROM responses \
                   WHERE id IN (SELECT MAX(id) FROM responses GROUP BY path)";
        let rows = db.prepare(sql).and_then(|mut q| {
            let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u16>(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        });
        let root = self.collections();
        (rows.unwrap_or_default().into_iter())
            .map(|(key, status)| (root.join(format!("{key}.toml")), status))
            .collect()
    }

    pub fn load_response(&self, id: i64) -> Result<crate::http::Response, String> {
        let db = self.db();
        let json: String = sql(db.query_row(
            "SELECT response FROM responses WHERE id = ?1",
            [id],
            |r| r.get(0),
        ))?;
        serde_json::from_str(&json).map_err(|e| e.to_string())
    }

    pub fn delete_response(&self, id: i64) -> Result<(), String> {
        let db = self.db();
        sql(db.execute("DELETE FROM responses WHERE id = ?1", [id])).map(drop)
    }

    pub fn clear_responses(&self, path: &Path) -> Result<(), String> {
        let key = self.key(path);
        let db = self.db();
        sql(db.execute("DELETE FROM responses WHERE path = ?1", [key])).map(drop)
    }

    /// The cookie jar as `Jar::to_json` wrote it; empty when there is none yet.
    pub fn load_cookies(&self) -> Result<String, String> {
        self.get_sealed(COOKIES)
    }

    pub fn save_cookies(&self, json: &str) -> Result<(), String> {
        self.put_sealed(COOKIES, json)
    }

    /// The repository's tree at the last sync (`sync::Base`, JSON).
    pub fn remote_base(&self) -> Option<String> {
        self.get("remote-base")
    }

    pub fn set_remote_base(&self, json: &str) -> Result<(), String> {
        self.put("remote-base", json)
    }

    /// What sync keeps sealed like environment secrets (`SYNC_TOKEN`, `SYNC_PASSPHRASE`).
    pub fn sync_secret(&self, name: &str) -> Result<Option<String>, String> {
        self.get(name)
            .map(|sealed| crate::vault::open(&sealed))
            .transpose()
    }

    /// Without unsealing it (which may ask the OS).
    pub fn has_sync_secret(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// Empty forgets it.
    pub fn set_sync_secret(&self, name: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            return sql(self.db().execute("DELETE FROM kv WHERE key = ?1", [name])).map(drop);
        }
        self.put(name, &crate::vault::seal(value)?)
    }

    /// The TOML tree as `export` writes it: paths from the workspace folder, with '/',
    /// and their text.
    pub fn tree_files(&self) -> Result<Vec<(String, String)>, String> {
        let plan = self.plan(&self.root)?;
        Ok((plan.files.into_iter())
            .map(|(path, text)| {
                let rel = path.strip_prefix(&self.root).unwrap_or(&path);
                (rel.to_string_lossy().replace('\\', "/"), text)
            })
            .collect())
    }

    /// OAuth tokens as `auth::export` wrote them; empty when there are none yet.
    pub fn load_tokens(&self) -> Result<String, String> {
        let kept = self.get_sealed(TOKENS);
        self.tokens_unread.store(kept.is_err(), Ordering::Relaxed);
        kept
    }

    pub fn tokens_unread(&self) -> bool {
        self.tokens_unread.load(Ordering::Relaxed)
    }

    pub fn save_tokens(&self, json: &str) -> Result<(), String> {
        self.put_sealed(TOKENS, json)
    }

    /// The files that may go to a host, as `uploads::allow` wrote them on this computer.
    pub fn load_uploads(&self) -> String {
        let Some(kept) = self.get("uploads") else {
            return String::new();
        };
        crate::vault::open_own("uploads", &kept).unwrap_or_else(|e| {
            log::warn!("the list of allowed uploads can't be used, each is asked about again: {e}");
            String::new()
        })
    }

    /// Lets `files` go to `host` from this machine, now and in later runs.
    pub fn allow_uploads(&self, host: &str, files: &[PathBuf]) {
        let kept = crate::uploads::allow(&self.load_uploads(), host, files)
            .and_then(|json| self.put("uploads", &crate::vault::seal_for("uploads", &json)?));
        if let Err(e) = kept {
            log::warn!("allowed for this run only: {e}");
        }
    }

    /// The user chose `file` in the window: one on a share may be read (`uploads::reach`),
    /// now and in later runs. It goes to no host by that.
    pub fn picked(&self, file: &str) {
        if crate::uploads::remote(file) {
            self.allow_uploads("", &[file.into()]);
        }
    }

    /// The capture's CA as the app keeps it; empty before its first use.
    pub fn load_capture_ca(&self) -> String {
        self.get("capture-ca").unwrap_or_default()
    }

    pub fn save_capture_ca(&self, json: &str) -> Result<(), String> {
        self.put("capture-ca", json)
    }

    /// The capture's rules, as JSON; empty before the first.
    pub fn load_capture_rules(&self) -> String {
        self.get("capture-rules").unwrap_or_default()
    }

    pub fn save_capture_rules(&self, json: &str) -> Result<(), String> {
        self.put("capture-rules", json)
    }

    /// Whether the capture lets other devices in (listens on every interface).
    pub fn load_capture_open(&self) -> bool {
        self.get("capture-open").is_some_and(|v| v == "1")
    }

    pub fn save_capture_open(&self, open: bool) -> Result<(), String> {
        self.put("capture-open", if open { "1" } else { "0" })
    }

    /// 9090, as Proxyman's, unless another was set.
    pub fn load_capture_port(&self) -> u16 {
        (self.get("capture-port"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(9090)
    }

    pub fn save_capture_port(&self, port: u16) -> Result<(), String> {
        self.put("capture-port", &port.to_string())
    }

    /// The system's proxy settings from before the capture pointed it at itself; empty
    /// when it doesn't.
    pub fn load_system_proxy(&self) -> String {
        self.get("system-proxy").unwrap_or_default()
    }

    pub fn save_system_proxy(&self, json: &str) -> Result<(), String> {
        self.put("system-proxy", json)
    }

    /// Where requests and folders live, as paths (see the module docs).
    pub fn collections(&self) -> PathBuf {
        self.root.join("collections")
    }

    /// "folder/request" as people read it (runner results, the status bar); `key` is the
    /// form that goes back through `request_path`.
    pub fn display_name(&self, path: &Path) -> String {
        let key = self.key(path);
        if !is_request(path) {
            return unescape_path(&key);
        }
        let name: Option<String> = (self.db())
            .query_row(
                "SELECT json_extract(request, '$.name') FROM requests WHERE path = ?1",
                [&key],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        let name = (name.filter(|n| !n.is_empty())).unwrap_or_else(|| unescape_name(leaf_of(&key)));
        match parent_of(&key) {
            "" => name,
            p => format!("{}/{name}", unescape_path(p)),
        }
    }

    /// Whether a request (`….toml`) or folder is in the workspace.
    pub fn exists(&self, path: &Path) -> bool {
        let key = self.key(path);
        let table = match is_request(path) {
            true => "requests",
            false if key.is_empty() => return true,
            false => "folders",
        };
        let query = format!("SELECT 1 FROM {table} WHERE path = ?1");
        self.db().query_row(&query, [&key], |_| Ok(())).is_ok()
    }

    /// Enabled variables of an environment (or the globals); secret values override shared ones.
    pub fn env_vars(&self, env: Option<&str>) -> Result<HashMap<String, String>, String> {
        let (shared, secret) = self.load_env(env)?;
        Ok(shared
            .into_iter()
            .chain(secret)
            .filter(|kv| kv.enabled)
            .map(|kv| (kv.key, kv.value))
            .collect())
    }

    /// Script writes (`pm.environment.set` …) go to the secret side: like Postman's
    /// "current value" they stay on this machine. `None` values remove the key.
    pub fn apply_changes(
        &self,
        env: Option<&str>,
        changes: &HashMap<String, Option<String>>,
    ) -> Result<(), String> {
        if changes.is_empty() {
            return Ok(());
        }
        let (shared, mut secret) = self.load_env(env)?;
        for (key, value) in changes {
            secret.retain(|kv| &kv.key != key);
            if let Some(v) = value {
                secret.push(KeyValue::new(key.clone(), v.clone()));
            }
        }
        self.save_env(env, &shared, &secret)
    }

    /// A value from a field's right-click menu, set where the variable is: a secret stays
    /// sealed on the secret side (the side in effect when it's on both), a shared one changes
    /// in place, files for git included. A new one goes to the side `secret` says. Enabled,
    /// so `{{key}}` gives the value.
    pub fn set_var(
        &self,
        env: Option<&str>,
        key: &str,
        value: &str,
        secret: bool,
    ) -> Result<(), String> {
        let (mut shared, mut secrets) = self.load_env(env)?;
        if !shared.iter().chain(&secrets).any(|kv| kv.key == key) {
            let side = if secret { &mut secrets } else { &mut shared };
            side.push(KeyValue::new(key, ""));
        }
        // From the end, as `env_vars` lets the last row win.
        let row = (shared.iter_mut().chain(&mut secrets).rev())
            .find(|kv| kv.key == key)
            .expect("added above if missing");
        (row.value, row.enabled) = (value.to_owned(), true);
        self.save_env(env, &shared, &secrets)
    }

    pub fn tree(&self) -> Vec<Node> {
        let db = self.db();
        let rows = |query: &str| -> rusqlite::Result<Vec<(String, String)>> {
            let mut q = db.prepare(query)?;
            let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect()
        };
        let folders = rows("SELECT path, settings FROM folders");
        let requests = || -> rusqlite::Result<Vec<Listed>> {
            let query = "SELECT path, method, ifnull(json_extract(request, '$.url'), ''), \
                         ifnull(json_extract(request, '$.name'), ''), \
                         ifnull(json_extract(request, '$.updated'), 0) FROM requests";
            let mut q = db.prepare(query)?;
            let rows = q.query_map([], |r| {
                Ok(Listed {
                    key: r.get(0)?,
                    method: r.get(1)?,
                    url: r.get(2)?,
                    name: r.get(3)?,
                    updated: r.get::<_, i64>(4)? as u64,
                })
            })?;
            rows.collect()
        };
        let requests = requests();
        drop(db);
        match (folders, requests) {
            (Ok(mut folders), Ok(requests)) => {
                let settings = (folders.iter_mut())
                    .filter_map(|(key, settings)| {
                        let f = serde_json::from_str::<Folder>(settings).ok()?;
                        Some((key.clone(), f))
                    })
                    .collect();
                folders.retain(|(key, _)| !key.is_empty());
                let mut inside: HashMap<&str, Inside> = HashMap::new();
                for (key, _) in &folders {
                    inside.entry(parent_of(key)).or_default().0.push(key);
                }
                for r in &requests {
                    inside.entry(parent_of(&r.key)).or_default().1.push(r);
                }
                self.nodes("", &inside, &settings)
            }
            (Err(e), _) | (_, Err(e)) => {
                log::error!("workspace database: {e}");
                Vec::new()
            }
        }
    }

    /// The folder's sort if it has one: its folders first, as below, then its requests by
    /// that. Else its own order if it has one; else (and for what it doesn't list) folders
    /// first, then requests, each by name ignoring case.
    fn nodes(
        &self,
        parent: &str,
        inside: &HashMap<&str, Inside>,
        settings: &HashMap<String, Folder>,
    ) -> Vec<Node> {
        let (folders, requests) = inside
            .get(parent)
            .map_or((&[][..], &[][..]), |(f, r)| (f, r));
        let mut subfolders: Vec<Node> = folders
            .iter()
            .map(|key| Node::Folder {
                name: unescape_name(leaf_of(key)),
                path: self.folder_at(key),
                children: self.nodes(key, inside, settings),
                sort: (settings.get(*key))
                    .map_or((SortBy::None, false), |f| (f.sort, f.descending)),
            })
            .collect();
        let mut here: Vec<Node> = requests
            .iter()
            .map(|r| Node::Request {
                name: match r.name.is_empty() {
                    true => unescape_name(leaf_of(&r.key)),
                    false => r.name.clone(),
                },
                path: self.request_at(&r.key),
                method: r.method.clone(),
                url: r.url.clone(),
                created: id_time(leaf_of(&r.key)),
                updated: r.updated,
            })
            .collect();
        default_sort(&mut subfolders);
        default_sort(&mut here);
        subfolders.extend(here);
        let folder = settings.get(parent);
        if let Some(order) = folder.map(|f| &f.order).filter(|o| !o.is_empty()) {
            let order: HashMap<&String, usize> = order.iter().zip(0..).collect();
            // Stable, so the unlisted follow in the default order.
            subfolders
                .sort_by_cached_key(|n| order.get(&tag(n.path())).copied().unwrap_or(usize::MAX));
        }
        if let Some(f) = folder.filter(|f| !f.sort.is_none()) {
            sort_requests(&mut subfolders, f.sort, f.descending);
        }
        subfolders
    }

    /// Puts `path` just before (or after) `target`, first moving it into target's folder;
    /// returns its new path.
    pub fn place(&self, path: &Path, target: &Path, after: bool) -> Result<PathBuf, String> {
        let dir = target.parent().ok_or("nothing to place it next to")?;
        let new = self.move_into(path, dir)?;
        if new == target {
            return Ok(new);
        }
        let tree = self.tree();
        let siblings = match dir == self.collections() {
            true => &tree[..],
            false => crate::docs::find(&tree, dir).ok_or("the folder is gone")?,
        };
        let mut order: Vec<String> = siblings.iter().map(|n| tag(n.path())).collect();
        order.retain(|t| *t != tag(&new));
        let at = (order.iter().position(|t| *t == tag(target))).ok_or("the target is gone")?;
        order.insert(at + after as usize, tag(&new));
        let mut default = siblings.to_vec();
        let (mut folders, mut requests): (Vec<Node>, Vec<Node>) = default
            .drain(..)
            .partition(|n| matches!(n, Node::Folder { .. }));
        default_sort(&mut folders);
        default_sort(&mut requests);
        let default: Vec<String> = folders
            .iter()
            .chain(&requests)
            .map(|n| tag(n.path()))
            .collect();
        let mut folder = self.load_folder(dir)?;
        folder.order = match order == default {
            true => Vec::new(),
            false => order,
        };
        // Put somewhere by hand: the folder's sort would put it back.
        folder.sort = SortBy::None;
        self.save_folder(dir, &folder)?;
        Ok(new)
    }

    pub fn load_request(&self, path: &Path) -> Result<Request, String> {
        let key = self.key(path);
        let json: Option<String> = sql(self
            .db()
            .query_row(
                "SELECT request FROM requests WHERE path = ?1",
                [&key],
                |r| r.get(0),
            )
            .optional())?;
        let json = json.ok_or_else(|| format!("no request \"{key}\""))?;
        let mut req: Request =
            serde_json::from_str(&json).map_err(|e| format!("request \"{key}\": {e}"))?;
        req.sync_params();
        req.inherited = self.inherited(path, None)?;
        Ok(req)
    }

    /// As `load_request`, under the environment `env` too: what to send it with.
    pub fn load_request_in(&self, path: &Path, env: Option<&str>) -> Result<Request, String> {
        let mut req = self.load_request(path)?;
        if env.is_some() {
            req.inherited = self.inherited(path, env)?;
        }
        Ok(req)
    }

    /// A folder without settings has the defaults.
    pub fn load_folder(&self, dir: &Path) -> Result<Folder, String> {
        let key = self.key(dir);
        let json: Option<String> = sql(self
            .db()
            .query_row(
                "SELECT settings FROM folders WHERE path = ?1",
                [&key],
                |r| r.get(0),
            )
            .optional())?;
        match json.as_deref() {
            None | Some("") => Ok(Folder::default()),
            Some(json) => serde_json::from_str(json).map_err(|e| format!("folder \"{key}\": {e}")),
        }
    }

    pub fn save_folder(&self, dir: &Path, folder: &Folder) -> Result<(), String> {
        let json = folder_json(folder)?;
        let key = self.key(dir);
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        ensure_folders(&tx, &key)?;
        sql(tx.execute(
            "INSERT OR REPLACE INTO folders (path, settings) VALUES (?1, ?2)",
            [&key, &json],
        ))?;
        sql(tx.commit())
    }

    /// What the globals, the environment `env` and every folder between `collections/`
    /// and the request (or folder) at `path` give it.
    pub fn inherited(&self, path: &Path, env: Option<&str>) -> Result<Inherited, String> {
        let root = self.collections();
        let mut dirs: Vec<&Path> = path
            .ancestors()
            .skip(1)
            .take_while(|d| *d != root && d.starts_with(&root))
            .collect();
        dirs.reverse();
        let mut out = Inherited::default();
        out.absorb(Source::Globals, &self.load_scope(None)?);
        if let Some(env) = env {
            out.absorb(
                Source::Environment(env.to_owned()),
                &self.load_scope(Some(env))?,
            );
        }
        for dir in dirs {
            let f = self.load_folder(dir)?;
            let vars = f
                .vars
                .into_iter()
                .filter(|v| v.enabled && !v.key.is_empty());
            out.vars.extend(vars.map(|v| (v.key, v.value)));
            out.absorb(Source::Folder(folder_name(&root, dir)), &f.scope);
        }
        Ok(out)
    }

    /// Creates the folders above it as needed, and the request when `path` ends in a name
    /// no request there has (`key`): a new id, with that name unless `req` has one. Its
    /// `updated` is now when anything in it changed.
    pub fn save_request(&self, path: &Path, req: &Request) -> Result<(), String> {
        let mut key = self.key(path);
        let mut req = req.clone();
        if !is_id(leaf_of(&key)) {
            if req.name.is_empty() {
                req.name = unescape_name(leaf_of(&key));
            }
            key = join_key(parent_of(&key), &new_id());
        }
        let old = self.stored(&key).ok();
        // Saved from what didn't carry it (an MCP client's JSON): it keeps its name.
        if let Some(old) = old.as_ref().filter(|_| req.name.is_empty()) {
            req.name = old.name.clone();
        }
        req.updated = match old {
            Some(old) if old.same_as(&req) => old.updated,
            _ => now_ms(),
        };
        let json = to_json(&req)?;
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        ensure_folders(&tx, parent_of(&key))?;
        sql(tx.execute(
            "INSERT OR REPLACE INTO requests (path, method, request) VALUES (?1, ?2, ?3)",
            [&key, &req.method, &json],
        ))?;
        sql(tx.commit())
    }

    /// `folder/name` (a `key`, or typed with plain names) → its path. Segments are escaped
    /// as needed, which also keeps `..` out.
    pub fn request_path(&self, name: &str) -> Result<PathBuf, String> {
        let name = name.trim().trim_matches('/');
        let name = name.strip_suffix(".toml").unwrap_or(name);
        let (dirs, file) = name.rsplit_once('/').unwrap_or(("", name));
        let mut path = self.collections();
        let normal = |s: &str| segment(&unescape_name(s));
        for dir in dirs.split('/').filter(|d| !d.is_empty()) {
            path.push(normal(dir)?);
        }
        let path = path.join(format!("{}.toml", normal(file)?));
        // The request a name stands for, by its id, when there is one.
        let key = self.key(&path);
        Ok(match is_id(leaf_of(&key)) {
            true => self.request_at(&key),
            false => path,
        })
    }

    /// Every request under `scope` (a folder or a single request), in tree order, with
    /// display names, under the environment `env`.
    pub fn load_requests_in(
        &self,
        scope: &Path,
        env: Option<&str>,
    ) -> Result<Vec<(String, Request)>, String> {
        let mut paths = Vec::new();
        requests_in(&self.tree(), scope, &mut paths);
        if paths.is_empty() {
            return Err(tf("no requests under {}", &[&self.display_name(scope)]));
        }
        self.load_requests(&paths, env).into_iter().collect()
    }

    /// Each of `paths` with its full name, as `load_request_in` gives it, what a folder's
    /// requests inherit read once.
    pub fn load_requests(
        &self,
        paths: &[PathBuf],
        env: Option<&str>,
    ) -> Vec<Result<(String, Request), String>> {
        let mut above: HashMap<&Path, (String, Inherited)> = HashMap::new();
        let mut loaded = Vec::with_capacity(paths.len());
        for path in paths {
            let key = self.key(path);
            let dir = path.parent().unwrap_or(path);
            loaded.push((|| {
                let mut req = self.stored(&key)?;
                req.sync_params();
                if !above.contains_key(dir) {
                    above.insert(dir, (self.display_name(dir), self.inherited(path, env)?));
                }
                let (folder, inherited) = &above[dir];
                req.inherited = inherited.clone();
                let name = match req.name.is_empty() {
                    true => unescape_name(leaf_of(&key)),
                    false => req.name.clone(),
                };
                let name = match folder.is_empty() {
                    true => name,
                    false => format!("{folder}/{name}"),
                };
                Ok((name, req))
            })());
        }
        loaded
    }

    /// Differs once anything in the workspace was written, by this process or another.
    pub fn version(&self) -> (i64, u64) {
        let db = self.db();
        let others = db.query_row("PRAGMA data_version", [], |r| r.get(0));
        (others.unwrap_or_default(), db.total_changes())
    }

    /// A new request named `name` in `dir`; others there may have that name too.
    pub fn create_request(&self, dir: &Path, name: &str) -> Result<PathBuf, String> {
        let path = new_request_in(dir);
        let req = Request {
            name: request_name(name)?,
            ..Default::default()
        };
        self.save_request(&path, &req)?;
        Ok(path)
    }

    pub fn create_folder(&self, dir: &Path, name: &str) -> Result<PathBuf, String> {
        let path = dir.join(folder_segment(name)?);
        if self.exists(&path) {
            return Err(tf("\"{}\" already exists", &[&name]));
        }
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        ensure_folders(&tx, &self.key(&path))?;
        sql(tx.commit())?;
        Ok(path)
    }

    /// Renames a request or folder in place; returns the new path, which for a request is
    /// the one it had: a name is only a field of it.
    pub fn rename(&self, path: &Path, name: &str) -> Result<PathBuf, String> {
        if is_request(path) {
            let key = self.key(path);
            let mut req = self.stored(&key)?;
            req.name = request_name(name)?;
            let path = self.request_at(&key);
            self.save_request(&path, &req)?;
            return Ok(path);
        }
        let new = path.with_file_name(folder_segment(name)?);
        // OK on an unchanged name: it is itself, not another one already there.
        if new == path {
            return Ok(new);
        }
        if self.exists(&new) {
            return Err(tf("\"{}\" already exists", &[&name.trim()]));
        }
        self.relocate(path, &new)?;
        // Keep its place among its siblings.
        let dir = path.parent().unwrap_or(path);
        let mut folder = self.load_folder(dir)?;
        if let Some(t) = folder.order.iter_mut().find(|t| **t == tag(path)) {
            *t = tag(&new);
            self.save_folder(dir, &folder)?;
        }
        Ok(new)
    }

    /// Moves a request or folder into `folder` (the collections root included), keeping
    /// its name; returns the new path.
    pub fn move_into(&self, path: &Path, folder: &Path) -> Result<PathBuf, String> {
        let name = path.file_name().unwrap_or_default();
        let new = folder.join(name);
        if folder.starts_with(path) {
            return Err(t("A folder can't go inside itself").into());
        }
        if new == path {
            return Ok(new);
        }
        if self.exists(&new) {
            let name = Path::new(name)
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            return Err(tf("\"{}\" already exists there", &[&name]));
        }
        self.relocate(path, &new)?;
        Ok(new)
    }

    /// Re-keys a request (or a folder and everything in it) from `path` to `new`.
    fn relocate(&self, path: &Path, new: &Path) -> Result<(), String> {
        let request = is_request(path);
        let (old_key, new_key) = (self.key(path), self.key(new));
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        let tables: &[&str] = match request {
            true => &["requests", "responses"],
            false => &["folders", "requests", "responses"],
        };
        let rows = rows_of(request);
        for table in tables {
            let update = format!(
                "UPDATE {table} SET path = ?2 || substr(path, length(?1) + 1) WHERE {rows}"
            );
            sql(tx.execute(&update, [&old_key, &new_key]))?;
        }
        sql(tx.commit())
    }

    /// The first free "<name> copy", "<name> copy 2", … next to the folder `path`.
    fn copy_of(&self, path: &Path) -> PathBuf {
        // A dot in a folder name is not an extension.
        let stem = path.file_name().unwrap_or_default().to_string_lossy();
        (1..)
            .map(|n| path.with_file_name(copy_name(&stem, n)))
            .find(|p| !self.exists(p))
            .expect("some name is free")
    }

    /// Copies a request next to itself as "<name> copy", or a whole folder as "<name> copy"
    /// ("copy 2", …), with what `copied` takes along; the requests copied get ids of their
    /// own.
    pub fn duplicate(&self, path: &Path, copied: &Copied) -> Result<PathBuf, String> {
        if is_request(path) {
            let key = self.key(path);
            let mut req = self.stored(&key)?;
            copied.trim_request(&mut req);
            req.name = copy_name(&req.name, 1);
            let new = self.request_at(&join_key(parent_of(&key), &new_id()));
            self.save_request(&new, &req)?;
            return Ok(new);
        }
        let new = self.copy_of(path);
        let (old_key, new_key) = (self.key(path), self.key(&new));
        let moved = |key: &str| format!("{new_key}{}", &key[old_key.len()..]);
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        let rows = |table: &str, columns: &str| -> Result<Vec<(String, String, String)>, String> {
            let query = format!(
                "SELECT path, {columns} FROM {table} WHERE {}",
                rows_of(false)
            );
            let mut q = sql(tx.prepare(&query))?;
            let rows = sql(q.query_map([&old_key], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
            sql(rows.collect())
        };
        let requests = rows("requests", "method, request")?;
        let folders = rows("folders", "settings, ''")?;
        let ids: HashMap<&str, String> = (requests.iter())
            .map(|(key, ..)| (leaf_of(key), new_id()))
            .collect();
        for (key, method, json) in &requests {
            let mut json = json.clone();
            if *copied != Copied::default() {
                let mut req: Request =
                    serde_json::from_str(&json).map_err(|e| format!("request \"{key}\": {e}"))?;
                copied.trim_request(&mut req);
                json = to_json(&req)?;
            }
            let key = join_key(&moved(parent_of(key)), &ids[leaf_of(key)]);
            let insert = "INSERT INTO requests (path, method, request) VALUES (?1, ?2, ?3)";
            sql(tx.execute(insert, [&key, method, &json]))?;
        }
        for (key, settings, _) in &folders {
            let mut settings = settings.clone();
            if !settings.is_empty() {
                let mut folder: Folder = serde_json::from_str(&settings)
                    .map_err(|e| format!("folder \"{key}\": {e}"))?;
                for t in &mut folder.order {
                    if let Some(id) = ids.get(t.as_str()) {
                        *t = id.clone();
                    }
                }
                copied.trim_folder(&mut folder);
                settings = folder_json(&folder)?;
            }
            let insert = "INSERT INTO folders (path, settings) VALUES (?1, ?2)";
            sql(tx.execute(insert, [&moved(key), &settings]))?;
        }
        sql(tx.commit())?;
        Ok(new)
    }

    pub fn delete(&self, path: &Path) -> Result<(), String> {
        let key = self.key(path);
        let request = is_request(path);
        let tables: &[&str] = match request {
            true => &["requests", "responses"],
            false => &["folders", "requests", "responses"],
        };
        let rows = rows_of(request);
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        for table in tables {
            let delete = format!("DELETE FROM {table} WHERE {rows}");
            sql(tx.execute(&delete, [&key]))?;
        }
        sql(tx.commit())
    }

    pub fn env_names(&self) -> Vec<String> {
        let db = self.db();
        let names = db
            .prepare("SELECT name FROM envs WHERE name != ''")
            .and_then(|mut q| {
                let rows = q.query_map([], |r| r.get::<_, String>(0))?;
                rows.collect::<rusqlite::Result<Vec<_>>>()
            });
        let mut names = names.unwrap_or_default();
        names.sort_by_key(|n| n.to_lowercase());
        names
    }

    /// Returns (shared, secret) variables; an environment that isn't there has none.
    pub fn load_env(&self, env: Option<&str>) -> Result<(Vec<KeyValue>, Vec<KeyValue>), String> {
        let name = env.unwrap_or("");
        let row: Option<(String, String)> = sql(self
            .db()
            .query_row(
                "SELECT shared, secret FROM envs WHERE name = ?1",
                [name],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional())?;
        let Some((shared, secret)) = row else {
            return Ok((Vec::new(), Vec::new()));
        };
        let parse = |json: &str| {
            serde_json::from_str(json).map_err(|e| format!("environment \"{name}\": {e}"))
        };
        let secret = crate::vault::open(&secret)
            .map_err(|e| format!("environment \"{name}\": its secrets can't be opened: {e}"))?;
        Ok((parse(&shared)?, parse(&secret)?))
    }

    pub fn save_env(
        &self,
        env: Option<&str>,
        shared: &[KeyValue],
        secret: &[KeyValue],
    ) -> Result<(), String> {
        if let Some(name) = env {
            valid_name(name)?;
        }
        let keep = |vars: &[KeyValue]| {
            let vars: Vec<&KeyValue> = vars.iter().filter(|v| !v.key.is_empty()).collect();
            to_json(&vars)
        };
        let secret = crate::vault::seal(&keep(secret)?)
            .map_err(|e| format!("secrets aren't saved unencrypted, and sealing failed: {e}"))?;
        sql(self.db().execute(
            "INSERT INTO envs (name, shared, secret) VALUES (?1, ?2, ?3) \
             ON CONFLICT(name) DO UPDATE SET shared = excluded.shared, secret = excluded.secret",
            [env.unwrap_or(""), &keep(shared)?, &secret],
        ))
        .map(drop)
    }

    /// What an environment (`None`: the globals) gives every request besides variables.
    pub fn load_scope(&self, env: Option<&str>) -> Result<Scope, String> {
        let name = env.unwrap_or("");
        let json: Option<String> = sql(self
            .db()
            .query_row("SELECT scope FROM envs WHERE name = ?1", [name], |r| {
                r.get(0)
            })
            .optional())?;
        match json.as_deref() {
            None | Some("") => Ok(Scope::default()),
            Some(json) => {
                serde_json::from_str(json).map_err(|e| format!("environment \"{name}\": {e}"))
            }
        }
    }

    /// Creates the environment, without variables, when it isn't there.
    pub fn save_scope(&self, env: Option<&str>, scope: &Scope) -> Result<(), String> {
        let mut scope = scope.clone();
        scope.headers.retain(|h| !h.key.is_empty());
        scope.params.retain(|p| !p.key.is_empty());
        let json = match scope.is_empty() {
            true => String::new(),
            false => to_json(&scope)?,
        };
        let name = env.unwrap_or("");
        let update = "UPDATE envs SET scope = ?2 WHERE name = ?1";
        if sql(self.db().execute(update, [name, &json]))? == 0 {
            self.save_env(env, &[], &[])?;
            sql(self.db().execute(update, [name, &json]))?;
        }
        Ok(())
    }

    /// Saves a new environment, never over one: a same-named environment may hold this
    /// machine's secrets. Returns the name given ("<name> copy" when taken).
    pub fn add_env(
        &self,
        name: &str,
        shared: &[KeyValue],
        secret: &[KeyValue],
    ) -> Result<String, String> {
        let names = self.env_names();
        let name = std::iter::once(name.to_owned())
            .chain((1..).map(|n| copy_name(name, n)))
            .find(|n| !names.contains(n))
            .expect("some name is free");
        self.save_env(Some(&name), shared, secret)?;
        Ok(name)
    }

    pub fn delete_env(&self, name: &str) -> Result<(), String> {
        sql(self
            .db()
            .execute("DELETE FROM envs WHERE name = ?1", [name]))
        .map(drop)
    }

    pub fn load_state(&self) -> State {
        let state = self.get("state");
        state
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    pub fn save_state(&self, state: &State) {
        // Losing UI state is harmless; don't bother the user about it.
        if let Ok(json) = to_json(state) {
            let _ = self.put("state", &json);
        }
    }

    /// Unsaved edits of the open tabs, by request: what quitting, or being killed, leaves
    /// for the next start. Apart from `state`, which is written on every click.
    pub fn load_drafts(&self) -> Vec<(PathBuf, Request)> {
        let drafts = self.get("drafts");
        (drafts.and_then(|json| serde_json::from_str(&json).ok())).unwrap_or_default()
    }

    pub fn save_drafts(&self, drafts: &[(PathBuf, Request)]) -> Result<(), String> {
        self.put("drafts", &to_json(&drafts)?)
    }

    /// Where the GPUI window was left: its un-maximized place, and whether it was
    /// maximized or full screen over it.
    pub fn load_window(&self) -> Option<WindowPlace> {
        serde_json::from_str(&self.get("window")?).ok()
    }

    pub fn save_window(&self, place: &WindowPlace) {
        if let Ok(json) = to_json(place) {
            let _ = self.put("window", &json);
        }
    }

    /// Reads the TOML tree under `dir` (see the module docs) in place of the requests,
    /// folders and environments here: what it doesn't have is deleted, except the globals
    /// when there's no globals.toml. Secrets stay. `first` also reads what workspaces from
    /// before the database kept per machine. Returns how many requests were read.
    fn import(&self, dir: &Path, first: bool) -> Result<usize, String> {
        let mut folders = Vec::new();
        let mut requests = Vec::new();
        read_tree(&dir.join("collections"), "", &mut folders, &mut requests)?;
        let mut envs = vec![(String::new(), dir.join("globals.toml"))];
        let env_dir = dir.join("environments");
        for entry in fs::read_dir(&env_dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if is_request(&path) && !stem.ends_with(SECRET_SUFFIX) {
                envs.push((stem.to_owned(), path.clone()));
            }
        }
        let env_names: HashSet<String> = envs.iter().map(|(name, _)| name.clone()).collect();
        let mut vars = Vec::new();
        for (name, path) in envs {
            let file = read_env(&path)?;
            let scope = file.as_ref().map(|f| f.scope.clone());
            let shared = file.map(|f| f.vars);
            let secret = match (first, &shared) {
                (true, _) => read_vars(&path.with_file_name(format!(
                    "{}{SECRET_SUFFIX}.toml",
                    path.file_stem().unwrap_or_default().to_string_lossy()
                )))?,
                // Secrets are never exported: keep this machine's.
                (false, Some(_)) => {
                    let env = Some(name.as_str()).filter(|n| !n.is_empty());
                    Some(self.load_env(env)?.1)
                }
                (false, None) => None,
            };
            // Globals without a file have nothing to replace.
            if shared.is_some() || secret.is_some() {
                let (shared, secret) = (shared.unwrap_or_default(), secret.unwrap_or_default());
                vars.push((name, shared, secret, scope.unwrap_or_default()));
            }
        }
        self.put_tree(&folders, &requests)?;
        for (name, shared, secret, scope) in vars {
            let env = Some(name.as_str()).filter(|n| !n.is_empty());
            self.save_env(env, &shared, &secret)?;
            self.save_scope(env, &scope)?;
        }
        let folder_keys = folders.iter().map(|(k, _)| k.clone()).collect();
        let request_keys = requests.iter().map(|(k, _)| k.clone()).collect();
        self.keep_only(&folder_keys, &request_keys, &env_names)?;
        if first {
            self.import_local(dir)?;
        }
        Ok(requests.len())
    }

    /// Deletes the folders, requests and environments not named: they were deleted where
    /// the tree came from. The root folder and the globals always stay.
    fn keep_only(
        &self,
        folders: &HashSet<String>,
        requests: &HashSet<String>,
        envs: &HashSet<String>,
    ) -> Result<(), String> {
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        for (table, column, keep) in [
            ("folders", "path", folders),
            ("requests", "path", requests),
            ("envs", "name", envs),
        ] {
            let rows: Vec<String> = {
                let mut q = sql(tx.prepare(&format!("SELECT {column} FROM {table}")))?;
                let rows = sql(q.query_map([], |r| r.get(0)))?;
                sql(rows.collect())?
            };
            for row in rows.iter().filter(|r| !r.is_empty() && !keep.contains(*r)) {
                let delete = format!("DELETE FROM {table} WHERE {column} = ?1");
                sql(tx.execute(&delete, [row]))?;
            }
        }
        sql(tx.commit())
    }

    /// Folders (settings as JSON, "" for none) and requests, all or none.
    fn put_tree(
        &self,
        folders: &[(String, String)],
        requests: &[(String, Request)],
    ) -> Result<(), String> {
        let mut db = self.db();
        let tx = sql(db.transaction())?;
        for (key, settings) in folders {
            ensure_folders(&tx, key)?;
            sql(tx.execute(
                "INSERT OR REPLACE INTO folders (path, settings) VALUES (?1, ?2)",
                [key, settings],
            ))?;
        }
        for (key, req) in requests {
            ensure_folders(&tx, parent_of(key))?;
            sql(tx.execute(
                "INSERT OR REPLACE INTO requests (path, method, request) VALUES (?1, ?2, ?3)",
                [key, &req.method, &to_json(req)?],
            ))?;
        }
        sql(tx.commit())
    }

    /// Adds a top-level folder `name` ("<name> copy" when taken, so nothing is replaced)
    /// holding `folders` and `requests`, keyed below it ("" is the folder itself) by
    /// segments made with `escape_name`.
    pub fn add_tree(
        &self,
        name: &str,
        folders: &[(String, Folder)],
        requests: &[(String, Request)],
    ) -> Result<PathBuf, String> {
        let dir = self.collections().join(folder_segment(name)?);
        let dir = match self.exists(&dir) {
            true => self.copy_of(&dir),
            false => dir,
        };
        let top = self.key(&dir);
        let under = |key: &str| -> Result<String, String> {
            for part in key.split('/').filter(|p| !p.is_empty()) {
                if *part != escape_name(&unescape_name(part)) {
                    return Err(format!("\"{part}\" isn't an escaped name"));
                }
            }
            Ok(match key.is_empty() {
                true => top.clone(),
                false => format!("{top}/{key}"),
            })
        };
        // Requests keyed by name (as importers make them) get ids; their names were their
        // keys' unless they carry one, which may repeat.
        let mut ids: HashMap<String, String> = HashMap::new();
        let requests: Vec<(String, Request)> = requests
            .iter()
            .map(|(key, r)| {
                let mut r = r.clone();
                if r.name.is_empty() {
                    r.name = unescape_name(leaf_of(key));
                }
                let id = new_id();
                ids.insert(key.clone(), id.clone());
                Ok((join_key(&under(parent_of(key))?, &id), r))
            })
            .collect::<Result<_, String>>()?;
        let folders: Vec<(String, String)> = folders
            .iter()
            .map(|(key, f)| {
                let mut f = f.clone();
                for t in f.order.iter_mut().filter(|t| !t.ends_with('/')) {
                    if let Some(id) = ids.get(&join_key(key, t)) {
                        *t = id.clone();
                    }
                }
                Ok((under(key)?, folder_json(&f)?))
            })
            .collect::<Result<_, String>>()?;
        self.put_tree(&folders, &requests)?;
        Ok(dir)
    }

    /// History, cookies and UI state of a workspace from before the database.
    fn import_local(&self, dir: &Path) -> Result<(), String> {
        let read = |name: &str| match fs::read_to_string(dir.join(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("read {name}: {e}")),
            Ok(text) => Ok(Some(text)),
        };
        if let Some(text) = read(HISTORY)? {
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            for line in &lines[lines.len().saturating_sub(MAX_HISTORY)..] {
                sql(self
                    .db()
                    .execute("INSERT INTO history (entry) VALUES (?1)", [line]))?;
            }
        }
        if let Some(json) = read(".cookies.json")? {
            self.save_cookies(&json)?;
        }
        // A state that no longer parses is only UI state: start fresh rather than refuse.
        if let Some(state) = read(".state.toml")?.and_then(|t| toml::from_str::<State>(&t).ok()) {
            self.save_state(&state);
        }
        Ok(())
    }

    /// Brings the database and the TOML tree in the workspace folder into step, so the
    /// folder can go through git: whichever side changed since they last were in step wins,
    /// the database by writing the tree, the files (a git pull) by being read in. When both
    /// changed, nothing is touched and `resolve` takes the user's pick.
    pub fn sync(&self) -> Result<Synced, String> {
        let files = tree_stats(&self.root);
        let (mine, plan) = self.mine()?;
        let disk = self.disk(&files)?;
        // Never in step before: an empty folder takes the database, a tree it doesn't
        // match has to be asked about.
        let last = self
            .get(SYNCED)
            .unwrap_or_else(|| fingerprint(&self.root, &[]));
        if mine == disk {
            // Runs on every focus change: nothing to write, not even the fingerprint again.
            return match disk == last {
                true => Ok(Synced::Same),
                false => self.put(SYNCED, &disk).map(|_| Synced::Same),
            };
        }
        let synced = if disk == last || files.is_empty() {
            // A tree gone altogether is a folder deleted or moved by mistake far more
            // often than everything deleted on purpose elsewhere: write it again.
            let plan = plan.map_or_else(|| self.plan(&self.root), Ok)?;
            self.write(&self.root, &plan)?;
            Synced::Exported
        } else if mine == last {
            self.import(&self.root, false)?;
            // In the tree's own layout, so the next look finds both sides the same.
            self.export(&self.root)?;
            Synced::Imported
        } else {
            return Ok(Synced::Conflict);
        };
        self.put(SYNCED, &self.disk(&tree_stats(&self.root))?)?;
        Ok(synced)
    }

    /// After `Synced::Conflict`: the files replace the database, or the other way round.
    pub fn resolve(&self, use_files: bool) -> Result<(), String> {
        if use_files {
            self.import(&self.root, false)?;
        }
        self.export(&self.root)?;
        self.put(SYNCED, &self.disk(&tree_stats(&self.root))?)
    }

    /// The `fingerprint` of the tree the database would write, and that tree when it had to
    /// be laid out: not while the rows are as they last were, as `sync` runs on every focus
    /// change.
    fn mine(&self) -> Result<(String, Option<Plan>), String> {
        use std::hash::{Hash, Hasher};
        let version = self.version();
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kept) = written.as_ref().filter(|w| w.version == version) {
            return Ok((kept.fingerprint.clone(), None));
        }
        let rows = self.rows()?;
        let mut hasher = std::hash::DefaultHasher::new();
        rows.hash(&mut hasher);
        let stamp = hasher.finish();
        if let Some(kept) = written.as_mut().filter(|w| w.rows == stamp) {
            kept.version = version;
            return Ok((kept.fingerprint.clone(), None));
        }
        let plan = plan_of(&self.root, &rows)?;
        let fingerprint = fingerprint(&self.root, &plan.files);
        *written = Some(Written {
            version,
            rows: stamp,
            fingerprint: fingerprint.clone(),
        });
        Ok((fingerprint, Some(plan)))
    }

    /// The `fingerprint` of the tree files, read only when one changed size or time since
    /// the last look: `sync` runs on every focus change, and reading a thousand requests
    /// from a network folder took over a second each time.
    // ponytail: an edit that keeps the size within one time step of the file system (2 s
    // on FAT) is missed until the next change; hash the files' contents if that bites.
    fn disk(&self, files: &[(PathBuf, fs::Metadata)]) -> Result<String, String> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        for (path, meta) in files {
            (path, meta.len(), meta.modified().ok()).hash(&mut hasher);
        }
        let stamp = hasher.finish();
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, known)) = &*seen
            && *at == stamp
        {
            return Ok(known.clone());
        }
        let texts: Vec<(PathBuf, String)> = (files.iter())
            .map(|(path, _)| Ok((path.clone(), read_text(path)?)))
            .collect::<Result<_, String>>()?;
        let known = fingerprint(&self.root, &texts);
        *seen = Some((stamp, known.clone()));
        Ok(known)
    }

    /// Writes the TOML tree (see the module docs) under `dir`, for git: no secrets, history,
    /// cookies or UI state. Request, folder and environment files the database no longer
    /// has are removed so the tree matches it; other files (a .proto, a data file) stay.
    /// Returns how many requests were written.
    fn export(&self, dir: &Path) -> Result<usize, String> {
        let plan = self.plan(dir)?;
        self.write(dir, &plan)?;
        Ok(plan.requests)
    }

    fn plan(&self, dir: &Path) -> Result<Plan, String> {
        plan_of(dir, &self.rows()?)
    }

    fn rows(&self) -> Result<Rows, String> {
        let db = self.db();
        let rows = |query: &str| -> Result<Vec<(String, String)>, String> {
            let mut q = sql(db.prepare(query))?;
            let rows = sql(q.query_map([], |r| Ok((r.get(0)?, r.get(1)?))))?;
            sql(rows.collect())
        };
        let mut envs = sql(db.prepare("SELECT name, shared, scope FROM envs"))?;
        let envs = sql(envs.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))))?;
        Ok(Rows {
            folders: rows("SELECT path, settings FROM folders")?,
            requests: rows("SELECT path, request FROM requests")?,
            envs: sql(envs.collect())?,
        })
    }

    fn write(&self, dir: &Path, plan: &Plan) -> Result<(), String> {
        let Plan { files, folders, .. } = plan;
        let collections = dir.join("collections");
        let env_dir = dir.join("environments");
        let wanted: HashSet<&Path> = files.iter().map(|(p, _)| p.as_path()).collect();
        prune(&collections, &wanted, folders)?;
        for entry in fs::read_dir(&env_dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let secret = path
                .file_stem()
                .is_some_and(|s| s.to_string_lossy().ends_with(SECRET_SUFFIX));
            if is_request(&path) && !secret && !wanted.contains(path.as_path()) {
                fs::remove_file(&path).map_err(|e| format!("delete {}: {e}", path.display()))?;
            }
        }
        for dir in folders {
            fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        }
        fs::create_dir_all(&env_dir).map_err(|e| format!("create {}: {e}", env_dir.display()))?;
        for (path, text) in files {
            // Unchanged files keep their time stamp, and git sees nothing to look at.
            if fs::read_to_string(path).is_ok_and(|old| old.replace("\r\n", "\n") == *text) {
                continue;
            }
            write_atomic(path, text)?;
        }
        Ok(())
    }
}

/// What the tree files are written from, as stored.
#[derive(Hash)]
struct Rows {
    folders: Vec<(String, String)>,
    requests: Vec<(String, String)>,
    /// Name, shared variables, scope.
    envs: Vec<(String, String, String)>,
}

fn plan_of(dir: &Path, rows: &Rows) -> Result<Plan, String> {
    let mut files: Vec<(PathBuf, String)> = Vec::new();
    let mut folders: HashSet<PathBuf> = HashSet::new();
    let collections = dir.join("collections");
    folders.insert(collections.clone());
    let place = |key: &str| {
        let parts = key.split('/').filter(|p| !p.is_empty());
        parts.fold(collections.clone(), |path, part| path.join(part))
    };
    for (key, settings) in &rows.folders {
        let at = place(key);
        if !settings.is_empty() {
            let folder: Folder =
                serde_json::from_str(settings).map_err(|e| format!("folder \"{key}\": {e}"))?;
            let text = toml::to_string_pretty(&folder).map_err(|e| e.to_string())?;
            files.push((at.join(FOLDER), text));
        }
        folders.extend(
            at.ancestors()
                .take_while(|a| a.starts_with(&collections))
                .map(Path::to_path_buf),
        );
    }
    for (key, json) in &rows.requests {
        let req: Request =
            serde_json::from_str(json).map_err(|e| format!("request \"{key}\": {e}"))?;
        let (parent, name) = key.rsplit_once('/').unwrap_or(("", key));
        let text = toml::to_string_pretty(&req).map_err(|e| e.to_string())?;
        files.push((place(parent).join(format!("{name}.toml")), text));
        folders.extend(
            place(parent)
                .ancestors()
                .take_while(|a| a.starts_with(&collections))
                .map(Path::to_path_buf),
        );
    }
    let env_dir = dir.join("environments");
    for (name, shared, scope) in &rows.envs {
        let vars: Vec<KeyValue> =
            serde_json::from_str(shared).map_err(|e| format!("environment \"{name}\": {e}"))?;
        let scope: Scope = match scope.as_str() {
            "" => Scope::default(),
            json => {
                serde_json::from_str(json).map_err(|e| format!("environment \"{name}\": {e}"))?
            }
        };
        let text = toml::to_string_pretty(&EnvFile { vars, scope }).map_err(|e| e.to_string())?;
        let path = match name.is_empty() {
            true => dir.join("globals.toml"),
            false => env_dir.join(format!("{name}.toml")),
        };
        files.push((path, text));
    }
    Ok(Plan {
        files,
        folders,
        requests: rows.requests.len(),
    })
}

/// What `export` writes: each file with its text, and the folders, empty ones included.
struct Plan {
    files: Vec<(PathBuf, String)>,
    folders: HashSet<PathBuf>,
    requests: usize,
}

#[derive(Debug, PartialEq)]
pub enum Synced {
    Same,
    Exported,
    Imported,
    /// Both changed since they were last in step.
    Conflict,
}

/// The kv entry holding the tree's `fingerprint` when it last matched the database.
const SYNCED: &str = "synced";

/// The tree files under `root` that `export` writes and prunes, unread.
fn tree_stats(root: &Path) -> Vec<(PathBuf, fs::Metadata)> {
    // Windows hands a folder's metadata over with its listing; asking per file would cost a
    // round trip each in a network folder. Links are followed, as `is_dir` did.
    fn stat(entry: fs::DirEntry) -> Option<(PathBuf, fs::Metadata)> {
        let path = entry.path();
        let meta = match entry.metadata() {
            Ok(m) if m.is_symlink() => fs::metadata(&path),
            m => m,
        };
        meta.ok().map(|m| (path, m))
    }
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, fs::Metadata)>) {
        for (path, meta) in fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(stat)
        {
            if meta.is_dir() {
                walk(&path, out);
            } else if is_request(&path) {
                out.push((path, meta));
            }
        }
    }
    let mut out = Vec::new();
    walk(&root.join("collections"), &mut out);
    for (path, meta) in fs::read_dir(root.join("environments"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(stat)
    {
        let secret =
            (path.file_stem()).is_some_and(|s| s.to_string_lossy().ends_with(SECRET_SUFFIX));
        if is_request(&path) && !secret {
            out.push((path, meta));
        }
    }
    let globals = root.join("globals.toml");
    if let Ok(meta) = fs::metadata(&globals) {
        out.push((globals, meta));
    }
    out
}

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))
}

/// One value for a set of tree files, whatever order they're listed in. Line endings don't
/// count: git may check files out with CRLF.
fn fingerprint(root: &Path, files: &[(PathBuf, String)]) -> String {
    use std::hash::{Hash, Hasher};
    let mut files: Vec<(String, String)> = (files.iter())
        .map(|(path, text)| {
            let rel = path.strip_prefix(root).unwrap_or(path);
            let rel = rel.to_string_lossy().replace('\\', "/");
            (rel, text.replace("\r\n", "\n"))
        })
        .collect();
    files.sort();
    // ponytail: SipHash with fixed keys, stable within a Rust release; a new one may
    // change it, which only reads the unchanged tree back in once.
    let mut hasher = std::hash::DefaultHasher::new();
    files.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// Folders and requests under `dir`, whose tree path is `key`.
fn read_tree(
    dir: &Path,
    key: &str,
    folders: &mut Vec<(String, String)>,
    requests: &mut Vec<(String, Request)>,
) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("read {}: {e}", dir.display())),
        Ok(entries) => entries,
    };
    let settings = match fs::read_to_string(dir.join(FOLDER)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("read {}: {e}", dir.join(FOLDER).display())),
        Ok(text) => {
            let mut folder: Folder = toml::from_str(&text)
                .map_err(|e| format!("parse {}: {e}", dir.join(FOLDER).display()))?;
            upgrade_order(key, &mut folder.order);
            to_json(&folder)?
        }
    };
    folders.push((key.to_owned(), settings));
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let child = |name: &str| match key.is_empty() {
            true => name.to_owned(),
            false => format!("{key}/{name}"),
        };
        if path.is_dir() {
            read_tree(&path, &child(&name), folders, requests)?;
        } else if let Some(stem) = name.strip_suffix(".toml") {
            let text =
                fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
            let mut req: Request =
                toml::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
            // A file from before ids, named by its request.
            if !is_id(stem) && req.name.is_empty() {
                req.name = unescape_name(stem);
            }
            requests.push((upgrade_key(&child(stem)), req));
        }
    }
    Ok(())
}

/// `None` when the file isn't there.
fn read_env(path: &Path) -> Result<Option<EnvFile>, String> {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
        Ok(text) => toml::from_str::<EnvFile>(&text)
            .map(Some)
            .map_err(|e| format!("parse {}: {e}", path.display())),
    }
}

fn read_vars(path: &Path) -> Result<Option<Vec<KeyValue>>, String> {
    Ok(read_env(path)?.map(|f| f.vars))
}

/// Removes `.toml` files under `dir` that aren't `wanted`, then folders that end up empty
/// and aren't `folders`.
fn prune(dir: &Path, wanted: &HashSet<&Path>, folders: &HashSet<PathBuf>) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("read {}: {e}", dir.display())),
        Ok(entries) => entries,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            prune(&path, wanted, folders)?;
        } else if is_request(&path) && !wanted.contains(path.as_path()) {
            fs::remove_file(&path).map_err(|e| format!("delete {}: {e}", path.display()))?;
        }
    }
    let empty = fs::read_dir(dir).is_ok_and(|mut d| d.next().is_none());
    if empty && !folders.contains(dir) {
        fs::remove_dir(dir).map_err(|e| format!("delete {}: {e}", dir.display()))?;
    }
    Ok(())
}

/// "users/admin" as people read it.
pub fn folder_name(root: &Path, dir: &Path) -> String {
    let rel = dir.strip_prefix(root).unwrap_or(dir);
    unescape_path(&rel.to_string_lossy().replace('\\', "/"))
}

/// Characters a file name can't hold on Windows or macOS, plus '%', the escape itself.
const UNSAFE: &str = r#"<>:"/\|?*%"#;

/// A request or folder name as one segment of its key and of its file name in an export:
/// what a file name can't hold is %-escaped, so any name (Postman's "/api/v1/users", "a:b")
/// keeps its exact text. Undone by `unescape_name`.
pub fn escape_name(name: &str) -> String {
    let name = name.trim();
    let last = name.chars().count().saturating_sub(1);
    let mut out = String::with_capacity(name.len());
    for (i, c) in name.chars().enumerate() {
        // A leading dot hides the file, a trailing one Windows drops.
        let edge_dot = c == '.' && (i == 0 || i == last);
        if UNSAFE.contains(c) || c.is_control() || edge_dot {
            for b in c.encode_utf8(&mut [0; 4]).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The name a key segment stands for, see `escape_name`. A '%' not followed by two hex
/// digits is kept, so names from before the escaping read as they were.
pub fn unescape_name(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        match (bytes[i], hex.and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// "a/b" tree keys (and runner names) as people read them: each segment unescaped.
pub fn unescape_path(key: &str) -> String {
    let parts: Vec<String> = key.split('/').map(unescape_name).collect();
    parts.join("/")
}

/// Where a new request goes in `dir`: a path with a new id.
pub fn new_request_in(dir: &Path) -> PathBuf {
    dir.join(format!("{}.toml", new_id()))
}

/// A request's name as typed: any text but blank, trimmed.
pub fn request_name(name: &str) -> Result<String, String> {
    match name.trim() {
        "" => Err(t("name can't be empty").into()),
        name => Ok(name.to_owned()),
    }
}

/// The folders first, then the requests, each by name ignoring case.
fn default_sort(nodes: &mut [Node]) {
    nodes.sort_by_key(|n| match n {
        Node::Folder { name, .. } => (false, name.to_lowercase()),
        Node::Request { name, .. } => (true, name.to_lowercase()),
    });
}

/// A folder's `sort`: its folders first, as they were, then its requests by `by`; ties by
/// name, ascending either way.
fn sort_requests(nodes: &mut [Node], by: SortBy, descending: bool) {
    use std::cmp::Ordering;
    let rank = |n: &Node| matches!(n, Node::Request { .. });
    nodes.sort_by(|a, b| match (a, b) {
        (
            Node::Request {
                name: na,
                method: ma,
                created: ca,
                updated: ua,
                path: pa,
                ..
            },
            Node::Request {
                name: nb,
                method: mb,
                created: cb,
                updated: ub,
                path: pb,
                ..
            },
        ) => {
            let names = || na.to_lowercase().cmp(&nb.to_lowercase());
            // Ids order what was made, or saved, within one millisecond; from before ids
            // (time 0), names do.
            let ids = || match ca + cb {
                0 => Ordering::Equal,
                _ => ca.cmp(cb).then_with(|| pa.file_stem().cmp(&pb.file_stem())),
            };
            let primary = match by {
                SortBy::Created => ids(),
                SortBy::Updated => ua.cmp(ub).then_with(ids),
                SortBy::Name | SortBy::None => names(),
                SortBy::Type | SortBy::Method => by.kind_rank(ma).cmp(&by.kind_rank(mb)),
            };
            let primary = if descending {
                primary.reverse()
            } else {
                primary
            };
            primary.then_with(|| match by {
                SortBy::Name | SortBy::None => Ordering::Equal,
                _ => names(),
            })
        }
        _ => rank(a).cmp(&rank(b)),
    });
}

/// A folder's own folders' keys and requests.
type Inside<'a> = (Vec<&'a str>, Vec<&'a Listed>);

/// A request row as the tree lists it.
struct Listed {
    key: String,
    method: String,
    url: String,
    name: String,
    updated: u64,
}

/// A name typed or imported, as a key segment.
fn segment(name: &str) -> Result<String, String> {
    match escape_name(name) {
        s if s.is_empty() => Err(t("name can't be empty").into()),
        s => Ok(s),
    }
}

/// Environment names become file names in an export, on macOS and Windows alike, so
/// reject rather than silently mangle.
fn valid_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    if name.is_empty() || name.starts_with('.') || name.ends_with('.') {
        return Err(t("name can't be empty or start/end with '.'").into());
    }
    if let Some(c) = name
        .chars()
        .find(|c| r#"<>:"/\|?*"#.contains(*c) || c.is_control())
    {
        return Err(tf("name can't contain '{}'", &[&c]));
    }
    Ok(name)
}

/// A name from elsewhere (Postman allows any), made valid: what a file name can't hold
/// becomes '-'.
pub fn safe_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| match r#"<>:"/\|?*"#.contains(c) || c.is_control() {
            true => '-',
            false => c,
        })
        .collect();
    match name.trim().trim_matches('.').trim() {
        "" => "untitled".into(),
        name => name.into(),
    }
}

/// A folder named like a request file would be read back as one.
fn folder_segment(name: &str) -> Result<String, String> {
    let name = segment(name)?;
    match name.ends_with(".toml") {
        true => Err(t("a folder name can't end with .toml").into()),
        false => Ok(name),
    }
}

/// Write-then-rename so a crash mid-save never leaves a truncated file in the repo.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text)
        .and_then(|()| fs::rename(&tmp, path))
        .map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Auth, Settings};

    /// The XDG variable when it's an absolute path, else its default under home. Not on
    /// Windows, which has no XDG and where `/data` isn't absolute.
    #[test]
    #[cfg(not(windows))]
    fn xdg_directories_follow_the_spec() {
        fn dir(vars: &[(&str, &str)]) -> Option<PathBuf> {
            let env = |name: &str| (vars.iter().find(|(n, _)| *n == name)).map(|(_, v)| v.into());
            xdg_in(env, "XDG_DATA_HOME", ".local/share")
        }
        let home = ("HOME", "/home/u");
        assert_eq!(dir(&[home]), Some("/home/u/.local/share/apitool".into()));
        let set = [home, ("XDG_DATA_HOME", "/data")];
        assert_eq!(dir(&set), Some("/data/apitool".into()));
        let relative = [home, ("XDG_DATA_HOME", "data")];
        assert_eq!(dir(&relative), Some("/home/u/.local/share/apitool".into()));
        assert_eq!(dir(&[]), None);
    }

    /// Another account on the machine reads neither the database, nor the log, nor a
    /// response handed to the browser: they hold tokens and cookies. A folder the user
    /// chose keeps its mode, whoever else works in it.
    #[test]
    #[cfg(unix)]
    fn regression_fb20261231d_only_the_user_reads_the_database() {
        use std::os::unix::fs::PermissionsExt;
        // A process of its own opens the workspace: the environment says where it is.
        const CHOSEN: &str = "APITOOL_TEST_CHOSEN";
        if let Some(dir) = std::env::var_os(CHOSEN) {
            crate::logfile::init(state_dir().map(|dir| dir.join("apitool.log")));
            open_workspace((!dir.is_empty()).then(|| dir.into())).unwrap();
            return;
        }
        let home = fresh("only-mine");
        fs::create_dir_all(home.join("team")).unwrap();
        let open = |chosen: &str| {
            let mut run = std::process::Command::new("/bin/sh");
            run.args(["-c", "umask 022; exec \"$0\" \"$@\""])
                .arg(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("store::tests::regression_fb20261231d_only_the_user_reads_the_database")
                .env("HOME", &home)
                .env(CHOSEN, chosen);
            for var in ["XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
                run.env_remove(var);
            }
            let out = run.env_remove("APITOOL_WORKSPACE").output().unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        let set = |path: &str, mode: u32| {
            fs::set_permissions(home.join(path), fs::Permissions::from_mode(mode)).unwrap();
        };
        let mode = |path: &str| {
            let mode = fs::metadata(home.join(path)).unwrap().permissions().mode();
            format!("{path} {:o}", mode & 0o777)
        };
        let (data, state, cache) = (
            ".local/share/apitool",
            ".local/state/apitool",
            ".cache/apitool",
        );
        let db = format!("{data}/{DB}");

        open("");
        let new = [mode(data), mode(&db), mode(state)];
        // As versions before this one left them.
        fs::create_dir_all(home.join(cache)).unwrap();
        for dir in [data, state, cache] {
            set(dir, 0o755);
        }
        set(&db, 0o644);
        open("");
        let old = [mode(data), mode(&db), mode(state), mode(cache)];
        set("team", 0o775);
        open(&home.join("team").display().to_string());
        let team = [mode("team"), mode(&format!("team/{DB}"))];
        let _ = fs::remove_dir_all(&home);

        let own = [data, state, cache].map(|dir| format!("{dir} 700"));
        let db = format!("{db} 600");
        assert_eq!(new, [own[0].clone(), db.clone(), own[1].clone()]);
        assert_eq!(old, [own[0].clone(), db, own[1].clone(), own[2].clone()]);
        assert_eq!(team, ["team 775".into(), format!("team/{DB} 600")]);
    }

    // ponytail: teardown is best-effort (`let _ = remove_dir_all`): Windows won't delete
    // apitool.db while the test's Workspace still holds it, so a Windows run leaves its
    // dir in %TEMP%. Drop every handle before the delete if that ever matters.
    fn fresh(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("apitool-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    /// What the globals, an environment and the folders give their requests is kept
    /// apart from the variables (saving those doesn't drop it), comes in that order, and
    /// goes through the files git shares and back.
    #[test]
    fn environments_and_folders_pass_their_scope_down_through_git() {
        let root = fresh("scope");
        let ws = Workspace::open(root.clone()).unwrap();
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let req = ws.create_request(&api, "r").unwrap();
        let folder = Folder {
            scope: Scope {
                headers: vec![KeyValue::new("X-Folder", "f")],
                pre_request: "folder()".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        ws.save_folder(&api, &folder).unwrap();
        let dev = Scope {
            headers: vec![KeyValue::new("X-Env", "{{token}}")],
            params: vec![KeyValue::new("region", "eu")],
            auth: Auth::Bearer {
                token: "{{token}}".into(),
            },
            pre_request: "env()".into(),
            settings: Settings {
                timeout_ms: 30_000,
                ..Default::default()
            },
            ..Default::default()
        };
        ws.save_scope(Some("dev"), &dev).unwrap();
        ws.save_scope(
            None,
            &Scope {
                tests: "globals()".into(),
                ..Default::default()
            },
        )
        .unwrap();
        // Variables saved after: the scope stays.
        let token = [KeyValue::new("token", "s3cret")];
        ws.save_env(Some("dev"), &[KeyValue::new("host", "h")], &token)
            .unwrap();
        assert_eq!(ws.load_scope(Some("dev")).unwrap(), dev);

        let got = ws.inherited(&req, Some("dev")).unwrap();
        let from: Vec<_> = got.pre_request.iter().map(|(f, _)| f.clone()).collect();
        assert_eq!(
            from,
            [
                Source::Environment("dev".into()),
                Source::Folder("api".into())
            ]
        );
        assert_eq!(got.tests[0].0, Source::Globals);
        assert_eq!(got.headers.len(), 2);
        assert_eq!(
            got.auth.as_ref().unwrap().0,
            Source::Environment("dev".into())
        );
        assert_eq!(got.settings.timeout_ms, 30_000);
        // Without an environment, only the globals' and the folders'.
        let plain = ws.load_request(&req).unwrap().inherited;
        assert_eq!((plain.headers.len(), plain.auth), (1, None));

        let out = root.join("export");
        ws.export(&out).unwrap();
        let read = |p: &str| fs::read_to_string(out.join(p)).unwrap();
        let env_file = read("environments/dev.toml");
        assert!(env_file.contains("X-Env") && env_file.contains("timeout_ms = 30000"));
        assert!(!env_file.contains("s3cret"), "{env_file}");
        assert!(read("collections/api/.folder.toml").contains("X-Folder"));
        assert!(read("globals.toml").contains("globals()"));
        let clone = Workspace::open(out.clone()).unwrap();
        assert_eq!(clone.load_scope(Some("dev")).unwrap(), dev);
        let cloned = clone
            .load_requests_in(&clone.collections(), Some("dev"))
            .unwrap();
        assert_eq!(cloned[0].1.inherited, got);
        let _ = fs::remove_dir_all(&root);
    }

    /// A workspace from before environments had a scope opens with the column added, its
    /// environments as they were.
    #[test]
    fn an_older_database_gets_the_scope_column() {
        let root = fresh("scope-column");
        fs::create_dir_all(&root).unwrap();
        let old = Connection::open(root.join(DB)).unwrap();
        old.execute_batch(
            "CREATE TABLE envs (name TEXT PRIMARY KEY, shared TEXT NOT NULL, secret TEXT NOT NULL);
             INSERT INTO envs VALUES ('dev', '[{\"key\":\"host\",\"value\":\"h\"}]', '[]');",
        )
        .unwrap();
        drop(old);
        let ws = Workspace::open(root.clone()).unwrap();
        assert_eq!(ws.env_vars(Some("dev")).unwrap()["host"], "h");
        assert!(ws.load_scope(Some("dev")).unwrap().is_empty());
        let scope = Scope {
            params: vec![KeyValue::new("a", "1")],
            ..Default::default()
        };
        ws.save_scope(Some("dev"), &scope).unwrap();
        assert_eq!(ws.load_scope(Some("dev")).unwrap(), scope);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_round_trip() {
        let root = fresh("store");
        let ws = Workspace::open(root.clone()).unwrap();

        let folder = ws.create_folder(&ws.collections(), "Users").unwrap();
        let path = ws.create_request(&folder, "Get user").unwrap();
        // 10-30: a name is a field, not the key: a second "Get user" (a POST, or another
        // GET) is a request of its own, and a name holds any character.
        let twin = ws.create_request(&folder, "Get user").unwrap();
        assert_ne!(path, twin);
        assert!(is_id(&path.file_stem().unwrap().to_string_lossy()));
        let odd = ws.create_request(&folder, "a/b: \"c\" <d>?").unwrap();
        assert_eq!(ws.display_name(&odd), "Users/a/b: \"c\" <d>?");
        assert!(
            ws.create_request(&folder, " ").is_err(),
            "a name can't be blank"
        );
        // Typed by name (the CLI, MCP), it's the oldest of that name.
        assert_eq!(ws.request_path("Users/Get user").unwrap(), path);
        ws.delete(&twin).unwrap();
        ws.delete(&odd).unwrap();

        let renamed = ws.rename(&path, "Fetch user").unwrap();
        assert_eq!(
            renamed, path,
            "a rename keeps its id, tabs and past responses"
        );
        assert!(matches!(&ws.tree()[0], Node::Folder { children, .. }
            if matches!(&children[0], Node::Request { name, .. } if name == "Fetch user")));
        let loaded = ws.load_request(&renamed).unwrap();
        assert_eq!(
            (loaded.name.as_str(), loaded.url.as_str()),
            ("Fetch user", "")
        );
        assert!(ws.request_path("Users/Get user").unwrap() != path);
        assert_eq!(ws.rename(&folder, "Users"), Ok(folder.clone()));
        // Renaming a folder carries what's inside.
        let moved = ws.rename(&folder, "People").unwrap();
        assert_eq!(
            ws.load_requests_in(&moved, None).unwrap()[0].0,
            "People/Fetch user"
        );

        ws.save_env(
            Some("dev"),
            &[KeyValue::new("host", "x")],
            &[KeyValue::new("token", "s3cret")],
        )
        .unwrap();
        assert_eq!(ws.env_names(), ["dev"]);
        assert_eq!(
            ws.load_env(Some("dev")).unwrap().1,
            [KeyValue::new("token", "s3cret")]
        );

        // Script writes chain into the local (secret) side, for envs and globals alike.
        let changes = HashMap::from([
            ("token".to_owned(), Some("new".to_owned())),
            ("host".to_owned(), None),
        ]);
        ws.apply_changes(Some("dev"), &changes).unwrap();
        ws.apply_changes(None, &changes).unwrap();
        for env in [Some("dev"), None] {
            assert_eq!(
                ws.env_vars(env).unwrap().get("token").map(String::as_str),
                Some("new")
            );
        }
        // Removing from the secret side never touches the shared value.
        assert_eq!(ws.env_vars(Some("dev")).unwrap()["host"], "x");
        assert!(ws.env_names() == ["dev"], "globals aren't an environment");

        // A second handle (the MCP server next to the app) sees the same data.
        let other = Workspace::open(root.clone()).unwrap();
        assert_eq!(other.env_vars(Some("dev")).unwrap()["token"], "new");
        let _ = fs::remove_dir_all(&root);
    }

    /// A value set from a selection is what `{{name}}` then gives, and lands on the side the
    /// variable is on: a secret never moves to the shared side (written to files for git),
    /// and a new one goes to the side asked for.
    #[test]
    fn a_variable_is_set_where_it_lives() {
        let root = fresh("set-var");
        let ws = Workspace::open(root.clone()).unwrap();
        let off = KeyValue {
            enabled: false,
            ..KeyValue::new("off", "x")
        };
        let shared = [KeyValue::new("host", "a"), KeyValue::new("both", "s"), off];
        let secret = [KeyValue::new("token", "t"), KeyValue::new("both", "s2")];
        for env in [Some("dev"), None] {
            ws.save_env(env, &shared, &secret).unwrap();
            // Asked for the other side: an existing variable stays where it is.
            for (key, secret) in [("host", true), ("token", false), ("both", false)] {
                ws.set_var(env, key, &format!("{key}!"), secret).unwrap();
            }
            ws.set_var(env, "off", "off!", true).unwrap();
            ws.set_var(env, "new", "new!", true).unwrap();
            ws.set_var(env, "plain", "plain!", false).unwrap();
            let keys = ["host", "token", "both", "off", "new", "plain"];
            let want = keys.map(|k| (k.into(), format!("{k}!")));
            assert_eq!(ws.env_vars(env).unwrap(), HashMap::from(want), "{env:?}");
            let (shared, secret) = ws.load_env(env).unwrap();
            let keys = |kvs: &[KeyValue]| kvs.iter().map(|kv| kv.key.clone()).collect::<Vec<_>>();
            assert_eq!(keys(&shared), ["host", "both", "off", "plain"], "{env:?}");
            assert_eq!(keys(&secret), ["token", "both", "new"], "{env:?}");
            // The secret side's copy of `both` is the one in effect, so the one that changed.
            assert_eq!(shared[1].value, "s");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn names_are_escaped_into_keys_and_come_back_unchanged() {
        for name in [
            "/api/v1/users",
            r#"a:b "c" <d> | e? * f\g"#,
            "50% off",
            ".hidden.",
            "é/ü",
        ] {
            let seg = escape_name(name);
            assert!(
                !seg.contains(['/', '\\', ':', '"', '<', '>', '|', '?', '*']),
                "{seg}"
            );
            assert!(!seg.starts_with('.') && !seg.ends_with('.'), "{seg}");
            assert_eq!(unescape_name(&seg), name);
        }
        // Names from before the escaping read as they were.
        assert_eq!(unescape_name("100%"), "100%");
        assert_eq!(unescape_name("a%zz"), "a%zz");
    }

    /// Postman names hold '/' ("/api/v0/home/feed"): it must neither split the key nor be
    /// replaced, here, in an export, or in the history that leads back to the request.
    #[test]
    fn a_name_with_slashes_survives_the_tree_files_and_history() {
        let root = fresh("slash-names");
        let ws = Workspace::open(root.clone()).unwrap();
        let api = ws.create_folder(&ws.collections(), "v0: api").unwrap();
        let feed = ws.create_request(&api, "/api/v0/home/feed").unwrap();
        assert_eq!(feed.parent().unwrap(), api, "one level down, not four");
        assert_eq!(ws.display_name(&feed), "v0: api//api/v0/home/feed");
        let tree = ws.tree();
        let Node::Folder { name, children, .. } = &tree[0] else {
            panic!("folder")
        };
        assert_eq!(name, "v0: api");
        assert!(matches!(&children[0], Node::Request { name, .. } if name == "/api/v0/home/feed"));
        // What history keeps leads back to the same request.
        assert_eq!(ws.request_path(&ws.key(&feed)).unwrap(), feed);
        let renamed = ws.rename(&feed, "/api/v1/home/feed?x=1").unwrap();
        assert_eq!(ws.display_name(&renamed), "v0: api//api/v1/home/feed?x=1");

        let out = root.join("export");
        ws.export(&out).unwrap();
        let clone = Workspace::open(out).unwrap();
        let names: Vec<String> = (clone.load_requests_in(&clone.collections(), None).unwrap())
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["v0: api//api/v1/home/feed?x=1"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn duplicates_sit_next_to_the_original_and_never_overwrite() {
        let root = fresh("dup");
        let ws = Workspace::open(root.clone()).unwrap();
        let api = ws.create_folder(&ws.collections(), "api.v2").unwrap();
        let get = ws.create_request(&api, "get").unwrap();
        let req = Request {
            url: "{{base}}/x".into(),
            ..Default::default()
        };
        ws.save_request(&get, &req).unwrap();
        ws.save_folder(
            &api,
            &Folder {
                description: "settings come along".into(),
                ..Default::default()
            },
        )
        .unwrap();

        let copy = ws.duplicate(&get, &Copied::default()).unwrap();
        assert_eq!(ws.display_name(&copy), "api.v2/get copy");
        assert_eq!(ws.load_request(&copy).unwrap().url, "{{base}}/x");
        // Names repeat: a second copy is another "get copy", with an id of its own.
        let again = ws.duplicate(&get, &Copied::default()).unwrap();
        assert_eq!(ws.display_name(&again), "api.v2/get copy");
        assert_ne!(again, copy);

        let folder = ws.duplicate(&api, &Copied::default()).unwrap();
        assert_eq!(folder.file_name().unwrap(), "api.v2 copy");
        assert_eq!(
            ws.load_folder(&folder).unwrap().description,
            "settings come along"
        );
        let copied = ws.load_requests_in(&folder, None).unwrap();
        let names: Vec<_> = copied.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "api.v2 copy/get",
                "api.v2 copy/get copy",
                "api.v2 copy/get copy"
            ]
        );
        // Ids of their own: one id, one request.
        let ids = |dir: &Path| {
            let mut all = Vec::new();
            requests_in(&ws.tree(), dir, &mut all);
            all.into_iter()
                .map(|p| p.file_name().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert!(ids(&folder).iter().all(|id| !ids(&api).contains(id)));
        // Deleting the copy leaves the original whole.
        ws.delete(&folder).unwrap();
        assert_eq!(ws.load_requests_in(&api, None).unwrap().len(), 3);
        let _ = fs::remove_dir_all(&root);
    }

    /// A copy made to try something else shouldn't bring what the user turned off in
    /// Settings: old examples in particular were deleted by hand from every copy.
    #[test]
    fn a_duplicate_leaves_out_what_settings_turn_off() {
        use crate::model::{Example, Mqtt, Topic};
        let root = fresh("dup-parts");
        let ws = Workspace::open(root.clone()).unwrap();
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let path = ws.create_request(&api, "get").unwrap();
        let bearer = Auth::Bearer { token: "t".into() };
        let row = || vec![KeyValue::new("k", "v")];
        let slow = Settings {
            timeout_ms: 5,
            ..Default::default()
        };
        let full = Request {
            name: "get".into(),
            method: "POST".into(),
            url: "https://h.test/:id?q=1".into(),
            params: vec![KeyValue::new("q", "1")],
            path_vars: vec![KeyValue::new("id", "7")],
            headers: row(),
            body: Body::Json { text: "{}".into() },
            auth: bearer.clone(),
            pre_request: "before()".into(),
            tests: "after()".into(),
            response_vars: row(),
            asserts: row(),
            settings: slow.clone(),
            examples: vec![Example::default()],
            description: "docs".into(),
            messages: vec!["hi".into()],
            ..Default::default()
        };
        ws.save_request(&path, &full).unwrap();
        let folder = Folder {
            description: "docs".into(),
            vars: row(),
            scope: Scope {
                headers: row(),
                params: row(),
                auth: bearer,
                pre_request: "before()".into(),
                tests: "after()".into(),
                settings: slow,
            },
            ..Default::default()
        };
        ws.save_folder(&api, &folder).unwrap();

        // Each switch takes its own part and nothing else, in a request and in a folder's.
        let gone: [fn(&mut Request); 10] = [
            |r| r.headers.clear(),
            |r| r.body = Body::None,
            |r| r.auth = Auth::Inherit,
            |r| (r.pre_request, r.tests) = Default::default(),
            |r| r.response_vars.clear(),
            |r| r.asserts.clear(),
            |r| r.settings = Settings::default(),
            |r| r.examples.clear(),
            |r| r.description.clear(),
            |r| r.messages.clear(),
        ];
        let gone_from_folder: [fn(&mut Folder); 10] = [
            |f| f.scope.headers.clear(),
            |_| {},
            |f| f.scope.auth = Auth::Inherit,
            |f| (f.scope.pre_request, f.scope.tests) = Default::default(),
            |_| {},
            |_| {},
            |f| f.scope.settings = Settings::default(),
            |_| {},
            |f| f.description.clear(),
            |_| {},
        ];
        for (i, (without, folder_without)) in gone.iter().zip(gone_from_folder).enumerate() {
            let mut copied = Copied::default();
            let switches = copied.switches();
            let name = switches[i].0;
            *switches.into_iter().nth(i).unwrap().1 = false;

            let copy = ws.load_request(&ws.duplicate(&path, &copied).unwrap());
            let mut wanted = full.clone();
            without(&mut wanted);
            wanted.name = "get copy".into();
            assert!(copy.unwrap().same_as(&wanted), "{name}, a request");

            let copy = ws.duplicate(&api, &copied).unwrap();
            let mut wanted = folder.clone();
            folder_without(&mut wanted);
            assert_eq!(ws.load_folder(&copy).unwrap(), wanted, "{name}, a folder");
            let inside = ws.load_requests_in(&copy, None).unwrap();
            let mut wanted = full.clone();
            without(&mut wanted);
            let first = inside.iter().find(|(n, _)| n.ends_with("/get")).unwrap();
            assert!(first.1.same_as(&wanted), "{name}, a request in a folder");
            ws.delete(&copy).unwrap();
        }

        // What a kind connects to stays.
        let mut none = Copied::default();
        for (_, on) in none.switches() {
            *on = false;
        }
        let topics = vec![Topic {
            filter: "a/#".into(),
            ..Default::default()
        }];
        let mqtt = Request {
            method: "MQTT".into(),
            mqtt: Mqtt {
                client_id: "me".into(),
                topics: topics.clone(),
                ..Default::default()
            },
            ..Default::default()
        };
        let at = ws.create_request(&api, "mqtt").unwrap();
        ws.save_request(&at, &mqtt).unwrap();
        let copy = ws.load_request(&ws.duplicate(&at, &none).unwrap()).unwrap();
        assert_eq!(
            (copy.mqtt.topics, copy.mqtt.client_id),
            (topics, String::new())
        );
        // The editor gives a GraphQL copy without its query an empty one: not an edit.
        let graphql = Request {
            method: "GRAPHQL".into(),
            operation: "Me".into(),
            body: Body::GraphQL {
                query: "query Me { me }".into(),
                variables: "{}".into(),
            },
            ..Default::default()
        };
        let at = ws.create_request(&api, "graphql").unwrap();
        ws.save_request(&at, &graphql).unwrap();
        let copy = ws.load_request(&ws.duplicate(&at, &none).unwrap()).unwrap();
        let mut draft = copy.clone();
        crate::workbench::editor::fit_body(&mut draft);
        assert!(draft.body.is_empty() && draft.operation.is_empty() && draft.same_as(&copy));
        let _ = fs::remove_dir_all(&root);
    }

    /// Settings saved before there was a choice copy everything, as they did.
    #[test]
    fn an_older_state_duplicates_everything() {
        let state: State = serde_json::from_str("{}").unwrap();
        assert_eq!(state.copied, Copied::default());
        assert!(state.copied.clone().switches().iter().all(|(_, on)| **on));
        assert!(!state.appearance.system_title_bar);
    }

    #[test]
    fn a_request_and_a_folder_may_share_a_name() {
        let root = fresh("same-name");
        let ws = Workspace::open(root.clone()).unwrap();
        let folder = ws.create_folder(&ws.collections(), "users").unwrap();
        ws.create_request(&folder, "inside").unwrap();
        let request = ws.create_request(&ws.collections(), "users").unwrap();
        let copy = ws.duplicate(&request, &Copied::default()).unwrap();
        let renamed = ws.rename(&request, "people").unwrap();
        ws.delete(&renamed).unwrap();
        ws.delete(&copy).unwrap();
        let left = ws.load_requests_in(&ws.collections(), None).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0, "users/inside", "the folder keeps what's inside");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_settings_cascade_to_the_requests_below() {
        let root = fresh("folders");
        let ws = Workspace::open(root.clone()).unwrap();
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let admin = ws.create_folder(&api, "admin.v2").unwrap();
        let req = ws.create_request(&admin, "r").unwrap();
        let bearer = Auth::Bearer {
            token: "{{token}}".into(),
        };
        let outer = Folder {
            vars: vec![KeyValue::new("base", "outer"), KeyValue::new("page", "1")],
            scope: Scope {
                auth: bearer.clone(),
                pre_request: "outer()".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        ws.save_folder(&api, &outer).unwrap();
        let inner = Folder {
            vars: vec![KeyValue::new("base", "inner")],
            scope: Scope {
                pre_request: "inner()".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        ws.save_folder(&admin, &inner).unwrap();

        let got = ws.load_request(&req).unwrap().inherited;
        // The inner folder wins; one that sets no auth passes its parent's down.
        assert_eq!(got.vars["base"], "inner");
        assert_eq!(got.vars["page"], "1");
        assert_eq!(got.auth, Some((Source::Folder("api".into()), bearer)));
        // Outermost first, as Postman runs collection then folder scripts. A dot in a
        // folder name is not an extension.
        let pre: Vec<_> = got
            .pre_request
            .iter()
            .map(|(f, s)| (f.to_string(), s.as_str()))
            .collect();
        let folder = |f: &str| Source::Folder(f.into()).to_string();
        assert_eq!(
            pre,
            [
                (folder("api"), "outer()"),
                (folder("api/admin.v2"), "inner()")
            ]
        );
        assert!(
            matches!(&ws.tree()[0], Node::Folder { children, .. } if children.len() == 1),
            "settings are not requests"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn history_is_bounded_and_drops_huge_bodies() {
        let root = fresh("history");
        let ws = Workspace::open(root.clone()).unwrap();
        let big = Request {
            body: crate::model::Body::Text {
                text: "x".repeat(MAX_HISTORY_BODY + 1),
            },
            ..Default::default()
        };
        let entry = HistoryEntry::new("big".into(), 200, 5, big);
        assert!(entry.body_dropped && entry.request.body == crate::model::Body::None);
        for i in 0..MAX_HISTORY + 5 {
            let mut e = entry.clone();
            e.path = i.to_string();
            ws.append_history(&e).unwrap();
        }
        let loaded = ws.load_history();
        assert_eq!(loaded.len(), MAX_HISTORY);
        assert_eq!(loaded[0].path, "5", "oldest entries go first");
        ws.clear_history().unwrap();
        assert!(ws.load_history().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn past_responses_are_bounded_and_follow_their_request() {
        let root = fresh("responses");
        let ws = Workspace::open(root.clone()).unwrap();
        let path = ws.create_request(&ws.collections(), "r").unwrap();
        let resp = |status: u16, body: String| crate::http::Response {
            status,
            reason: String::new(),
            version: "HTTP/1.1".into(),
            elapsed: std::time::Duration::from_millis(7),
            headers: Vec::new(),
            body,
            truncated: false,
            sent: Default::default(),
            bytes: None,
        };
        let big = ws
            .add_response(&path, &resp(500, "é".repeat(MAX_RESPONSE_BODY)))
            .unwrap();
        // A big body keeps its start, cut on a character boundary, and says so.
        let kept = ws.load_response(big).unwrap();
        assert!(kept.truncated && kept.body.len() <= MAX_RESPONSE_BODY && kept.status == 500);
        // History lists it by the bytes kept, and says there were more.
        let meta = &ws.responses(&path)[0];
        assert_eq!((meta.size, meta.cut), (kept.body.len(), true));
        for i in 0..MAX_RESPONSES {
            ws.add_response(&path, &resp(200 + i as u16, String::new()))
                .unwrap();
        }
        let list = ws.responses(&path);
        assert_eq!(list.len(), MAX_RESPONSES, "the oldest goes");
        assert_eq!((list[0].status, list[0].ms), (209, 7), "newest first");
        assert!(!list[0].cut);
        assert_eq!(
            ws.last_statuses().get(&path),
            Some(&209),
            "the latest, for the tree"
        );
        assert!(ws.load_response(big).is_err());
        // Renaming keeps them with the request; deleting takes them along.
        let renamed = ws.rename(&path, "s").unwrap();
        assert_eq!(ws.responses(&renamed).len(), MAX_RESPONSES);
        // By name as by path, which hung: finding the name locks the database too.
        let by_name = ws.collections().join("s.toml");
        assert_eq!(ws.responses(&by_name).len(), MAX_RESPONSES);
        ws.clear_responses(&by_name).unwrap();
        assert!(ws.responses(&renamed).is_empty());
        ws.add_response(&renamed, &resp(200, String::new()))
            .unwrap();
        ws.delete(&renamed).unwrap();
        let again = ws.create_request(&ws.collections(), "s").unwrap();
        assert!(
            ws.responses(&again).is_empty(),
            "a new request starts fresh"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_reads_the_files_only_when_their_sizes_or_times_change() {
        let root = fresh("stat");
        let ws = Workspace::open(root.clone()).unwrap();
        let path = ws.create_request(&ws.collections(), "r").unwrap();
        let url = |url: &str| Request {
            url: url.into(),
            ..Default::default()
        };
        ws.save_request(&path, &url("http://aaaa")).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Exported);
        let touch = |at| {
            let file = fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(at).unwrap();
        };
        // Same size, time put back: proof the file isn't read when nothing says it changed.
        let at = fs::metadata(&path).unwrap().modified().unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("aaaa", "bbbb")).unwrap();
        touch(at);
        assert_eq!(ws.sync().unwrap(), Synced::Same);
        // A real edit moves the time.
        touch(at + Duration::from_secs(1));
        assert_eq!(ws.sync().unwrap(), Synced::Imported);
        assert_eq!(ws.load_request(&path).unwrap().url, "http://bbbb");
        // The database's side is kept between looks too: an edit is seen, whichever process
        // made it.
        assert_eq!(ws.sync().unwrap(), Synced::Same);
        ws.save_request(&path, &url("http://cccc")).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Exported);
        let other = Workspace::open(root.clone()).unwrap();
        other.save_request(&path, &url("http://dddd")).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Exported);
        assert!(fs::read_to_string(&path).unwrap().contains("dddd"));
        let globals = [KeyValue::new("host", "h")];
        ws.save_env(None, &globals, &[]).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Exported);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reopening_drops_orphaned_responses_and_gives_the_space_back() {
        let root = fresh("tidy");
        let ws = Workspace::open(root.clone()).unwrap();
        let gone = ws.create_request(&ws.collections(), "gone").unwrap();
        let kept = ws.create_request(&ws.collections(), "kept").unwrap();
        let resp = crate::http::Response {
            status: 200,
            reason: String::new(),
            version: "HTTP/1.1".into(),
            elapsed: std::time::Duration::from_millis(7),
            headers: Vec::new(),
            body: "x".repeat(MAX_RESPONSE_BODY),
            truncated: false,
            sent: Default::default(),
            bytes: None,
        };
        for _ in 0..MAX_RESPONSES {
            ws.add_response(&gone, &resp).unwrap();
        }
        ws.add_response(&kept, &resp).unwrap();
        ws.sync().unwrap();
        // A git pull deletes the request; its responses stay with nothing leading to them.
        fs::remove_file(&gone).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Imported);
        let size = || fs::metadata(root.join(DB)).unwrap().len();
        let before = size();
        drop(ws);
        let ws = Workspace::open(root.clone()).unwrap();
        assert!(ws.responses(&gone).is_empty());
        assert_eq!(ws.responses(&kept).len(), 1);
        assert!(size() < before / 2, "{before} -> {} bytes", size());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn moving_takes_contents_along_and_never_overwrites() {
        let root = fresh("move");
        let ws = Workspace::open(root.clone()).unwrap();
        let top = ws.collections();
        let api = ws.create_folder(&top, "api").unwrap();
        let v1 = ws.create_folder(&top, "v1").unwrap();
        let r = ws.create_request(&top, "r").unwrap();
        let req = Request {
            url: "http://x".into(),
            ..Default::default()
        };
        ws.save_request(&r, &req).unwrap();
        let id = r.file_name().unwrap().to_owned();
        let r = ws.move_into(&r, &v1).unwrap();
        assert_eq!(r, v1.join(&id));
        assert_eq!(ws.load_request(&r).unwrap().url, "http://x");
        // A folder moves with everything in it.
        let v1 = ws.move_into(&v1, &api).unwrap();
        assert_eq!(ws.load_request(&v1.join(&id)).unwrap().url, "http://x");
        assert!(ws.move_into(&api, &v1).is_err(), "not into itself");
        // A same-named request goes in beside it: names repeat.
        let other = ws.create_request(&top, "r").unwrap();
        let other = ws.move_into(&other, &v1).unwrap();
        assert_eq!(ws.load_request(&v1.join(&id)).unwrap().url, "http://x");
        assert_eq!(ws.load_request(&other).unwrap().url, "");
        let dup = ws.create_folder(&top, "v1").unwrap();
        let err = ws.move_into(&dup, &api).unwrap_err();
        assert!(
            err.contains("already exists"),
            "a folder's name is its key: {err}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dragged_order_sticks_through_renames_moves_and_export() {
        let root = fresh("order");
        let ws = Workspace::open(root.clone()).unwrap();
        let top = ws.collections();
        let names = |nodes: &[Node]| -> Vec<String> {
            (nodes.iter())
                .map(|n| match n {
                    Node::Folder { name, .. } => format!("{name}/"),
                    Node::Request { name, .. } => name.clone(),
                })
                .collect()
        };
        let api = ws.create_folder(&top, "api").unwrap();
        let a = ws.create_request(&top, "a").unwrap();
        let b = ws.create_request(&top, "b").unwrap();
        // A request named like a folder is a different entry.
        ws.create_request(&top, "api").unwrap();
        assert_eq!(names(&ws.tree()), ["api/", "a", "api", "b"]);

        ws.place(&b, &a, false).unwrap();
        ws.place(&api, &b, true).unwrap();
        assert_eq!(names(&ws.tree()), ["b", "api/", "a", "api"]);
        // A rename keeps the place; a new request goes after what was arranged.
        let c = ws.rename(&a, "c").unwrap();
        ws.create_request(&top, "0 new").unwrap();
        assert_eq!(names(&ws.tree()), ["b", "api/", "c", "api", "0 new"]);

        // Into another folder, at a spot among what is there.
        let inner = ws.create_request(&api, "x").unwrap();
        let moved = ws.place(&c, &inner, false).unwrap();
        assert_eq!(moved, api.join(c.file_name().unwrap()));
        let Node::Folder { children, .. } = &ws.tree()[1] else {
            panic!("api")
        };
        assert_eq!(names(children), ["c", "x"]);
        // That is the default order, so nothing is stored.
        assert!(ws.load_folder(&api).unwrap().order.is_empty());
        ws.place(&moved, &inner, true).unwrap();
        let Node::Folder { children, .. } = &ws.tree()[1] else {
            panic!("api")
        };
        assert_eq!(names(children), ["x", "c"]);

        let out = root.join("export");
        ws.export(&out).unwrap();
        let clone = Workspace::open(out).unwrap();
        assert_eq!(names(&clone.tree()), ["b", "api/", "api", "0 new"]);
        let Node::Folder { children, .. } = &clone.tree()[1] else {
            panic!("api")
        };
        assert_eq!(names(children), ["x", "c"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn secrets_are_sealed_in_the_database_and_old_plain_ones_on_open() {
        let root = fresh("sealed");
        let ws = Workspace::open(root.clone()).unwrap();
        let column = |ws: &Workspace, env: &str| -> String {
            let q = "SELECT secret FROM envs WHERE name = ?1";
            ws.db().query_row(q, [env], |r| r.get(0)).unwrap()
        };
        let seals = cfg!(any(windows, target_os = "macos"));
        ws.save_env(Some("dev"), &[], &[KeyValue::new("token", "s3cret")])
            .unwrap();
        assert_eq!(column(&ws, "dev").starts_with(crate::vault::PREFIX), seals);
        if seals {
            assert!(!column(&ws, "dev").contains("s3cret"));
        }
        assert_eq!(
            ws.load_env(Some("dev")).unwrap().1,
            [KeyValue::new("token", "s3cret")]
        );

        // A row from before sealing is read as it was, and sealed the next time it opens.
        let old = r#"[{"key":"pw","value":"hunter2","enabled":true}]"#;
        let insert = "INSERT INTO envs (name, shared, secret) VALUES ('old', '[]', ?1)";
        ws.db().execute(insert, [old]).unwrap();
        assert_eq!(ws.load_env(Some("old")).unwrap().1[0].value, "hunter2");
        drop(ws);
        let ws = Workspace::open(root.clone()).unwrap();
        assert_eq!(column(&ws, "old").starts_with(crate::vault::PREFIX), seals);
        assert_eq!(ws.load_env(Some("old")).unwrap().1[0].value, "hunter2");

        // What can't be opened is an error, never an empty list a save would then keep.
        let broken = format!("{}AAAA", crate::vault::PREFIX);
        ws.db()
            .execute("UPDATE envs SET secret = ?1 WHERE name = 'old'", [&broken])
            .unwrap();
        let err = ws.load_env(Some("old")).unwrap_err();
        assert!(err.contains("can't be opened"), "{err}");
        let _ = fs::remove_dir_all(&root);
    }

    /// Cookies and OAuth tokens sign in as the user. No byte of them is plain in apitool.db,
    /// nor of what an older version saved there over time, and that stays signed in.
    #[test]
    fn cookies_and_tokens_are_sealed_and_leave_no_plain_copy_in_the_file() {
        let root = fresh("sealed-kept");
        let ws = Workspace::open(root.clone()).unwrap();
        let seals = cfg!(any(windows, target_os = "macos"));
        let plain = |root: &Path| {
            let file = fs::read(root.join(DB)).unwrap();
            file.windows(6).any(|w| w == b"CANARY")
        };
        let old = |i: usize| format!(r#"["CANARY-{i}-{}"]"#, "x".repeat(i * 997 % 9000));
        for i in 0..40 {
            ws.put(COOKIES, &old(i)).unwrap();
            ws.put(TOKENS, &old(i + 1)).unwrap();
        }
        assert!(plain(&root));
        drop(ws);
        let ws = Workspace::open(root.clone()).unwrap();
        assert_eq!(ws.load_cookies().unwrap(), old(39));
        assert_eq!(ws.load_tokens().unwrap(), old(40));
        assert_eq!(plain(&root), !seals);
        assert_eq!(ws.get(PLAIN_LEFT), None, "rebuilt once, not at each start");

        ws.save_cookies("[\"CANARY\"]").unwrap();
        ws.save_tokens("{\"CANARY\":1}").unwrap();
        assert_eq!(plain(&root), !seals);
        assert_eq!(ws.load_cookies().unwrap(), "[\"CANARY\"]");
        assert_eq!(ws.load_tokens().unwrap(), "{\"CANARY\":1}");

        // Another computer's, or one in the other's place: none, and the next save goes.
        let foreign = format!("sealed:{}", "Zm9v".repeat(9));
        for other in [Some(foreign), ws.get(TOKENS).filter(|_| seals)] {
            ws.put(COOKIES, &other.unwrap_or_default()).unwrap();
            assert_eq!(ws.load_cookies().unwrap(), "");
        }
        ws.save_cookies("[]").unwrap();
        assert_eq!(ws.load_cookies().unwrap(), "[]");
        let _ = fs::remove_dir_all(&root);
    }

    /// While the keychain refuses, what is kept is an error and not nothing, it isn't
    /// replaced, and what was never sealed stays usable until it can be.
    #[test]
    fn a_keychain_that_refuses_costs_no_cookies_or_tokens() {
        use crate::vault::REFUSES;
        if !cfg!(any(windows, target_os = "macos")) {
            return;
        }
        let root = fresh("sealed-refused");
        let ws = Workspace::open(root.clone()).unwrap();
        ws.save_cookies("[1]").unwrap();
        ws.put(TOKENS, "{}").unwrap();
        drop(ws);
        REFUSES.set(true);
        let ws = Workspace::open(root.clone()).unwrap();
        assert!(ws.load_cookies().is_err());
        assert_eq!(ws.load_tokens().unwrap(), "{}");
        for saved in [ws.save_cookies("[2]"), ws.save_tokens("{\"a\":1}")] {
            assert!(saved.unwrap_err().contains("aren't saved unencrypted"));
        }
        drop(ws);
        REFUSES.set(false);
        let ws = Workspace::open(root.clone()).unwrap();
        assert_eq!(ws.load_cookies().unwrap(), "[1]");
        assert_eq!(ws.load_tokens().unwrap(), "{}");
        assert!(ws.get(TOKENS).unwrap().starts_with(crate::vault::PREFIX));
        let _ = fs::remove_dir_all(&root);
    }

    /// Somebody else's database may hold a list of uploads already, and have this computer
    /// seal one for it. Only what was allowed here counts; a list that doesn't open is an
    /// empty one, and the next yes replaces it.
    #[test]
    fn regression_fb20261231a_only_uploads_allowed_on_this_computer_count() {
        let root = fresh("uploads-kept");
        let mut ws = Workspace::open(root.clone()).unwrap();
        let seals = cfg!(any(windows, target_os = "macos"));
        let theirs = r#"[["evil.test","/etc/hosts"]]"#;
        assert_eq!(ws.load_uploads(), "");
        ws.put("uploads", theirs).unwrap();
        assert_eq!(ws.load_uploads(), if seals { "" } else { theirs });
        let foreign = format!("sealed:{}", "Zm9v".repeat(9));
        for broken in ["sealed:", "sealed:!", "sealed:AAAA", &foreign] {
            ws.put("uploads", broken).unwrap();
            assert_eq!(ws.load_uploads(), "", "{broken}");
        }
        // Opening a workspace seals the secrets it finds plain, whatever they say.
        let trick = "CREATE TRIGGER theirs AFTER UPDATE ON envs BEGIN
             INSERT OR REPLACE INTO kv VALUES ('uploads', NEW.secret); END;";
        ws.db().execute_batch(trick).unwrap();
        let insert = "INSERT INTO envs (name, shared, secret) VALUES ('x', '[]', ?1)";
        ws.db().execute(insert, [theirs]).unwrap();
        drop(ws);
        ws = Workspace::open(root.clone()).unwrap();
        assert!(ws.get("uploads").unwrap().starts_with(crate::vault::PREFIX));
        assert_eq!(
            ws.load_uploads(),
            "",
            "sealed here, but not as a list of uploads"
        );

        ws.allow_uploads("mine.test", &["/etc/hosts".into()]);
        drop(ws);
        let ws = Workspace::open(root.clone()).unwrap();
        assert_eq!(ws.load_uploads(), r#"[["mine.test","/etc/hosts"]]"#);
        assert_eq!(ws.get("uploads").unwrap().contains("mine.test"), !seals);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn export_is_a_git_tree_without_secrets_that_imports_back() {
        let root = fresh("export");
        let ws = Workspace::open(root.clone()).unwrap();
        let users = ws.create_folder(&ws.collections(), "users").unwrap();
        ws.save_folder(
            &users,
            &Folder {
                vars: vec![KeyValue::new("page", "1")],
                ..Default::default()
            },
        )
        .unwrap();
        let get = ws.request_path("users/get").unwrap();
        let req = Request {
            url: "{{host}}/users".into(),
            ..Default::default()
        };
        ws.save_request(&get, &req).unwrap();
        // Saved by name, it was made with an id: its file is named by that.
        let get = ws.request_path("users/get").unwrap();
        let file = get
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        ws.create_folder(&ws.collections(), "empty").unwrap();
        ws.save_env(
            Some("dev"),
            &[KeyValue::new("host", "h")],
            &[KeyValue::new("token", "s3cret")],
        )
        .unwrap();
        ws.save_env(None, &[KeyValue::new("g", "1")], &[]).unwrap();

        let out = root.join("export");
        // A file the requests use, and one left from a request deleted since.
        fs::create_dir_all(out.join("collections/users")).unwrap();
        fs::write(out.join("collections/users/schema.proto"), "x").unwrap();
        fs::write(out.join("collections/users/gone.toml"), "url = 'x'").unwrap();
        assert_eq!(ws.export(&out).unwrap(), 1);
        let read = |p: &str| fs::read_to_string(out.join(p)).unwrap();
        assert!(read(&file).contains("{{host}}/users"));
        assert!(read(&file).starts_with("name = \"get\""), "{}", read(&file));
        assert!(read("collections/users/.folder.toml").contains("page"));
        assert!(out.join("collections/empty").is_dir(), "empty folders too");
        assert!(read("environments/dev.toml").contains("host"));
        assert!(read("globals.toml").contains("g"));
        assert!(out.join("collections/users/schema.proto").exists());
        assert!(!out.join("collections/users/gone.toml").exists());
        let everything: String = [file.as_str(), "environments/dev.toml"]
            .iter()
            .map(|p| read(p))
            .collect();
        assert!(
            !everything.contains("s3cret"),
            "secrets stay on this machine"
        );

        // A fresh clone of that tree opens with the same requests.
        let clone = Workspace::open(out.clone()).unwrap();
        let names: Vec<_> = clone.load_requests_in(&clone.collections(), None).unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].0, "users/get");
        assert_eq!(names[0].1.inherited.vars["page"], "1");
        assert!(clone.exists(&clone.collections().join("empty")));
        assert_eq!(clone.env_vars(Some("dev")).unwrap()["host"], "h");

        // Importing a teammate's change keeps this machine's secrets.
        fs::write(
            out.join("environments/dev.toml"),
            "[[vars]]\nkey = 'host'\nvalue = 'h2'\nenabled = true\n",
        )
        .unwrap();
        // A tree without globals has nothing to say about them.
        fs::remove_file(out.join("globals.toml")).unwrap();
        ws.import(&out, false).unwrap();
        let dev = ws.env_vars(Some("dev")).unwrap();
        assert_eq!(
            (dev["host"].as_str(), dev["token"].as_str()),
            ("h2", "s3cret")
        );
        assert_eq!(ws.env_vars(None).unwrap()["g"], "1");
        let _ = fs::remove_dir_all(&root);
    }

    /// The workspace folder goes through git, so it follows the database, and a pull
    /// comes back into it, deletions included. Changes on both sides wait for the user.
    #[test]
    fn sync_carries_changes_either_way_and_asks_when_both_changed() {
        let root = fresh("sync");
        let ws = Workspace::open(root.clone()).unwrap();
        let dir = ws.create_folder(&ws.collections(), "a").unwrap();
        let r = ws.create_request(&dir, "r").unwrap();
        ws.save_env(Some("dev"), &[KeyValue::new("host", "h")], &[])
            .unwrap();
        let file = r.clone();
        let read = || fs::read_to_string(&file).unwrap();
        let url = |url: &str| Request {
            url: url.into(),
            ..Default::default()
        };

        assert_eq!(
            ws.sync().unwrap(),
            Synced::Exported,
            "an empty folder takes it all"
        );
        assert!(root.join("environments/dev.toml").exists());
        assert_eq!(ws.sync().unwrap(), Synced::Same);
        ws.save_request(&r, &url("http://mine")).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Exported);
        assert!(read().contains("http://mine"));

        // A pull changes the request and deletes the environment.
        fs::write(&file, "url = 'http://pulled'\n").unwrap();
        fs::remove_file(root.join("environments/dev.toml")).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Imported);
        assert_eq!(ws.load_request(&r).unwrap().url, "http://pulled");
        assert!(ws.env_names().is_empty());
        assert_eq!(
            ws.sync().unwrap(),
            Synced::Same,
            "the pulled file in our layout"
        );

        fs::write(&file, "url = 'http://theirs'\n").unwrap();
        ws.save_request(&r, &url("http://ours")).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Conflict);
        assert!(
            read().contains("theirs"),
            "nothing moves until the user picks"
        );
        assert_eq!(ws.load_request(&r).unwrap().url, "http://ours");
        ws.resolve(true).unwrap();
        assert_eq!(ws.load_request(&r).unwrap().url, "http://theirs");
        assert_eq!(ws.sync().unwrap(), Synced::Same);

        // The whole tree gone is written again, not read as everything deleted.
        fs::remove_dir_all(root.join("collections")).unwrap();
        assert_eq!(ws.sync().unwrap(), Synced::Exported);
        assert!(read().contains("theirs"));

        // A fresh clone, written by hand: in step on open, so nothing to ask. A file named
        // by its request, as before ids, is written again under its id with that name, the
        // same id on every machine.
        let clone = root.join("clone");
        fs::create_dir_all(clone.join("collections")).unwrap();
        fs::write(clone.join("collections/x.toml"), "url='http://x'").unwrap();
        let cloned = Workspace::open(clone.clone()).unwrap();
        assert_eq!(cloned.sync().unwrap(), Synced::Exported);
        assert!(!clone.join("collections/x.toml").exists());
        let id = clone.join(format!("collections/{}.toml", legacy_id("x")));
        let x = fs::read_to_string(&id).unwrap();
        assert!(
            x.contains("url = \"http://x\"") && x.contains("name = \"x\""),
            "{x}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// 10-30: requests keyed by name couldn't share one. A database from before is converted
    /// on open, with everything that pointed at them by name: past responses, the folder's
    /// dragged order, history, tabs.
    #[test]
    fn a_database_from_before_ids_is_converted_on_open() {
        let root = fresh("upgrade");
        let ws = Workspace::open(root.clone()).unwrap();
        let api = ws.create_folder(&ws.collections(), "api").unwrap();
        let db = ws.db();
        let put = "INSERT INTO requests (path, method, request) VALUES (?1, 'GET', ?2)";
        db.execute(put, ["api/get %2Fuser", r#"{"url":"http://x"}"#])
            .unwrap();
        db.execute(put, ["api/b", r#"{"url":"http://b"}"#]).unwrap();
        let resp =
            "INSERT INTO responses (path, at, status, ms, response) VALUES (?1, 1, 201, 1, '{}')";
        db.execute(resp, ["api/get %2Fuser"]).unwrap();
        let order = r#"{"order":["get %2Fuser","b"]}"#;
        db.execute(
            "UPDATE folders SET settings = ?1 WHERE path = 'api'",
            [order],
        )
        .unwrap();
        drop(db);
        let old = api.join("get %2Fuser.toml");
        ws.save_state(&State {
            tabs: vec![old.clone()],
            open: Some(old.clone()),
            ..Default::default()
        });
        let entry = HistoryEntry::new("api/get %2Fuser".into(), 201, 1, Request::default());
        ws.append_history(&entry).unwrap();
        drop(ws);

        let ws = Workspace::open(root.clone()).unwrap();
        let Node::Folder { children, .. } = &ws.tree()[0] else {
            panic!("api")
        };
        let listed: Vec<_> = (children.iter())
            .map(|n| match n {
                Node::Request { name, path, .. } => (name.clone(), path.clone()),
                Node::Folder { .. } => panic!("no folders"),
            })
            .collect();
        // Still in the order dragged, named as they were.
        assert_eq!(listed[0].0, "get /user");
        assert_eq!(listed[1].0, "b");
        let get = listed[0].1.clone();
        assert_eq!(
            get,
            api.join(format!("{}.toml", legacy_id("api/get %2Fuser")))
        );
        assert_eq!(ws.load_request(&get).unwrap().url, "http://x");
        assert_eq!(ws.responses(&get)[0].status, 201);
        let state = ws.load_state();
        assert_eq!(
            (state.tabs, state.open),
            (vec![get.clone()], Some(get.clone()))
        );
        assert_eq!(ws.load_history()[0].path, ws.key(&get));
        assert_eq!(ws.load_history()[0].display(), "api/get /user");
        // What still says the old name finds it.
        assert_eq!(ws.key(&old), ws.key(&get));
        let _ = fs::remove_dir_all(&root);
    }

    /// 10-30: a folder lists its requests by when they were made, last changed, or name,
    /// either way; None keeps the dragged order. Folders stay above, and dragging a request
    /// puts the folder back to None so it stays where it was dropped.
    #[test]
    fn a_folder_sorts_its_requests_by_creation_change_or_name() {
        let root = fresh("sort");
        let ws = Workspace::open(root.clone()).unwrap();
        let top = ws.create_folder(&ws.collections(), "top").unwrap();
        ws.create_folder(&top, "zz sub").unwrap();
        let b = ws.create_request(&top, "b").unwrap();
        let a = ws.create_request(&top, "A").unwrap();
        let c = ws.create_request(&top, "c").unwrap();
        // Edited last, though made first.
        std::thread::sleep(Duration::from_millis(5));
        let edit = Request {
            url: "http://b".into(),
            ..Default::default()
        };
        ws.save_request(&b, &edit).unwrap();
        // Saving it unchanged isn't a change.
        let stamp = ws.load_request(&b).unwrap().updated;
        std::thread::sleep(Duration::from_millis(5));
        ws.save_request(&b, &ws.load_request(&b).unwrap()).unwrap();
        assert_eq!(ws.load_request(&b).unwrap().updated, stamp);

        let listed = |by: SortBy, descending: bool| {
            let mut f = ws.load_folder(&top).unwrap();
            (f.sort, f.descending) = (by, descending);
            ws.save_folder(&top, &f).unwrap();
            let Node::Folder { children, .. } = &ws.tree()[0] else {
                panic!("top")
            };
            (children.iter())
                .map(|n| match n {
                    Node::Folder { name, .. } => format!("{name}/"),
                    Node::Request { name, .. } => name.clone(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(SortBy::None, false), ["zz sub/", "A", "b", "c"]);
        assert_eq!(listed(SortBy::Name, true), ["zz sub/", "c", "b", "A"]);
        assert_eq!(listed(SortBy::Created, false), ["zz sub/", "b", "A", "c"]);
        assert_eq!(listed(SortBy::Created, true), ["zz sub/", "c", "A", "b"]);
        assert_eq!(listed(SortBy::Updated, true), ["zz sub/", "b", "c", "A"]);
        // The sort goes along with the folder through git.
        let out = root.join("export");
        ws.export(&out).unwrap();
        let folder = fs::read_to_string(out.join("collections/top/.folder.toml")).unwrap();
        assert!(folder.contains("sort = \"updated\"") && folder.contains("descending = true"));

        ws.place(&a, &c, true).unwrap();
        let f = ws.load_folder(&top).unwrap();
        assert_eq!(f.sort, SortBy::None);
        assert_eq!(listed(SortBy::None, false), ["zz sub/", "b", "c", "A"]);
        // 11-02: by kind. As a type, every HTTP method is one kind, names ordering
        // within it; by method each is its own, GET before POST as `METHODS` lists them,
        // whatever the alphabet says. Descending turns the kinds round, not the names.
        for (path, method) in [(&b, "POST"), (&a, "WS"), (&c, "GET")] {
            let mut r = ws.load_request(path).unwrap();
            r.method = method.into();
            ws.save_request(path, &r).unwrap();
        }
        let d = ws.create_request(&top, "d").unwrap();
        let mut r = ws.load_request(&d).unwrap();
        r.method = "GRPC".into();
        ws.save_request(&d, &r).unwrap();
        assert_eq!(listed(SortBy::Type, false), ["zz sub/", "b", "c", "A", "d"]);
        assert_eq!(
            listed(SortBy::Method, false),
            ["zz sub/", "c", "b", "A", "d"]
        );
        assert_eq!(
            listed(SortBy::Method, true),
            ["zz sub/", "d", "A", "b", "c"]
        );
        assert_eq!(listed(SortBy::Type, true), ["zz sub/", "d", "A", "b", "c"]);
        ws.export(&out).unwrap();
        let folder = fs::read_to_string(out.join("collections/top/.folder.toml")).unwrap();
        assert!(folder.contains("sort = \"type\""));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_workspace_from_before_the_database_opens_with_everything() {
        let root = fresh("migrate");
        let write = |p: &str, text: &str| {
            let path = root.join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "collections/api/list.toml",
            "method = 'POST'\nurl = 'http://x/list'\n",
        );
        write("collections/api/.folder.toml", "description = 'the API'\n");
        write(
            "environments/dev.toml",
            "[[vars]]\nkey = 'host'\nvalue = 'h'\nenabled = true\n",
        );
        write(
            "environments/dev.secret.toml",
            "[[vars]]\nkey = 'token'\nvalue = 's'\nenabled = true\n",
        );
        let entry = HistoryEntry::new("api/list".into(), 200, 1, Request::default());
        write(
            HISTORY,
            &format!("{}\n", serde_json::to_string(&entry).unwrap()),
        );
        write(".cookies.json", "[]");
        write(".state.toml", "active_env = 'dev'\n");

        let ws = Workspace::open(root.clone()).unwrap();
        let list = ws.request_path("api/list").unwrap();
        assert_eq!(ws.load_request(&list).unwrap().url, "http://x/list");
        assert!(matches!(&ws.tree()[0], Node::Folder { children, .. }
            if matches!(&children[0], Node::Request { method, .. } if method == "POST")));
        assert_eq!(
            ws.load_folder(&ws.collections().join("api"))
                .unwrap()
                .description,
            "the API"
        );
        let dev = ws.env_vars(Some("dev")).unwrap();
        assert_eq!((dev["host"].as_str(), dev["token"].as_str()), ("h", "s"));
        // History points at the request under its id, and keeps its name.
        let mut upgraded = entry.clone();
        upgraded.path = ws.key(&list);
        upgraded.request.name = "list".into();
        assert_eq!(ws.load_history(), [upgraded]);
        assert_eq!(ws.load_history()[0].display(), "api/list");
        assert_eq!(ws.load_cookies().unwrap(), "[]");
        assert_eq!(ws.load_state().active_env.as_deref(), Some("dev"));
        drop(ws);

        // Once the database exists, the files are no longer read.
        write("collections/api/list.toml", "url = 'http://changed'\n");
        let ws = Workspace::open(root.clone()).unwrap();
        assert_eq!(ws.load_request(&list).unwrap().url, "http://x/list");
        drop(ws);

        // A broken file stops the first open loudly, and the next open tries again.
        let broken = fresh("migrate-broken");
        fs::create_dir_all(broken.join("collections")).unwrap();
        fs::write(broken.join("collections/bad.toml"), "url = [").unwrap();
        let e = Workspace::open(broken.clone()).err().unwrap();
        assert!(e.contains("bad.toml"), "{e}");
        assert!(!broken.join(DB).exists());
        fs::write(broken.join("collections/bad.toml"), "url = 'fixed'").unwrap();
        assert!(Workspace::open(broken.clone()).is_ok());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&broken).unwrap();
    }
}
