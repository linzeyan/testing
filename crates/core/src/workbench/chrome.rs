//! What the window's chrome does whichever toolkit draws it: the quick switcher's and the
//! keys' actions, History, the status bar's message, zoom and repeat.

use std::time::{Duration, Instant};

use super::Workbench;
use super::dialogs::{Dialog, NameKind};
use super::switcher::{Action, Go};
use super::tabs::{Repeat, SettingsTab, Update};
use crate::appearance::{DEFAULT_SIZE, SIZES};
use crate::i18n::{t, tf};
use crate::net::ProxyMode;

/// How long a status message stays; an error stays until dismissed or replaced.
pub const STATUS_FADE: Duration = Duration::from_secs(8);
/// How long after an edit its unsaved draft is written for the next start.
pub const KEEP_DRAFTS: Duration = Duration::from_secs(2);
/// Nearly due is due: a repaint asked for within the next frame's time is drawn at once.
pub const DRAFTS_SLACK: Duration = Duration::from_millis(500);

/// How the status bar draws the proxy: as it is, going direct, or not verifying TLS.
#[derive(PartialEq)]
pub enum ProxyLook {
    Plain,
    Direct,
    Insecure,
}

impl<I, U> Workbench<I, U> {
    /// What a button somewhere already does, from Ctrl+K or a key. Gives the environment
    /// editor's cell to type in when it opened one.
    pub fn act(&mut self, action: Action) -> Option<(usize, usize)> {
        log::debug!("action {action:?}");
        let root = self.ws.collections();
        match action {
            Action::NewRequest => self.new_request(),
            Action::NewFolder => self.dialog = Some(Dialog::name(NameKind::NewFolder(root), "")),
            Action::NewEnv => self.dialog = Some(Dialog::name(NameKind::NewEnv, "")),
            Action::Globals => return self.open_env_editor(None, &[]),
            Action::RunCollection => self.open_runner(root),
            Action::Capture => {
                (self.capture_shown, self.runner_shown, self.folder_shown) = (true, false, false)
            }
            Action::ImportAny => {
                self.dialog = Some(Dialog::Paste {
                    text: String::new(),
                    note: String::new(),
                });
            }
            Action::Network => (self.settings, self.settings_tab) = (true, SettingsTab::Network),
            Action::Cookies => self.cookie_manager = true,
            Action::Sidebar => {
                self.hide_sidebar = !self.hide_sidebar;
                self.save_state();
            }
            Action::SideBySide => {
                self.side_by_side = !self.side_by_side;
                self.save_state();
            }
            Action::Response => {
                self.hide_response = !self.hide_response;
                self.save_state();
            }
            Action::Settings => self.settings = true,
            Action::Shortcuts => self.dialog = Some(Dialog::Shortcuts),
        }
        None
    }

    /// Where Ctrl+K's pick goes, the switcher closed.
    pub fn go(&mut self, go: Go) -> Option<(usize, usize)> {
        self.dialog = None;
        match go {
            Go::Request(path) => {
                self.reveal = Some(path.clone());
                self.activate(path, true);
            }
            Go::Folder(dir) => {
                self.reveal = Some(dir.clone());
                self.open_folder_editor(dir);
            }
            Go::Env(name) => self.set_env(Some(name)),
            Go::Action(action) => return self.act(action),
        }
        None
    }

    /// History's rows for its filter, newest first, by index: a name or a URL holding it, in
    /// any case.
    pub fn history_rows(&self) -> Vec<usize> {
        let query = self.history_filter.trim().to_lowercase();
        let hit = |s: &str| s.to_lowercase().contains(&query);
        (self.history.iter().enumerate().rev())
            .filter(|(_, e)| query.is_empty() || hit(&e.display()) || hit(&e.request.url))
            .map(|(i, _)| i)
            .collect()
    }

    /// Puts what was sent in History's row `i` back in its request's tab.
    pub fn restore_history(&mut self, i: usize) {
        let Some(e) = self.history.get(i) else { return };
        match self.ws.request_path(&e.path) {
            Ok(path) if self.ws.exists(&path) => {
                let mut draft = Box::new(e.request.clone());
                // Renamed since, it isn't an edit to bring back.
                draft.name = self.name_of(&path);
                self.restore(path, draft);
            }
            _ => {
                let name = e.display();
                self.status = tf("\"{}\" no longer exists", &[&name]);
            }
        }
    }

    /// Send ⏷ "Repeat every": the open request now, then every `repeat_secs`.
    pub fn start_repeat(&mut self) {
        if let Some(open) = &self.open {
            self.repeat = Some(Repeat {
                path: open.path.clone(),
                every: Duration::from_secs(self.repeat_secs),
                next: Instant::now(),
            });
        }
    }

    /// The text size a point up or down (`Some(±1)`), or back to the default (`None`),
    /// within what Settings offers; kept for the next start.
    pub fn zoom(&mut self, step: Option<f32>) {
        let size = self.appearance.size;
        self.appearance.size = match step {
            Some(step) => (size + step).clamp(*SIZES.start(), *SIZES.end()),
            None => DEFAULT_SIZE,
        };
        if self.appearance.size != size {
            self.save_state();
        }
    }

    /// The status bar's message as of now: an error (red, kept), a message and how long it
    /// has left, or none once it faded.
    pub fn status_now(&mut self) -> (bool, Duration) {
        if self.status_since.0 != self.status {
            self.status_since = (self.status.clone(), Instant::now());
        }
        let failed = !self.status.is_empty() && self.status == self.failed;
        let left = STATUS_FADE.saturating_sub(self.status_since.1.elapsed());
        if !failed && left.is_zero() {
            self.status.clear();
        }
        (failed, left)
    }

    /// The status bar's proxy label, how to show it, and what its tooltip says.
    pub fn proxy_label(&self) -> (String, ProxyLook, String) {
        let proxy = match self.network.proxy {
            ProxyMode::System => t("System proxy"),
            ProxyMode::None => t("No proxy"),
            ProxyMode::Manual => t("Manual proxy"),
            ProxyMode::Pac => "PAC",
        };
        let note = match self.client.get() {
            Some(Ok(c)) => c.note.clone(),
            _ => None,
        };
        let hover = note.clone().unwrap_or_else(|| t("Network settings").into());
        match (self.network.insecure, note) {
            (true, _) => (
                format!("{proxy} · {}", t("TLS verify OFF")),
                ProxyLook::Insecure,
                hover,
            ),
            (false, Some(_)) => (
                format!("{proxy} · {}", t("direct")),
                ProxyLook::Direct,
                hover,
            ),
            (false, None) => (proxy.to_owned(), ProxyLook::Plain, hover),
        }
    }

    /// Ctrl+1…8 (`numbered` 0…7), Ctrl+9 (8: the last), Ctrl+Tab and Ctrl+Shift+Tab: the
    /// tab to bring to front. The chips come first: from one, next is the first tab.
    pub fn step_tab(&mut self, numbered: Option<usize>, next: bool, prev: bool) {
        if self.tabs.is_empty() {
            return;
        }
        let (last, len) = (self.tabs.len() - 1, self.tabs.len());
        let runner = self.runner.is_some() && self.runner_shown;
        let page = runner || self.capture_shown || self.folder_shown;
        let at = (self.open.as_ref())
            .and_then(|o| self.tab_index(&o.path))
            .filter(|_| !page);
        let to = match (numbered, at) {
            (Some(8), _) => Some(last),
            (Some(n), _) => Some(n.min(last)),
            (None, Some(at)) if next => Some((at + 1) % len),
            (None, Some(at)) if prev => Some((at + len - 1) % len),
            (None, None) if next => Some(0),
            (None, None) if prev => Some(last),
            _ => None,
        };
        if let Some(to) = to.filter(|&to| Some(to) != at) {
            self.activate(self.tabs[to].path.clone(), false);
        }
    }

    /// The workspace files and the workspace both changed: keep the files' (`use_files`) or
    /// this workspace's.
    pub fn resolve_files(&mut self, use_files: bool) {
        self.dialog = None;
        match self.ws.resolve(use_files) {
            Ok(()) => self.refresh_from_disk(),
            Err(e) => self.fail(tf("Workspace files not in step: {}", &[&e])),
        }
    }

    /// The window is asked to close. A request's unsaved edits are kept for the next start;
    /// a folder page's aren't, so the page comes to front to ask, and the window stays
    /// (false). Settings closes either way, which is what keeps its changes.
    pub fn closing(&mut self) -> bool {
        if self.settings {
            self.close_settings();
        }
        let unsaved =
            (self.folders.iter()).position(|ed| ed.folder != ed.saved && !ed.confirm_discard);
        if let Some(i) = unsaved {
            (self.runner_shown, self.capture_shown) = (false, false);
            self.close_folder_page(i);
            return false;
        }
        self.keep_drafts();
        self.sync();
        true
    }

    /// Writes the unsaved edits once `drafts_due` is near; else how long until it is.
    pub fn keep_drafts_when_due(&mut self) -> Option<Duration> {
        let due = self.drafts_due?;
        match due.saturating_duration_since(Instant::now()) {
            left if left < DRAFTS_SLACK => {
                self.drafts_due = None;
                self.keep_drafts();
                None
            }
            left => Some(left),
        }
    }

    /// A newer release found, or one installed for the next start: its version and what to
    /// say about it.
    pub fn update_news(&self) -> Option<(String, String)> {
        match &self.update {
            Update::Available(r) => Some((r.version.clone(), tf("{} is available", &[&r.version]))),
            Update::Installed(v) => {
                Some((v.clone(), tf("{} is installed and starts next time", &[&v])))
            }
            _ => None,
        }
    }
}
