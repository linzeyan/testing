//! What a window keeps while it's open, whichever toolkit draws it.

pub mod actions;
pub mod background;
pub mod body;
pub mod chrome;
pub mod codeedit;
pub mod dialogs;
pub mod editor;
pub mod envs;
pub mod forms;
pub mod log;
pub mod mcp;
pub mod open;
pub mod palette;
pub mod picture;
pub mod response;
pub mod runner;
pub mod sidebar;
pub mod switcher;
pub mod syntax;
pub mod tabs;
pub mod tasks;
pub mod text;
pub mod vars;

use std::collections::{HashMap, HashSet, VecDeque};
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
    /// Counts `set_tree` calls, so a view keeping its own copy of the tree knows to rebuild it.
    pub tree_changes: u64,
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
    /// The jar as the workspace has it. None: what it has couldn't be opened, and is taken
    /// in before anything is saved over it.
    pub saved_cookies: Option<String>,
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
    pub copied: crate::store::Copied,
    pub settings: bool,
    /// The one Settings shows; the last one looked at, unless something opens another.
    pub settings_tab: SettingsTab,
    pub updates: crate::update::Updates,
    pub update: Update,
    pub edition: crate::update::Edition,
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
    /// Sends waiting for their `Dialog::Upload`, which shows once no other dialog does.
    pub asks: VecDeque<crate::uploads::Ask>,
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

impl<I, U> Workbench<I, U> {
    pub fn new(ws: Workspace, edition: crate::update::Edition) -> Self {
        let (tx, rx) = mpsc::channel();
        let state = ws.load_state();
        crate::logfile::set_level(state.log_level);
        crate::uploads::import(&ws.load_uploads());
        let mut wb = Self {
            edition,
            tree: Vec::new(),
            names: HashMap::new(),
            statuses: ws.last_statuses(),
            envs: ws.env_names(),
            history: ws.load_history(),
            show_history: false,
            history_filter: String::new(),
            tree_filter: String::new(),
            tree_changes: 0,
            tree_picked: Vec::new(),
            reveal: None,
            closed: Vec::new(),
            repeat: None,
            repeat_secs: 5,
            cookies: Default::default(),
            saved_cookies: None,
            saved_grants: crate::auth::grants(),
            cookie_manager: false,
            code: false,
            code_lang: state.code_lang,
            mcp_window: state.mcp_window,
            mcp_bind_host: state.mcp_bind_host,
            mcp_bind_port: state.mcp_bind_port,
            mcp_rebind: false,
            mcp: None,
            mcp_client: 0,
            remote: state.remote,
            remote_token: String::new(),
            remote_token_saved: ws.has_sync_secret(crate::store::SYNC_TOKEN),
            remote_passphrase: String::new(),
            remote_passphrase_saved: ws.has_sync_secret(crate::store::SYNC_PASSPHRASE),
            syncing: false,
            synced_at: None,
            sync_auto: false,
            wrap_response: state.wrap_response,
            side_by_side: !state.stacked,
            hide_sidebar: state.hide_sidebar,
            hide_response: state.hide_response,
            env_colors: state.env_colors.clone(),
            recent_filters: state.recent_filters.clone(),
            raw_types: state.raw_types.clone(),
            appearance: state.appearance.clone(),
            log_level: state.log_level,
            forget_responses: state.forget_responses,
            copied: state.copied,
            updates: state.updates.clone(),
            update: Update::Idle,
            auto_update: false,
            settings: false,
            settings_tab: SettingsTab::General,
            mock: None,
            ws,
            active_env: None,
            vars: HashMap::new(),
            globals: HashMap::new(),
            secrets: HashSet::new(),
            quick_look: false,
            open: None,
            tree_folder: None,
            tree_focus: false,
            tabs: Vec::new(),
            req_tab: ReqTab::Params,
            script_tab: ScriptTab::Post,
            resp_tab: RespTab::Body,
            response: None,
            pending: Vec::new(),
            prompted: HashMap::new(),
            answers: None,
            asks: VecDeque::new(),
            stream: None,
            compose: Compose::default(),
            grpc_methods: None,
            explorer: Explorer {
                replace: state.gql_replace,
                blank: state.gql_blank,
                ..Default::default()
            },
            load: None,
            status: String::new(),
            logged_status: String::new(),
            dialog: None,
            env_editor: None,
            folders: Vec::new(),
            folder_at: 0,
            folder_shown: false,
            runner: None,
            failed: String::new(),
            status_since: (String::new(), Instant::now()),
            runner_shown: false,
            capture: None,
            capture_shown: false,
            run_orders: state.run_orders.clone(),
            run_options: state.run_options.clone(),
            next_run_id: 0,
            network: state.network,
            network_editor: None,
            kept_drafts: Vec::new(),
            drafts_due: None,
            // One worker is plenty for interactive use; each tokio worker costs a stack.
            rt: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .expect("tokio runtime"),
            client: crate::workbench::SharedClient::default(),
            tx,
            rx,
        };
        wb.set_tree(wb.ws.tree());
        wb.sync();
        let env = state.active_env.filter(|e| wb.envs.contains(e));
        wb.set_env(env);
        let tabs = state.tabs.into_iter().filter(|p| wb.ws.exists(p));
        wb.tabs = tabs.map(|p| Tab::new(p, false)).collect();
        wb.restore_drafts();
        if let Some(path) = state.open.filter(|p| wb.ws.exists(p)) {
            wb.activate(path, true);
        }
        // Left pointing at a capture that's gone: apitool was killed while capturing.
        wb.restore_system_proxy();
        wb.load_kept();
        wb
    }
}
