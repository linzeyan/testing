//! The window's dialogs, its environment and folder editors, and what the tree asks for.

use std::path::PathBuf;

use crate::i18n::t;
use crate::model::{Folder, Inherited, KeyValue, Request, Scope, SortBy};
use crate::workbench::editor::Format;
use crate::workbench::sidebar::DropAt;
use crate::workbench::tabs::FolderTab;

pub enum NameKind {
    NewRequest(PathBuf),
    NewFolder(PathBuf),
    Rename(PathBuf),
    /// The open request's draft, saved under a new name in `folder`.
    SaveAs {
        old: PathBuf,
        folder: PathBuf,
    },
    NewEnv,
    DuplicateEnv(String),
    /// A selection to store as a new variable in `env` (`None`: the globals), on the
    /// secret side or the shared one.
    NewVar {
        env: Option<String>,
        value: String,
        secret: bool,
    },
    /// A captured exchange to keep as a request in `folder`.
    Captured {
        folder: PathBuf,
        request: Box<Request>,
    },
}

impl NameKind {
    /// `collections`: the workspace's top folder, where a new folder is a collection.
    pub fn title(&self, collections: &std::path::Path) -> &'static str {
        match self {
            Self::NewRequest(_) | Self::Captured { .. } => t("New request"),
            Self::NewFolder(dir) if dir == collections => t("New collection"),
            Self::NewFolder(_) => t("New folder"),
            Self::Rename(_) => t("Rename"),
            Self::SaveAs { .. } => t("Save as"),
            Self::NewEnv => t("New environment"),
            Self::DuplicateEnv(_) => t("Duplicate environment"),
            Self::NewVar { .. } => t("New variable"),
        }
    }

    /// The verb, as Postman and Hoppscotch label it: "OK" said nothing of what happens,
    /// and wasn't translated.
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Rename(_) => t("Rename"),
            Self::SaveAs { .. } | Self::DuplicateEnv(_) => t("Save"),
            _ => t("Create"),
        }
    }

    /// The folder it goes in, for those that ask for one.
    pub fn folder_mut(&mut self) -> Option<&mut PathBuf> {
        match self {
            Self::SaveAs { folder, .. }
            | Self::NewRequest(folder)
            | Self::Captured { folder, .. } => Some(folder),
            _ => None,
        }
    }
}

/// What a submitted name did that the window may follow up on.
#[derive(Default)]
pub struct Named {
    /// A rename or Save as: from, to.
    pub moved: Option<(PathBuf, PathBuf)>,
    /// A new environment's editor opened, this cell (row, column) ready to type in.
    pub env_cell: Option<(usize, usize)>,
}

pub enum Next {
    /// With a draft to put in place of the saved version (restoring from history).
    Open(PathBuf, Box<Request>),
    Close(PathBuf),
}

pub enum Dialog {
    Name {
        kind: NameKind,
        name: String,
        error: String,
    },
    /// Requests and folders, none inside another.
    Delete(Vec<PathBuf>),
    /// What has no undo, asked about before it goes.
    Confirm(Doomed),
    Unsaved(Next),
    /// The workspace files and the database both changed since they were last in step.
    Sync,
    /// Files changed both in the synced repository and here since the last sync.
    RemoteConflict(Vec<String>),
    /// Pasted JSON or a file path; `note` says what went wrong, came
    /// along or didn't come over.
    Paste {
        text: String,
        note: String,
    },
    /// Where to save the response body; with `download`, where Send streams the next one.
    SaveBody {
        path: String,
        error: String,
        download: bool,
    },
    /// Ctrl+K: jump to a request or environment by typing part of its name.
    Switch {
        query: String,
        selected: usize,
    },
    /// Send asks for the request's `{{?name}}` values first, as Bruno does.
    Prompt {
        values: Vec<(String, String)>,
        download: Option<PathBuf>,
    },
    /// A request names files nobody picked here: may that host have them? Closed any
    /// other way than by Allow, it isn't sent.
    Upload(crate::uploads::Ask),
    /// Ctrl+/: the empty response pane's list, for when a response hides it.
    Shortcuts,
}

/// What a `Dialog::Confirm` does once confirmed. A second click on a button that turned red
/// in place was missed, or clicked through.
#[derive(Clone)]
pub enum Doomed {
    /// Every request in History.
    History,
    /// An environment, its secret values with it.
    Env(String),
    /// Every cookie in the jar, the logins they hold with them.
    Cookies,
    /// The capture's CA, for a new one: apps that trust it stop connecting.
    Ca,
}

impl Dialog {
    pub fn name(kind: NameKind, name: impl Into<String>) -> Self {
        Self::Name {
            kind,
            name: name.into(),
            error: String::new(),
        }
    }
}

pub struct EnvEditor {
    /// `None` edits the workspace-wide globals.
    pub env: Option<String>,
    pub shared: Vec<KeyValue>,
    pub secret: Vec<KeyValue>,
    pub scope: Scope,
    /// What's on disk, so Close can tell whether it would throw edits away.
    pub saved: (Vec<KeyValue>, Vec<KeyValue>, Scope),
    /// What the globals give an environment; nothing for the globals.
    pub parent: Inherited,
    pub tab: FolderTab,
    pub error: String,
    pub confirm_discard: bool,
}

impl EnvEditor {
    pub fn dirty(&self) -> bool {
        (&self.shared, &self.secret, &self.scope) != (&self.saved.0, &self.saved.1, &self.saved.2)
    }
}

/// Edits a folder's `.folder.toml`, in the main area in place of the request.
pub struct FolderEditor {
    pub dir: PathBuf,
    pub name: String,
    pub folder: Folder,
    pub saved: Folder,
    /// What the folders above this one pass down.
    pub parent: Inherited,
    pub tab: FolderTab,
    pub error: String,
    pub confirm_discard: bool,
}

pub enum TreeAction {
    /// `true` (a double-click) opens a normal tab instead of a preview.
    Open(PathBuf, bool),
    /// The menu's "Open in new tab": a normal tab, the one shown kept even as a preview.
    OpenNew(PathBuf),
    Dialog(Dialog),
    Duplicate(PathBuf),
    Run(PathBuf),
    /// From its menu: ready to type into its variables.
    FolderSettings(PathBuf),
    /// A plain click: the tree keeps the keys (F2, Delete).
    FolderPage(PathBuf),
    /// A folder's requests onto the clipboard as this format.
    Copy(PathBuf, Format),
    /// A folder's requests to a file in this format.
    Export(PathBuf, Format),
    Mock(PathBuf),
    /// A folder clicked: where the tree is now.
    Folder(PathBuf),
    /// Ctrl+click: in or out of the picked rows.
    Pick(PathBuf),
    /// Shift+click: the requests from the last picked (or the open one) to this one.
    PickTo(PathBuf),
    /// A drag began on this row: it's held, or all picked rows if it's one of them.
    Drag(PathBuf),
    /// Drag and drop: these requests or folders, to there.
    Drop(Vec<PathBuf>, DropAt),
    /// A folder's requests listed by this, descending if true.
    Sort(PathBuf, SortBy, bool),
}
