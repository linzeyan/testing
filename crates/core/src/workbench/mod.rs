//! What a window keeps while it's open, whichever toolkit draws it.

pub mod actions;
pub mod background;
pub mod dialogs;
pub mod editor;
pub mod log;
pub mod mcp;
pub mod open;
pub mod response;
pub mod runner;
pub mod switcher;
pub mod syntax;
pub mod tabs;
pub mod tasks;
pub mod text;
pub mod vars;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use crate::appearance::Appearance;
use crate::cookies::Jar;
use crate::model::Request;
use crate::net::{self, Network};
use crate::runner::RunOptions;
use crate::store::{HistoryEntry, Node, Workspace};
use dialogs::{Dialog, EnvEditor, FolderEditor};
use editor::{Compose, Explorer, Rpcs};
use open::{Open, Tab};
use response::Shown;
use runner::RunnerView;
use tabs::{Repeat, ReqTab, RespTab, ScriptTab, SettingsTab, Update};
use tasks::{CaptureView, LoadView, McpHost, MockServer, Msg, Pending, StreamSession};

/// Built lazily on first use (a PAC file may need downloading) and replaced wholesale when
/// network settings change, so in-flight requests keep the client they started with.
pub type SharedClient = Arc<tokio::sync::OnceCell<Result<net::Clients, String>>>;

/// What the window holds whichever toolkit draws it. `I` is an image handle, `U` one
/// text field's undo history, as the toolkit keeps them.
pub struct Workbench<I, U> {
    pub ws: Workspace,
    pub tree: Vec<Node>,
    /// Request names by path, from `tree` (`set_tree`): a request's path ends in its id.
    pub names: HashMap<PathBuf, String>,
    /// Each request's latest kept status, shown on its tree row.
    pub statuses: HashMap<PathBuf, u16>,
    pub envs: Vec<String>,
    /// Oldest first.
    pub history: Vec<HistoryEntry>,
    pub show_history: bool,
    /// History rows whose name or URL contains it.
    pub history_filter: String,
    /// Sidebar filter: requests whose name contains it, and the folders leading to them.
    pub tree_filter: String,
    /// Rows picked with Ctrl or Shift+click; empty while just the open request is.
    pub tree_picked: Vec<PathBuf>,
    /// Set by a drop: the folders above it open on the next frame, so it stays in sight.
    pub reveal: Option<PathBuf>,
    /// Closed tabs and where they were, newest last, for Reopen Closed Tab. This session
    /// only, like a browser's.
    pub closed: Vec<(PathBuf, usize)>,
    /// Send ⏷ "Repeat every": the open request, sent again this long after each send
    /// started, never two at once. Ends with Stop, Cancel or another tab.
    pub repeat: Option<Repeat>,
    pub repeat_secs: u64,
    /// Outlives client rebuilds; saved to the workspace after responses.
    pub cookies: Arc<Jar>,
    /// `auth::grants()` when OAuth tokens were last saved to the workspace.
    pub saved_grants: u64,
    pub cookie_manager: bool,
    /// The code snippet panel, and its language (kept in the workspace state).
    pub code: bool,
    pub code_lang: String,
    /// Settings: MCP clients may operate this window.
    pub mcp_window: bool,
    /// Settings: where it listens. Port 0: one the system picks.
    pub mcp_bind_host: String,
    pub mcp_bind_port: u16,
    /// Settings left the host or port: listen there if it changed.
    pub mcp_rebind: bool,
    /// None until it's asked for; Err says why it couldn't start.
    pub mcp: Option<Result<McpHost, String>>,
    /// Which of `MCP_CLIENTS` Settings shows the setup for.
    pub mcp_client: usize,
    /// The repository the workspace syncs with.
    pub remote: crate::sync::Remote,
    /// A token typed in Settings, sealed into the workspace when it closes or syncs.
    pub remote_token: String,
    pub remote_token_saved: bool,
    /// Likewise the passphrase for what goes along encrypted.
    pub remote_passphrase: String,
    pub remote_passphrase_saved: bool,
    pub syncing: bool,
    /// When this run last started a sync, for `remote.every`, and whether that one started
    /// by itself: then a sync that changed nothing leaves the status bar alone.
    pub synced_at: Option<Instant>,
    pub sync_auto: bool,
    /// Word wrap in the response body, kept across restarts.
    pub wrap_response: bool,
    /// The response beside the request instead of under it (Postman's two-pane view).
    pub side_by_side: bool,
    pub hide_sidebar: bool,
    pub hide_response: bool,
    pub env_colors: HashMap<String, [u8; 3]>,
    pub recent_filters: Vec<String>,
    pub raw_types: Vec<String>,
    pub appearance: Appearance,
    pub log_level: crate::logfile::Level,
    pub forget_responses: bool,
    pub settings: bool,
    /// The one Settings shows; the last one looked at, unless something opens another.
    pub settings_tab: SettingsTab,
    pub updates: crate::update::Updates,
    pub update: Update,
    /// Checks on `updates`' schedule. Only the real app does: tests mustn't reach GitHub.
    pub auto_update: bool,
    pub mock: Option<MockServer>,
    pub active_env: Option<String>,
    pub vars: HashMap<String, String>,
    /// Workspace-wide variables (globals.toml + globals.secret.toml), below any environment.
    pub globals: HashMap<String, String>,
    /// Names of the secret ones in `vars` and `globals`, masked in the Variables panel.
    pub secrets: HashSet<String>,
    pub quick_look: bool,
    pub open: Option<Open<U>>,
    /// The folder last clicked in the tree, until a request is opened: where the tree is,
    /// for New request, F2 and Delete.
    pub tree_folder: Option<PathBuf>,
    /// The last click was in the tree: Delete and F2 are for it then.
    pub tree_focus: bool,
    pub tabs: Vec<Tab<I, U>>,
    pub req_tab: ReqTab,
    pub script_tab: ScriptTab,
    pub resp_tab: RespTab,
    pub response: Option<Shown<I>>,
    /// At most one per request; tabs send independently.
    pub pending: Vec<Pending>,
    /// `{{?name}}` answers: last ones offered again, kept only while the app runs (they're
    /// often secrets). `answers` is what the next Send uses, taken by it.
    pub prompted: HashMap<String, String>,
    pub answers: Option<HashMap<String, String>>,
    pub stream: Option<StreamSession>,
    pub compose: Compose,
    /// Methods of the last `.proto` the gRPC picker looked at; recompiled only on change.
    pub grpc_methods: Rpcs,
    pub explorer: Explorer,
    pub load: Option<LoadView>,
    pub status: String,
    /// The status as last logged: the log keeps every message the status bar showed.
    pub logged_status: String,
    pub dialog: Option<Dialog>,
    pub env_editor: Option<EnvEditor>,
    /// Open folder and collection pages, in their chips' order: each its own tab, as a
    /// request is, so comparing two folders doesn't mean closing one.
    pub folders: Vec<FolderEditor>,
    /// Which of `folders` is shown while `folder_shown`, or was last.
    pub folder_at: usize,
    /// A folder page is in front, as `runner_shown`.
    pub folder_shown: bool,
    pub runner: Option<RunnerView>,
    /// `status` as it was set by `fail`: red, and kept until dismissed or replaced, while
    /// other messages fade.
    pub failed: String,
    /// The status shown and since when, for the fade.
    pub status_since: (String, Instant),
    /// The runner's chip is the active tab. Opening a request only hides it: its results,
    /// or a run still going, wait behind the chip instead of being dropped.
    pub runner_shown: bool,
    pub capture: Option<CaptureView>,
    /// The capture pane is in front, as `runner_shown`; there before a capture starts, to
    /// say what it does.
    pub capture_shown: bool,
    /// `State::run_orders`.
    pub run_orders: HashMap<String, Vec<(String, bool)>>,
    /// `State::run_options`.
    pub run_options: HashMap<String, RunOptions>,
    pub next_run_id: u64,
    pub network: Network,
    pub network_editor: Option<Network>,
    /// The unsaved edits last written for the next start (`Workspace::save_drafts`).
    pub kept_drafts: Vec<(PathBuf, Request)>,
    /// When to write them next: a while after the user did something.
    pub drafts_due: Option<Instant>,
    pub rt: tokio::runtime::Runtime,
    pub client: SharedClient,
    pub tx: mpsc::Sender<Msg>,
    pub rx: mpsc::Receiver<Msg>,
}

/// How work running in the background asks the window to draw again: now, or after a
/// while (messages batched for a busy stream).
#[derive(Clone)]
pub struct Repaint(Arc<dyn Fn(Option<std::time::Duration>) + Send + Sync>);

impl Repaint {
    pub fn new(f: impl Fn(Option<std::time::Duration>) + Send + Sync + 'static) -> Self {
        Self(Arc::new(f))
    }
    pub fn now(&self) {
        (self.0)(None)
    }
    pub fn after(&self, wait: std::time::Duration) {
        (self.0)(Some(wait))
    }
}
